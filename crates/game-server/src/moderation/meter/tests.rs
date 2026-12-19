use super::super::config::Rule;
use super::*;

fn sample_window(
    rate: &mut Rate,
    rule: Rule,
    start: Instant,
    n: u32,
    count: u32,
    width: u32,
) -> (u32, u32) {
    let mut reports = 0;
    let mut denied = 0;
    for i in 0..n {
        let t = start + Duration::from_millis(u64::from(i * width / n));
        let (report, kick) = rate.observe(t, rule, width, count);
        reports += u32::from(report);
        denied += u32::from(kick);
    }
    (reports, denied)
}

#[test]
fn ordinary_fireworks_pairs_and_fast_inputs_do_not_disconnect() {
    for (class, n) in [
        (Fireworks, 25),
        (Actions, 30),
        (Skills, 25),
        (Movement, 140),
        (Requests, 72),
    ] {
        let start = Instant::now();
        // Each participant owns their own counter. A room's popularity is not
        // evidence about the person who started a group gesture.
        for _ in 0..48 {
            let mut rate = Rate::default();
            for second in 0..12 {
                assert_eq!(
                    sample_window(
                        &mut rate,
                        class.rule(),
                        start + Duration::from_secs(second),
                        n,
                        1,
                        1000
                    ),
                    (0, 0),
                    "{class:?}"
                );
            }
        }
    }
}

#[test]
fn alerts_are_bounded_and_a_batched_frame_is_not_a_stream() {
    let mut rate = Rate::default();
    let start = Instant::now();
    let rule = Skills.rule();
    for second in 0..8 {
        let (reports, denied) = sample_window(
            &mut rate,
            rule,
            start + Duration::from_secs(second),
            1,
            rule.kick * 5,
            1000,
        );
        assert_eq!(denied, 0);
        assert_eq!(reports, u32::from(second == 0));
    }
    let burst = sample_window(
        &mut rate,
        rule,
        start + Duration::from_secs(9),
        2500,
        1,
        1000,
    );
    assert!(burst.0 > 0 && burst.0 < 10);
    assert_eq!(burst.1, 0);
}

#[test]
fn consecutive_extremes_are_required_and_recovery_is_immediate() {
    let mut rate = Rate::default();
    let start = Instant::now();
    let rule = Fireworks.rule();
    for s in [0, 1, 3, 4, 6, 7] {
        assert_eq!(
            sample_window(
                &mut rate,
                rule,
                start + Duration::from_secs(s),
                rule.kick,
                1,
                1000
            )
            .1,
            0
        );
    }
    assert_eq!(
        sample_window(
            &mut rate,
            rule,
            start + Duration::from_secs(8),
            rule.kick,
            1,
            1000
        )
        .1,
        1
    );
    assert_eq!(
        sample_window(&mut rate, rule, start + Duration::from_secs(9), 5, 1, 1000).1,
        0
    );
    assert_eq!(
        sample_window(
            &mut rate,
            rule,
            start + Duration::from_secs(10),
            rule.kick,
            1,
            1000
        )
        .1,
        0
    );
    assert_eq!(rate.consecutive, 1);
}

#[test]
fn editing_thresholds_cannot_turn_old_samples_into_a_kick() {
    let mut rate = Rate::default();
    let start = Instant::now();
    let rule = Actions.rule();
    for s in 0..2 {
        sample_window(
            &mut rate,
            rule,
            start + Duration::from_secs(s),
            rule.kick,
            1,
            1000,
        );
    }
    let next = Rule {
        word: rule.word.wrapping_add(1 << 34),
        ..rule
    };
    assert_eq!(
        sample_window(
            &mut rate,
            next,
            start + Duration::from_secs(2),
            next.kick,
            1,
            1000
        )
        .1,
        0
    );
    assert_eq!(rate.consecutive, 1);
    let off = Rule {
        word: 0,
        warn: 0,
        kick: 0,
    };
    assert_eq!(
        sample_window(&mut rate, off, start + Duration::from_secs(3), 500, 1, 1000),
        (0, 0)
    );
    assert!(rate.start.is_none());
}

#[test]
fn logins_logouts_and_duplicate_messages_default_to_warning_only() {
    for class in [Login, Logout, Repeat] {
        let mut rate = Rate::default();
        let start = Instant::now();
        for window in 0..10 {
            let (reports, denied) = sample_window(
                &mut rate,
                class.rule(),
                start + Duration::from_secs(window * 15),
                200,
                1,
                class.limits().window_ms,
            );
            if window == 0 {
                assert!(reports > 0);
            }
            assert_eq!(denied, 0);
        }
    }
    let mut record = Connections::default();
    let now = Instant::now();
    let rule = Rule {
        word: 1,
        warn: 10,
        kick: 60,
    };
    for s in [0, 15, 30] {
        let t = now + Duration::from_secs(s);
        assert_eq!(
            sample_window(&mut record.api, rule, t, 60, 1, 15000).1,
            u32::from(s == 30)
        );
        assert_eq!(
            sample_window(&mut record.game, rule, t, 2, 1, 15000),
            (0, 0)
        );
    }
    assert_eq!(
        record
            .api
            .observe(now + Duration::from_secs(45), rule, 15000, 1),
        (false, false)
    );
}

#[test]
fn private_emoji_and_public_repeats_have_independent_limits() {
    let now = Instant::now();
    let mut relay = Relay::default();
    assert!(relay.allow(now, Some([1; 32]), false).is_ok());
    assert!(relay.allow(now, None, true).is_ok());
    assert_eq!(relay.allow(now, None, true), Err(Refusal::Speed));
    let at = |s| now + Duration::from_secs(s);
    assert!(relay.allow(at(1), Some([1; 32]), false).is_ok());
    assert_eq!(
        relay.allow(at(2), Some([1; 32]), false),
        Err(Refusal::Repeat)
    );
    assert!(relay.allow(at(2), Some([2; 32]), false).is_ok());
    assert!(relay.allow(at(3), Some([1; 32]), false).is_ok());
    assert!(relay.allow(at(4), Some([1; 32]), false).is_ok());
    assert!(relay.allow(at(94), Some([1; 32]), false).is_ok());
}
