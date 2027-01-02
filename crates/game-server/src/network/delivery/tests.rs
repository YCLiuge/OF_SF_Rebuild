use super::*;
use std::pin::Pin;
use std::task::{Context, Poll};

fn make_peer() -> (Peer, mpsc::Receiver<Outbound>) {
    let player = Player {
        uid: 1000001,
        epoch: 1,
        explorer: false,
        slot: "sample".into(),
        name: "Sample".into(),
        registered_at: 1,
        timezone: 0,
        scene: 9999,
        channel: 1,
    };
    Peer::new(player, 1, Arc::new(OutputBudget::new(OUTPUT_BYTES)))
}

#[test]
fn room_tally_counts_every_offer_and_separates_skips_from_errors() {
    let results = [
        (1206, Ok(true)),
        (1206, Ok(false)),
        (1206, Err(io::ErrorKind::WouldBlock.into())),
        (1208, Ok(true)),
        (1206, Err(io::ErrorKind::BrokenPipe.into())),
        (1206, Ok(true)),
    ];
    assert_eq!(tally(1206, results.into_iter()), (6, [2, 1, 2]));
    assert_eq!(tally(1206, std::iter::empty()), (0, [0, 0, 0]));
}

#[test]
fn a_pressure_close_and_a_draining_viewer_do_not_interrupt_ordered_offers() {
    let (peer, mut queue) = make_peer();
    let (draining, mut skipped) = make_peer();
    let (mut full, mut rejected) = make_peer();
    draining.output.draining.store(true, Ordering::Release);
    full.bytes = ByteBudget::new(0);
    let original = outbox::Broadcast::from_wire_ids(1206, Bytes::from_static(b"a"));
    let projected = outbox::Broadcast::from_wire_ids(1206, Bytes::from_static(b"b"));
    let offers = [
        (&peer, &original),
        (&draining, &original),
        (&full, &original),
        (&peer, &projected),
    ];
    assert_eq!(original.offer_many(offers.into_iter()), 4);
    assert_eq!(queue.try_recv().unwrap().packet.body.as_ref(), b"a");
    assert_eq!(queue.try_recv().unwrap().packet.body.as_ref(), b"b");
    assert!(
        queue.try_recv().is_err() && skipped.try_recv().is_err() && rejected.try_recv().is_err()
    );
    assert!(*full.closed.borrow());
    assert!(!*draining.closed.borrow() && !*peer.closed.borrow());
    assert_eq!(peer.bytes.available_permits(), PEER_BYTES);
    assert_eq!(peer.total.available_permits(), OUTPUT_BYTES);
}

#[test]
fn adjacency_counts_only_consecutive_rows_with_the_same_room_token() {
    let tag = |value| Observation {
        group: NonZeroU64::new(value),
        ..Observation::default()
    };
    let (a, b) = (tag(1), tag(2));
    let timed_b = Observation {
        queued_ns: NonZeroU64::new(1),
        ..b
    };
    let pong = Observation::timestamp(1008, None);
    let mut run = Adjacency::default();
    for obs in [a, a, tag(0), a, b, timed_b, b, pong, b] {
        run.observe(obs);
    }
    assert_eq!((run.candidates, run.adjacent), (7, 3));
    assert!(pong.queued_at().is_some());
    assert_eq!(timed_b.queued_at(), Some(*ORIGIN));
    assert!(std::mem::size_of::<Observation>() <= std::mem::size_of::<Option<Instant>>());
}

#[test]
fn tagging_does_not_change_queue_sampling_or_timestamp_precision() {
    // Hold the sample sequence constant while varying the observation tag.
    let samples = |group: Option<NonZeroU64>| {
        std::thread::spawn(move || {
            let (peer, mut queue) = make_peer();
            perf::reset_sampler();
            let frame = outbox::Broadcast::from_wire_ids(1206, Bytes::new());
            let before = Instant::now();
            let mut selected = Vec::new();
            for n in 0..8192 {
                let offered = if group.is_some() {
                    frame.observe_many(std::iter::once((&peer, group)))
                } else {
                    frame.offer_many(std::iter::once((&peer, &frame)))
                };
                assert_eq!(offered, 1);
                let sample = queue.try_recv().unwrap().observation;
                assert_eq!(sample.group, group);
                if let Some(at) = sample.queued_at() {
                    assert!((before..=Instant::now()).contains(&at));
                    selected.push(n);
                }
            }
            selected
        })
        .join()
        .unwrap()
    };
    let ordinary = samples(None);
    assert!((1..8192).contains(&ordinary.len()));
    assert_eq!(ordinary, samples(NonZeroU64::new(3)));
}

