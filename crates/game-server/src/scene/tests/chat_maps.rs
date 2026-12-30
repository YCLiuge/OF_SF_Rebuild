//! Native and extension chat must agree on the sender's map at commit time.
use super::*;
use of_mod_protocol::extension::{Capability, ErrorCode, PublicChatKind};
use store::Stream;

fn on_map(n: u32, map: u32) -> (Peer, TestOutbox) {
    let (mut p, out) = peer(1_000_000 + n, u64::from(n), 1);
    Arc::get_mut(&mut p.player).unwrap().scene = map;
    (p, out)
}

fn msg(p: &Peer, text: &str) -> pb::ChatMsgData {
    pb::ChatMsgData {
        player_id: p.player.uid,
        text: text.into(),
        ..Default::default()
    }
}

fn received(rx: &mut TestOutbox) -> Vec<String> {
    drain(rx)
        .into_iter()
        .filter(|p| p.msg_id == 1936)
        .map(|p| pb::ChatMsgNotice::decode(p.body).unwrap().msg.unwrap().text)
        .collect()
}

#[test]
fn same_number_map_transfer_switches_live_chat_and_transcript_together() {
    let s = Scene::new();
    let (a, mut ar) = on_map(1, 9999);
    let (b, mut br) = on_map(2, 1000);
    let (watcher, mut rx) = on_map(3, 9999);
    for p in [&a, &b, &watcher] {
        s.join(p).unwrap();
    }
    let plaza = ChatStore::stream(&s, &a, 0, 0).unwrap();
    let stage = ChatStore::stream(&s, &b, 0, 0).unwrap();
    assert_eq!((plaza.room, plaza.sub), (1, 9999));
    assert_eq!((stage.room, stage.sub), (1, 1000));
    assert_eq!(ChatStore::stream(&s, &b, 1, 0).unwrap(), Stream::world(1));
    s.publish_chat(&a, 1, 0, 0, msg(&a, "广场")).unwrap();
    s.publish_chat(&b, 2, 0, 0, msg(&b, "舞台")).unwrap();
    assert_eq!(received(&mut rx), ["广场"]);
    assert!(received(&mut ar).is_empty() && received(&mut br).is_empty());

    let previous = s.chat_group(plaza);
    s.transfer_selected(&watcher, 3, (1000, 1), 1, 0).unwrap();
    let history: Vec<_> = drain(&mut rx)
        .into_iter()
        .filter(|p| p.msg_id == 1938)
        .map(|p| pb::ChatMsgRecordInitNotice::decode(p.body).unwrap())
        .collect();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].r#type, 0);
    assert_eq!(history[0].msg, [msg(&b, "舞台")]);
    assert!(!previous
        .lock()
        .unwrap()
        .members
        .contains_key(&watcher.player.uid));
    // The old database read can complete after the destination snapshot.
    previous
        .lock()
        .unwrap()
        .restore_history(0, VecDeque::from([msg(&a, "旧记录")]))
        .unwrap();
    assert!(drain(&mut rx).is_empty());
    s.publish_chat(&a, 4, 0, 0, msg(&a, "原地图")).unwrap();
    s.publish_chat(&b, 5, 0, 0, msg(&b, "新地图")).unwrap();
    s.publish_chat(&a, 6, 1, 0, msg(&a, "世界")).unwrap();
    assert_eq!(received(&mut rx), ["新地图", "世界"]);
    assert_eq!(received(&mut br), ["世界"]);
    s.leave(&watcher);
    assert!(!s
        .chat_group(stage)
        .lock()
        .unwrap()
        .members
        .contains_key(&watcher.player.uid));
}

fn watch(s: &Scene, p: &Peer) -> (u64, ModScope) {
    let cap = Capability::ChatPublicWatch;
    let consent = s.mod_consent(p, 1 << cap as u8).unwrap();
    let scope = s
        .with_mod_role(p, consent, cap, |role| {
            Ok(role.scope(cap, PublicChatKind::Nearby).unwrap())
        })
        .unwrap();
    (consent, scope)
}

#[test]
fn same_number_maps_use_distinct_extension_feeds_with_native_channel_numbers() {
    let s = Scene::new();
    s.enable_mod_view();
    let (a, _ar) = on_map(1, 9999);
    let (b, _br) = on_map(2, 1000);
    s.join(&a).unwrap();
    s.join(&b).unwrap();
    let (ca, sa) = watch(&s, &a);
    let (cb, sb) = watch(&s, &b);
    assert_ne!(sa.key, sb.key);
    assert_eq!(sa.key.public_chat(), sb.key.public_chat());
    assert_eq!(sb.key.public_chat().unwrap().channel_id, 1);
    let pa = s.mod_chat_feed(&a, ca, sa, None).unwrap();
    let pb = s.mod_chat_feed(&b, cb, sb, None).unwrap();
    assert_ne!(pa.generation, pb.generation);
    s.publish_public(
        &b,
        sb.key.chat_stream().unwrap(),
        Some(7),
        msg(&b, "舞台"),
        "demo".into(),
    )
    .unwrap();
    assert!(s
        .mod_chat_feed(&a, ca, sa, Some((pa.generation, 0)))
        .unwrap()
        .updates
        .is_empty());
    assert_eq!(
        s.mod_chat_feed(&b, cb, sb, Some((pb.generation, 0)))
            .unwrap()
            .updates
            .len(),
        1
    );
    s.transfer_selected(&a, 3, (1000, 1), 1, 0).unwrap();
    assert_eq!(
        s.mod_chat_feed(&a, ca, sa, None).err().unwrap().code,
        ErrorCode::ScopeChanged as i32
    );
}

// Called in the existing isolated database receipt test, after one plaza message.
pub(super) async fn check_restored_chat(
    chat: &ChatStore,
    pool: &sqlx::PgPool,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO of_native_messages(kind,room,subroom,sender,sent,body,content)
         SELECT kind,room,0,sender,sent,body,content FROM of_native_messages WHERE kind=0 AND subroom=9999"
    ).execute(pool).await?;
    let s = Scene::new();
    s.enable_mod_view();
    for (n, map, expected) in [(1, 9999, 1), (2, 1000, 0)] {
        let (p, _rx) = on_map(n, map);
        s.join(&p)?;
        chat.sync_public(&s, &p, 0).await?;
        let group = s.chat_group(Stream::nearby((map, 1)));
        assert_eq!(group.lock().unwrap().history.len(), expected);
        let (consent, scope) = watch(&s, &p);
        let (_, messages) = chat.mod_chat_history(&s, &p, consent, scope).await.unwrap();
        assert_eq!(messages.len(), expected);
    }
    Ok(())
}
