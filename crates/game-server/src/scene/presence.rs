//! Ordered enter, leave and update notices for a particular audience.
use super::*;

pub(super) fn presence_data(
    uid: u32,
    kind: i32,
    actor: Option<pb::ScenePlayer>,
) -> pb::ServerSceneSyncData {
    pb::ServerSceneSyncData {
        player_id: uid,
        server_data: vec![pb::SceneServerData {
            action_type: kind,
            player: actor,
            tod_time: if kind == 20 { tod() } else { 0 },
            ..Default::default()
        }],
    }
}
pub(super) fn presence(uid: u32, kind: i32, actor: Option<pb::ScenePlayer>) -> Bytes {
    wire(pb::ServerSceneSyncDataNotice {
        status: 1,
        data: vec![presence_data(uid, kind, actor)],
    })
}

pub(super) fn publish_actor(
    room: &Room,
    source: &Peer,
    kind: i32,
    exclude_owner: bool,
) -> io::Result<()> {
    let uid = source.player.uid;
    let actor = &room.members.get(&uid).ok_or_else(gone)?.view;
    room.publish_view(source, kind, exclude_owner, actor)
}

pub(super) fn publish_departure(room: &Room, source: &Peer) {
    let departure = crate::network::Broadcast::new(1208, presence(source.player.uid, 2, None))
        .expect("server-encoded departure");
    room.offer_team(source.room_team(), Some(source.player.uid), &departure);
}

pub(super) fn send_presence(
    peer: &Peer,
    mut changes: impl Iterator<Item = pb::ServerSceneSyncData>,
) -> io::Result<()> {
    loop {
        let data: Vec<_> = changes.by_ref().take(128).collect();
        if data.is_empty() {
            break;
        }
        peer.send(
            1208,
            0,
            wire(pb::ServerSceneSyncDataNotice { status: 1, data }),
        )?;
    }
    Ok(())
}