#[test]
fn partner_queue_sampling_starts_after_both_frames_pass_admission() {
    let (peer, mut queue) = make_peer();
    perf::reset_sampler();
    let expected: Vec<_> = (0..128).map(|_| perf::sample()).collect();
    assert!(expected.contains(&true));
    perf::reset_sampler();
    // The first prepared frame must not advance the sampler if the second fails.
    assert!(!peer.partner_frames(&[(1208, Bytes::new()), (1206, vec![0; 65537].into())]));
    for pair in expected.chunks_exact(2) {
        assert!(peer.partner_frames(&[(1208, Bytes::new()), (1206, Bytes::new())]));
        for &selected in pair {
            let frame = queue.try_recv().unwrap();
            assert_eq!(frame.observation.queued_at().is_some(), selected);
        }
    }
}

#[test]
fn unconfirmed_includes_unwritten_backlog_and_saturates_during_concurrent_reads() {
    let lanes = [Lane::default(), Lane::default()];
    let kind = kind(1208);
    let reported = || summarize(&lanes)["frames"]["presence_1208"]["unconfirmed"].clone();
    lanes[0].frames[kind].queued.store(33, Relaxed);
    assert_eq!(reported(), 33);
    lanes[1].frames[kind].write_failed.store(32, Relaxed);
    assert_eq!(reported(), 1);
    lanes[1].frames[kind].flushed.store(2, Relaxed);
    assert_eq!(reported(), 0);
}

#[derive(Default)]
struct StalledShutdown {
    flush: Option<Instant>,
    shutdown: Option<Instant>,
}

impl AsyncWrite for StalledShutdown {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, _: &[u8]) -> Poll<io::Result<usize>> {
        unreachable!()
    }

    fn poll_flush(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.flush = Some(Instant::now());
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.shutdown = Some(Instant::now());
        Poll::Pending
    }
}

#[tokio::test]
async fn a_cancelled_logout_shutdown_keeps_the_earlier_flush_time() {
    let mut stream = StalledShutdown::default();
    let mut flushed_at = None;
    // Poll once and cancel at the pending shutdown, as at the write deadline.
    tokio::select! {
        biased;
        _ = writer::flush_batch(&mut stream, true, &mut flushed_at) => panic!("shutdown stalled"),
        _ = std::future::ready(()) => {}
    }
    assert!((stream.flush.unwrap()..=stream.shutdown.unwrap()).contains(&flushed_at.unwrap()));
}

#[test]
fn one_way_close_is_observed_by_all_peer_clones_without_consuming_the_event() {
    for writer in [false, true] {
        let (peer, mut out) = make_peer();
        let early = peer.clone();
        let mut session = peer.closed.subscribe();
        assert!(!early.is_disconnected());
        assert!(early.mod_session_active());
        if writer {
            peer.closed.send_replace(true);
        } else {
            peer.mark_closed();
        }
        assert!(*session.borrow_and_update());
        let late = peer.clone();
        for p in [&early, &late, &peer] {
            assert!(p.is_disconnected());
            assert!(!p.mod_session_active());
            assert!(!p.mark_closed());
            assert!(p.send(1206, 0, Bytes::from_static(b"closed")).is_err());
            assert!(!p.partner_frame(1208, Bytes::from_static(b"closed")));
        }
        assert!(out.try_recv().is_err());
        assert_eq!(peer.bytes.available_permits(), PEER_BYTES);
        assert_eq!(peer.total.available_permits(), OUTPUT_BYTES);
    }
}

