use super::*;

#[test]
fn retained_handle_cannot_sample_a_replacement_session() {
    let scene = Scene::new();
    let (first, mut out1) = peer(1101, 1, 1);
    let (other, mut out2) = peer(1165, 1, 1); // Same registry shard.
    scene.join(&first).unwrap();
    scene.join(&other).unwrap();
    assert_eq!(scene.active_count(), 2);
    let handles = scene.active_peers();
    let old = handles.iter().find(|p| p.player.uid == 1101).unwrap();
    assert_eq!(scene.pose_sample(old).unwrap().channel, 1);
    assert!(old.take_checkpoint_dirty());
    assert!(!old.take_checkpoint_dirty());
    scene.invalidate_checkpoint(old);
    assert!(old.take_checkpoint_dirty());
    scene.leave(&first);
    let (new, mut out3) = peer(1101, 2, 2);
    scene.join(&new).unwrap();
    assert!(scene.pose_sample(old).is_none());
    let replacement = scene
        .active_peers()
        .into_iter()
        .find(|p| p.player.uid == 1101)
        .unwrap();
    assert!(replacement.take_checkpoint_dirty());
    scene.invalidate_checkpoint(old);
    assert!(!replacement.take_checkpoint_dirty());
    assert!(scene.location(old).is_none());
    assert!(scene.online_summary(old).is_none());
    scene.rename(old, "stale", false);
    assert_ne!(scene.online_summary(&new).unwrap().1, "stale");
    assert_eq!(scene.pose_sample(&new).unwrap().channel, 2);
    scene.leave(old);
    assert_eq!(scene.active_count(), 2);
    assert!(!drain(&mut out1).is_empty());
    assert!(!drain(&mut out2).is_empty());
    assert!(!drain(&mut out3).is_empty());
    scene.leave(&other);
    scene.leave(&new);
    assert_eq!(scene.active_count(), 0);
}

#[test]
fn retained_handle_tracks_a_rename_across_dungeon_return_and_channel_change() {
    let scene = Scene::new();
    let (p, _out) = peer(1103, 1, 1);
    scene.join(&p).unwrap();
    let online = scene.active_peers().pop().unwrap();
    let verify = |channel, name: &str, birthday| {
        let actor = scene.actor_snapshot(&p).unwrap();
        assert_eq!(actor.player_name, name);
        assert_eq!(actor.is_birthday, birthday);
        assert_eq!(
            scene.online_summary(&online),
            Some(((9999, channel), name.to_owned()))
        );
    };
    scene.rename(&p, "plaza name", false);
    verify(1, "plaza name", false);
    let team = scene.actor_snapshot(&p).unwrap().team.unwrap();
    scene.start_instance(&p, 33, team).unwrap();
    scene.rename(&p, "dungeon name", true);
    verify(1, "dungeon name", true);
    scene.end_instance(&p).unwrap();
    verify(1, "dungeon name", true);
    scene.transfer_selected(&p, 90, (9999, 2), 1, 0).unwrap();
    verify(2, "dungeon name", true);
    scene.leave(&p);
    assert!(scene.online_summary(&online).is_none());
}

#[test]
fn repeated_dungeon_entry_preserves_public_checkpoint_until_transfer() {
    let scene = Scene::new();
    let (p, _out) = peer(1102, 1, 1);
    scene.join(&p).unwrap();
    let handle = scene.active_peers().pop().unwrap();
    let home = scene.pose_sample(&handle).unwrap();
    let mut team = scene.actor_snapshot(&p).unwrap().team.unwrap();
    for x in [789, 890] {
        let inside = pb::Vector3 {
            x,
            ..Default::default()
        };
        let lead = team.char1.as_mut().unwrap();
        lead.pos = Some(inside);
        lead.rot = Some(inside);
        scene.start_instance(&p, 33, team.clone()).unwrap();
        assert_eq!(scene.dungeon_lead(&p).unwrap().pos, Some(inside));
        assert_eq!(scene.pose_sample(&handle), Some(home));
        let (map, ch, pos, rot) = scene.pose(&handle).unwrap();
        assert_eq!((map, ch), (9999, 1));
        assert_eq!(pb::Vector3::decode(pos).unwrap(), home.position);
        assert_eq!(pb::Vector3::decode(rot).unwrap(), home.rotation);
    }
    scene.end_instance(&p).unwrap();
    assert_eq!(scene.pose_sample(&handle), Some(home));
    scene.transfer_selected(&p, 90, (9999, 2), 1, 0).unwrap();
    assert_eq!(scene.pose_sample(&handle).unwrap().channel, 2);
    assert!(scene.existing_room((9999, 1)).is_none());
    scene.start_instance(&p, 34, team).unwrap();
    scene.leave(&p);
    assert!(scene.existing_room((9999, 2)).is_none());
    assert!(scene.pose_sample(&handle).is_none());
}
