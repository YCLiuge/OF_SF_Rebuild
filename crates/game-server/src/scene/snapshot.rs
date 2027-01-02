//! Build the per-viewer 1016 and publish subsequent roster changes in room order.
use super::*;

pub(super) fn projected_actor(
    m: &Member,
    mounted: &HashMap<u32, u32>,
    restored: bool,
    explorer: bool,
) -> pb::ScenePlayer {
    let mut actor = m.view.clone();
    if let Some(template) = mounted.get(&m.peer.player.uid) {
        actor.vehicle_item_id = *template;
    }
    if !explorer {
        crate::profile::roster::project_player(&mut actor, restored);
    }
    actor
}
fn projection(
    room: &Room,
    key: Key,
    peer: &Peer,
    cursor: &Cursor,
    prepared: bool,
) -> pb::SceneDataNotice {
    // The native client expects its own character at the head of its scene snapshot.
    let own = room.members.get(&peer.player.uid).into_iter();
    let team = peer.room_team();
    let others = room.audience(team, Some(peer.player.uid));
    let time = game_time();
    let mut base = starter::scenery(key.0);
    if key.0 == 1 {
        let pos = own
            .clone()
            .next()
            .filter(|_| cursor.instance.is_none())
            .and_then(|m| m.view.team.as_ref()?.char1.as_ref()?.pos);
        peer.story_battle.snapshot(&mut base.flag_ids, pos);
    }
    if cursor.instance.is_none() && team == 0 {
        base.moon_spots = crate::management::moonspots::snapshot(key);
        base.camp_fires = actions::snapshot(key);
    }
    base.dungeons = cursor.dungeons.values().cloned().collect();
    if cursor.instance.is_none() {
        crate::dungeon::field::fill(peer, key, &mut base);
    }
    if let Some(scores) = peer.field_bests.lock().unwrap().get(&key.0) {
        let mut merged: BTreeMap<u32, pb::ChallengeData> = base
            .challenges
            .drain(..)
            .map(|v| (v.challenge_id, v))
            .collect();
        merged.extend(scores.iter().map(|(&id, v)| (id, *v)));
        base.challenges = merged.into_values().collect();
    }
    base.m_p_beacons = room
        .beacons
        .values()
        .map(|b| b.view(peer.player.uid))
        .collect();
    if let Some(g) = &room.garden {
        if prepared {
            base.scene_garden_data = None;
        } else {
            base.scene_garden_data.clone_from(&g.scene_garden_data);
            if let Some(g) = &mut base.scene_garden_data {
                g.left_like_num = cursor.like_budget;
            }
        }
        base.room_decor_list.clone_from(&g.room_decor_list);
        base.placed_characters.clone_from(&g.placed_characters);
    } else if cursor.instance.is_none() && crate::housing::furniture_scene(key.0) {
        // The retail furniture picker also consumes the garden section in an empty room.
        base.scene_garden_data.get_or_insert_with(Default::default);
    }
    let mounted = passengers::snapshot(room, team, &mut base);
    let restored = crate::profile::roster::restored(&peer.resource_version);
    let explorer = crate::profile::roster::explorer_enabled(&peer.resource_version);
    crate::profile::roster::residents(&mut base.placed_characters, &peer.resource_version);
    if !explorer {
        for dungeon in &mut base.dungeons {
            let ids = [dungeon.char1, dungeon.char2, dungeon.char3];
            if ids.contains(&crate::profile::roster::EXPLORER) {
                [dungeon.char1, dungeon.char2, dungeon.char3] =
                    crate::profile::roster::owner_team(ids, restored);
            }
        }
    }
    if key.0 == 100 {
        base.treasure_boxes
            .clone_from(&cursor.intro_overlay.treasure_boxes);
        for group in &cursor.intro_overlay.collections {
            if let Some(pristine) = base
                .collections
                .iter_mut()
                .find(|g| g.r#type == group.r#type)
            {
                pristine.clone_from(group)
            }
        }
    }
    crate::economy::life::field::snapshot(
        peer,
        key,
        cursor.instance.as_ref().map(|i| i.did),
        &mut base,
    );
    let (fireworks_info, scene_time) = crate::management::fireworks::snapshot(
        peer,
        key,
        cursor.instance.is_some(),
        (time % 86400) as u32,
    );
    // The audience filter has no lower size bound. Cap the initial reserve
    // because a player in a large room may see only a small round team.
    base.players.clear();
    base.players.reserve(room.members.len().min(32));
    base.players.extend(
        own.chain(others)
            .map(|m| projected_actor(m, &mounted, restored, explorer)),
    );
    pb::SceneDataNotice {
        status: 1,
        data: Some(pb::SceneData {
            scene_id: key.0,
            channel_id: key.1,
            channel_label: key.1,
            tod_time: scene_time,
            fireworks_info,
            weather_type: weather::at(time / 3600),
            areas: cursor
                .intro_device
                .filter(|_| key.0 == 100)
                .into_iter()
                .map(|state| pb::AreaData {
                    area_id: 101,
                    level: 1,
                    area_state: state,
                    ..Default::default()
                })
                .chain(
                    peer.region_devices
                        .lock()
                        .unwrap()
                        .range((key.0, 0)..=(key.0, u32::MAX))
                        .map(|(_, a)| a.clone()),
                )
                .collect(),
            ..base
        }),
    }
}
pub(super) fn send_snapshot(room: &Room, key: Key, peer: &Peer, cursor: &Cursor) -> io::Result<()> {
    use crate::network::perf;
    use std::time::Instant;
    let started = Instant::now();
    let prepared = room.garden.as_ref().and_then(|g| g.prepared());
    let snapshot = projection(room, key, peer, cursor, prepared.is_some());
    let projected = Instant::now();
    let body = match prepared {
        Some(layout) => layout.encode(&snapshot, cursor.like_budget),
        None => garden::encode_uncached(&snapshot),
    };
    let size = body.len();
    let encoded = Instant::now();
    let sent = peer.send_tracked(1016, 0, body.into());
    let queued = Instant::now();
    perf::PROJECTION.record(projected.duration_since(started));
    perf::ENCODE.record(encoded.duration_since(projected));
    perf::QUEUE_SNAPSHOT.record(queued.duration_since(encoded));
    if !sent? {
        // Logout may race a round ending. Do not consume the fireworks
        // notice, begin a loading window or publish ENTER after a skipped 1016.
        return Ok(());
    }
    crate::network::scene_snapshot(size, queued.duration_since(started));
    cursor
        .snapshot_tod
        .set(snapshot.data.as_ref().unwrap().tod_time);
    crate::management::fireworks::snapshot_sent(
        peer,
        key.1,
        snapshot.data.as_ref().and_then(|s| s.fireworks_info),
    );
    cursor.paused_public.set(
        (peer.room_team() != 0 && cursor.instance.is_none())
            .then(|| PublicRoster::after_snapshot(room)),
    );
    cursor.loading.set(
        (peer.room_team() == 0 && cursor.instance.is_none()).then(|| loading::Loading::begin(room)),
    );
    // Deliver the same ENTER events as a live join, using the recipient's projected players.
    let occupants = snapshot
        .data
        .into_iter()
        .flat_map(|scene| scene.players)
        .filter(|actor| actor.player_id != peer.player.uid)
        .map(|actor| {
            presence_data(
                actor.player_id,
                pb::SceneActionType::Enter as i32,
                Some(actor),
            )
        });
    send_presence(peer, occupants)?;
    if peer.room_team() == 0 {
        if let Some(view) = &room.remote {
            view.enter(peer);
        }
    }
    Ok(())
}