#[tokio::test]
async fn actual_writer_counts_only_adjacent_candidates_in_successful_batches() {
    // Use a fresh process for exact deltas. Other tests share the global
    // telemetry stripes and may have active writers on adjacent threads.
    if std::env::var_os("OFSF_TEST_WRITER_CHILD").is_none() {
        let status=std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact","network::delivery::tests::actual_writer_counts_only_adjacent_candidates_in_successful_batches"])
            .env("OFSF_TEST_WRITER_CHILD","1").status().unwrap();
        assert!(status.success());
        return;
    }
    let (peer, queue) = make_peer();
    let frame = outbox::Broadcast::from_wire_ids(1206, Bytes::new());
    let a = NonZeroU64::new(7);
    let b = NonZeroU64::new(8);
    for _ in 1..WRITE_BATCH {
        frame.offer(&peer);
    }
    // The A pair straddles the batch boundary. The echo interrupts the next
    // A pair. Only the B pair counts as adjacent.
    let groups = [a, a, None, a, b, b];
    assert_eq!(
        frame.observe_many(groups.into_iter().map(|g| (&peer, g))),
        6
    );
    peer.send(1008, 1, Bytes::new()).unwrap();
    peer.send(1010, 0, Bytes::new()).unwrap();
    writer::writer(
        tokio::io::sink(),
        queue,
        peer.closed.subscribe(),
        WRITE_TIMEOUT,
    )
    .await
    .unwrap();
    let counts = summary();
    assert_eq!(counts["movement_probe"]["candidate_frames"], 5);
    assert_eq!(counts["movement_probe"]["adjacent_frames"], 1);
    assert_eq!(
        counts["frames"]["movement_1206"]["flushed"],
        WRITE_BATCH + 5
    );
    assert_eq!(peer.total.available_permits(), OUTPUT_BYTES);
    let (second, q) = make_peer();
    // The first peer is draining and must not interrupt offers to the second.
    let offers = [(&second, b), (&peer, b), (&second, b)];
    assert_eq!(frame.observe_many(offers.into_iter()), 3);
    second.send(1008, 2, Bytes::new()).unwrap();
    let (broken, other) = tokio::io::duplex(64);
    drop(other);
    assert!(
        writer::writer(broken, q, second.closed.subscribe(), WRITE_TIMEOUT)
            .await
            .is_err()
    );
    let counts = summary();
    assert_eq!(counts["movement_probe"]["candidate_frames"], 5);
    assert_eq!(counts["movement_probe"]["adjacent_frames"], 1);
    assert_eq!(counts["frames"]["movement_1206"]["write_failed"], 2);
    assert_eq!(counts["frames"]["movement_1206"]["skipped"], 1);
    assert_eq!(counts["frames"]["movement_1206"]["queued"], WRITE_BATCH + 7);
    assert_eq!(second.total.available_permits(), OUTPUT_BYTES);

    // A failed pong contributes to the queue and legacy slow-event counters,
    // while the flush histogram contains only the successful pong.
    let slow = || {
        delay::slow_stages()["pong_queue"]["through_batch_flush"]["over_100ms"]
            .as_u64()
            .unwrap()
    };
    let prior = slow();
    delay::pong_complete(Duration::from_millis(101), false);
    assert_eq!(slow(), prior + 1);
    let report = perf::report();
    assert_eq!(report["timings"]["pong_queue"]["samples"], 2);
    assert_eq!(report["timings"]["pong_batch_flush"]["samples"], 1);
    assert_eq!(delay::slow_stages()["pong_queue"]["flushed"], 1);

    // Publish after receiver drop but before the writer's close signal.
    let error = second.send(1206, 0, Bytes::new()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    assert!(second.is_disconnected());
    assert_eq!(PRESSURE_CLOSES.load(Relaxed), 0);
    assert_eq!(second.bytes.available_permits(), PEER_BYTES);
    assert_eq!(second.total.available_permits(), OUTPUT_BYTES);

    let (full, queue) = make_peer();
    for _ in 0..PEER_FRAMES {
        frame.try_offer(&full).unwrap();
    }
    assert_eq!(
        frame.try_offer(&full).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(full.is_disconnected());
    assert_eq!(PRESSURE_CLOSES.load(Relaxed), 1);
    drop(queue);
    assert_eq!(full.total.available_permits(), OUTPUT_BYTES);
}
