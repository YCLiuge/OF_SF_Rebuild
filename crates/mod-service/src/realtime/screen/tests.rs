//! Exercise the real command handler without media, user accounts or wall clock sleeps.
use super::*;
use crate::bridge::fixture::Game as BridgeGame;

fn client(room: &mut Room, id: &str, binding: Option<RelayBinding>) -> Session {
    let peer = Arc::new(Peer {
        id: id.into(),
        nick: id.into(),
        binding,
        tx: mpsc::channel(32).0,
        congested: watch::channel(false).0,
        bytes: Arc::new(Semaphore::new(65536)),
        process: Arc::new(Semaphore::new(65536)),
    });
    room.viewers.join(&peer);
    room.viewers.watch(&peer);
    Session {
        peer,
        channels: BTreeSet::from([room.name.clone()]),
        game_channel: None,
        arcade: arcade::Seat::new(),
        game: Budget::new(),
        screen: Budget::new(),
        ride: Budget::new(),
        emoji: Budget::new(),
        emoji_private: Budget::new(),
        ingress: Budget::new(),
    }
}

struct Fixture {
    room: Room,
    rooms: Rooms,
    host: Session,
}

impl Fixture {
    fn new(binding: Option<RelayBinding>) -> Self {
        let mut room = Room::new("4");
        let host = client(&mut room, "host", binding);
        let mut f = Self {
            room,
            rooms: Rooms::default(),
            host,
        };
        f.create().unwrap();
        f
    }

    fn create(&mut self) -> ServiceResult {
        self.host_action(
            json!({"action":"create","placement":{"x":0,"y":0,"z":0,"yaw":0,"width":4}}),
        )
    }

    fn host_action(&mut self, msg: Value) -> ServiceResult {
        self.room
            .handle_screen(&mut self.host, &msg, 100, &self.rooms)
    }

    fn vote(&mut self, client: &mut Session, msg: &Value) -> ServiceResult {
        self.room.handle_screen(client, msg, 100, &self.rooms)
    }

    fn ballot(&self) -> Value {
        let snapshot = self.room.screen_snapshot();
        json!({"action":"voteRelease","screenId":snapshot["screenId"],"voteRound":snapshot["voteRound"]})
    }

    fn play(&mut self, page: u32) -> Value {
        self.host_action(json!({"action":"setVideo","bvid":"BV0123456789","page":page}))
            .unwrap();
        let result = self.host_action(json!({"action":"play"})).unwrap();
        let screen = &result["screen"];
        json!({"action":"finish","version":screen["version"],"screenId":screen["screenId"]})
    }
}

#[tokio::test]
async fn stale_end_or_vote_cannot_remove_next_episode_or_replacement() {
    let mut f = Fixture::new(None);
    let mut a = client(&mut f.room, "a", None);
    let old_end = f.play(1);
    let old_ballot = f.ballot();
    f.vote(&mut a, &old_ballot).unwrap();
    let end = f.play(2);
    assert_eq!(f.host_action(old_end).unwrap_err().0, "screen_changed");
    assert_eq!(f.vote(&mut a, &old_ballot).unwrap_err().0, "vote_expired");
    assert_eq!(f.room.screen_snapshot()["releaseVotes"], 0);
    assert_eq!(f.vote(&mut a, &end).unwrap_err().0, "not_screen_owner");
    assert_eq!(
        f.host_action(end.clone()).unwrap()["screen"]["exists"],
        false
    );
    assert!(f.room.screen.clock.is_none());
    f.create().unwrap();
    assert_eq!(f.host_action(end).unwrap_err().0, "screen_changed");
    assert_eq!(f.vote(&mut a, &old_ballot).unwrap_err().0, "screen_changed");
    assert!(f.room.screen.player.is_some());
}

#[tokio::test]
async fn three_distinct_viewers_vote_once_without_seeking_or_exposing_identity() {
    let mut f = Fixture::new(None);
    let mut a = client(&mut f.room, "a", None);
    let mut b = client(&mut f.room, "b", None);
    let mut c = client(&mut f.room, "c", None);
    let end = f.play(1);
    let vote = f.ballot();
    assert_eq!(
        f.host_action(vote.clone()).unwrap_err().0,
        "not_screen_viewer"
    );
    let ack = f.vote(&mut a, &vote).unwrap();
    assert_eq!(ack["screen"]["hasVoted"], true);
    assert_eq!(ack["screen"]["votesNeeded"], 3);
    assert!(f.room.screen_snapshot().get("hasVoted").is_none());
    let until = f.room.screen.deadline().unwrap();
    assert_eq!(f.vote(&mut a, &vote).unwrap()["screen"]["releaseVotes"], 1);
    assert_eq!(f.vote(&mut b, &vote).unwrap()["screen"]["releaseVotes"], 2);
    assert_eq!(f.room.screen.deadline(), Some(until));
    assert_eq!(f.room.screen_snapshot()["version"], end["version"]);
    assert_eq!(f.vote(&mut c, &vote).unwrap()["screen"]["exists"], false);
    assert_eq!(f.create().unwrap_err().0, "screen_cooldown");
    assert!(!f
        .room
        .screen
        .cooldowns
        .contains_key(&Voter::of(&a.peer).unwrap()));
    assert!(f.room.screen.clock.is_none());
}

