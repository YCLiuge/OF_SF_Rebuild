use super::Hud;

fn hud(tutorial: bool) -> Hud {
    Hud {
        tutorial,
        awaiting_collection: true,
        furniture: !tutorial,
        ..Default::default()
    }
}

#[test]
fn immediate_replay_after_early_ping() {
    let mut h = hud(false);
    let (unlock, page) = h.ping();
    assert!(unlock && page.is_none());
    assert!(h.collection().1.is_some());
    assert!(h.collection().1.is_none() && h.ping().1.is_none());
}

#[test]
fn collection_before_ping_keeps_the_hud_barrier_and_one_replay() {
    let mut h = hud(false);
    assert!(h.collection().1.is_none());
    assert!(h.collection().1.is_none());
    let (unlock, page) = h.ping();
    assert!(unlock && page.is_some());
    let (unlock, page) = h.ping();
    assert!(!unlock && page.is_none());
    assert!(h.collection().1.is_none());
}

#[test]
fn tutorial_still_replays_without_furniture_unlock() {
    let mut h = hud(true);
    let (tutorial, first) = h.collection();
    assert!(tutorial && first.is_some());
    let (unlock, page) = h.ping();
    assert!(!unlock && page.is_none() && h.collection().1.is_none());
}