#[tokio::test]
async fn only_active_authenticated_viewers_on_the_same_transport_can_vote() {
    let mut game = BridgeGame::new().await;
    let mut f = Fixture::new(Some(game.bind(1, 4).await));
    let mut a = client(&mut f.room, "a", Some(game.bind(2, 4).await));
    let mut b = client(&mut f.room, "b", Some(game.bind(3, 4).await));
    let mut tcp = client(&mut f.room, "tcp", None);
    let vote = f.ballot();
    assert_eq!(f.vote(&mut tcp, &vote).unwrap_err().0, "not_screen_viewer");
    let first = f.vote(&mut a, &vote).unwrap();
    assert_eq!(first["screen"]["votesNeeded"], 2);
    f.room.expire_screen(Instant::now() + WATCH_IDLE);
    assert_eq!(f.room.screen_snapshot()["releaseVotes"], 0);
    assert_eq!(f.vote(&mut b, &vote).unwrap_err().0, "vote_expired");
    let next = f.ballot();
    f.vote(&mut a, &next).unwrap();
    assert_eq!(f.vote(&mut b, &next).unwrap()["screen"]["exists"], false);
}

#[tokio::test]
async fn one_viewer_cannot_release_and_departures_never_pass_a_vote() {
    let mut f = Fixture::new(None);
    let mut a = client(&mut f.room, "a", None);
    let vote = f.ballot();
    for _ in 0..3 {
        assert_eq!(f.vote(&mut a, &vote).unwrap()["screen"]["releaseVotes"], 1);
    }
    let deadline = f.room.screen.deadline().unwrap();
    f.room.expire_screen(deadline);
    assert_eq!(f.room.screen_snapshot()["releaseVotes"], 0);
    assert!(f.room.screen.cooldowns.is_empty());
    let mut b = client(&mut f.room, "b", None);
    let c = client(&mut f.room, "c", None);
    let next = f.ballot();
    f.vote(&mut a, &next).unwrap();
    f.vote(&mut b, &next).unwrap();
    f.room.viewers.leave(&c.peer);
    f.room.clear_screen(&c.peer);
    assert_eq!(f.room.screen_snapshot()["votesNeeded"], 3);
    f.room.viewers.leave(&b.peer);
    f.room.clear_screen(&b.peer);
    assert_eq!(f.room.screen_snapshot()["releaseVotes"], 1);
}

#[tokio::test]
async fn snapshots_do_not_renew_empty_or_paused_screens_and_live_has_no_end() {
    let mut f = Fixture::new(None);
    let empty = f.room.screen.deadline().unwrap();
    f.host_action(json!({"action":"snapshot"})).unwrap();
    assert_eq!(f.room.screen.deadline(), Some(empty));
    f.room.expire_screen(empty);
    assert!(f.room.screen.player.is_none());
    f.create().unwrap();
    f.play(1);
    f.host_action(json!({"action":"pause"})).unwrap();
    let paused = f.room.screen.deadline().unwrap();
    f.host_action(json!({"action":"pause"})).unwrap();
    f.host_action(json!({"action":"snapshot"})).unwrap();
    assert_eq!(f.room.screen.deadline(), Some(paused));
    f.room.expire_screen(paused);
    assert!(f.room.screen.player.is_none());
    f.create().unwrap();
    let live = f
        .host_action(json!({"action":"setLive","roomId":42}))
        .unwrap();
    let finish = json!({"action":"finish","screenId":live["screen"]["screenId"],"version":live["screen"]["version"]});
    assert_eq!(f.host_action(finish).unwrap_err().0, "bad_screen");
    assert_eq!(f.room.screen.deadline(), None);
    f.room.expire_screen(paused + Duration::from_secs(86400));
    assert!(f.room.screen.player.is_some());
}

#[tokio::test]
async fn duration_must_match_playing_owner_and_seek_rebases_the_deadline() {
    let mut f = Fixture::new(None);
    let mut viewer = client(&mut f.room, "a", None);
    let mut hint = f.play(1);
    hint["action"] = json!("snapshot");
    hint["durationMs"] = json!(600_000);
    f.room
        .handle_screen(&mut viewer, &hint, 100, &f.rooms)
        .unwrap();
    assert_eq!(f.room.screen.deadline(), None);
    f.host_action(hint.clone()).unwrap();
    let before = f.room.screen.deadline().unwrap();
    f.host_action(json!({"action":"seek","positionMs":590_000}))
        .unwrap();
    let after = f.room.screen.deadline().unwrap();
    assert!(before - after > Duration::from_secs(580));
    f.play(2);
    f.host_action(hint).unwrap();
    assert_eq!(f.room.screen.deadline(), None);
    f.room.expire_screen(before);
    assert!(f.room.screen.player.is_some());
}
