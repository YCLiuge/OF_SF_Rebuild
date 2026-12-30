use super::*;
use std::hash::Hash;
use store::Stream;

// The in-memory live transcript is bounded per room/channel.
const HISTORY: usize = 100;

fn remember(history: &mut VecDeque<pb::ChatMsgData>, msg: pb::ChatMsgData) {
    if history.len() >= HISTORY {
        history.pop_front();
    }
    history.push_back(msg);
}
fn history_body(kind: i32, history: &VecDeque<pb::ChatMsgData>) -> Bytes {
    wire(pb::ChatMsgRecordInitNotice {
        status: 1,
        r#type: kind,
        msg: history.iter().cloned().collect(),
    })
}
fn emit_history(
    peer: &Peer,
    kind: i32,
    history: &VecDeque<pb::ChatMsgData>,
) -> io::Result<()> {
    peer.send(1938, 0, history_body(kind, history))
}
impl ChatChannel {
    pub(super) fn restore_history(
        &mut self,
        kind: i32,
        stored: VecDeque<pb::ChatMsgData>,
    ) -> io::Result<()> {
        if self.history != stored {
            // Everyone who subscribed while the query was running needs the
            // same replacement transcript before the next live publication.
            let notice = crate::network::Broadcast::new(1938, history_body(kind, &stored))?;
            self.history = stored;
            for viewer in self.members.values() {
                notice.offer(viewer);
            }
        }
        self.restored = true;
        Ok(())
    }
}
type ChatIndex<K> = Mutex<HashMap<K, Arc<Mutex<ChatChannel>>>>;

fn unsubscribe<K: Eq + Hash>(index: &ChatIndex<K>, key: K, peer: &Peer) {
    let Some(wc) = index.lock().unwrap().get(&key).cloned() else {
        return;
    };
    let mut members = wc.lock().unwrap();
    if members
        .members
        .get(&peer.player.uid)
        .is_some_and(|m| m.generation == peer.generation)
    {
        members.members.remove(&peer.player.uid);
    }
    let empty = members.members.is_empty();
    drop(members);
    if empty {
        let mut index = index.lock().unwrap();
        // A subscriber may have joined and dropped its temporary handle
        // since we observed the empty channel. With only our handle and
        // the index left, no other lookup can race the final check.
        if Arc::strong_count(&wc) == 2
            && index.get(&key).is_some_and(|c| Arc::ptr_eq(c, &wc))
            && wc.lock().unwrap().members.is_empty()
        {
            index.remove(&key);
        }
    }
}
impl Scene {
    pub(super) fn chat_group(&self, stream: Stream) -> Arc<Mutex<ChatChannel>> {
        let channel = stream.room as u32;
        if stream.kind == 0 {
            let key = (stream.sub as u32, channel);
            self.nearby[shard(key)]
                .lock()
                .unwrap()
                .entry(key)
                .or_default()
                .clone()
        } else {
            debug_assert_eq!(stream.kind, 1);
            self.world[channel as usize % 64]
                .lock()
                .unwrap()
                .entry(channel)
                .or_default()
                .clone()
        }
    }
    #[cfg(test)]
    pub(super) fn chat_channel(&self, channel: u32, world: bool) -> Arc<Mutex<ChatChannel>> {
        self.chat_group(if world {
            Stream::world(channel)
        } else {
            Stream::nearby((9999, channel))
        })
    }
    pub(super) fn unsubscribe_nearby(&self, peer: &Peer, key: Key) {
        unsubscribe(&self.nearby[shard(key)], key, peer)
    }
    pub(super) fn unsubscribe_world(&self, peer: &Peer, channel: u32) {
        unsubscribe(&self.world[channel as usize % 64], channel, peer)
    }
    pub(super) fn near_history(&self, peer: &Peer, cursor: &Cursor) -> io::Result<()> {
        let (key, _) = cursor.location.as_ref().ok_or_else(gone)?;
        let nearby = self.chat_group(Stream::nearby(*key));
        let mut nearby = nearby.lock().unwrap();
        nearby.members.insert(peer.player.uid, peer.clone());
        emit_history(peer, 0, &nearby.history)
    }
    pub(super) fn chat_join(&self, peer: &Peer, cursor: &Cursor, packet: u32) -> io::Result<()> {
        peer.send(
            1931,
            packet,
            wire(pb::ChangeChatChannelRsp {
                status: 1,
                channel_id: cursor.world,
            }),
        )?;
        self.near_history(peer, cursor)?;
        let wc = self.chat_group(Stream::world(cursor.world));
        let mut world = wc.lock().unwrap();
        world.members.insert(peer.player.uid, peer.clone());
        emit_history(peer, 1, &world.history)
    }
    pub(super) fn chat_switch(&self, peer: &Peer, channel: u32, packet: u32) -> io::Result<()> {
        let entry = self.entry(peer)?;
        let mut cursor = entry.cursor.lock().unwrap();
        if !world_channel(channel) {
            return peer.send(
                1931,
                packet,
                wire(pb::ChangeChatChannelRsp {
                    status: pb::StatusCode::ChatChannelNotExist as i32,
                    channel_id: cursor.world,
                }),
            );
        }
        if cursor.world != channel {
            self.unsubscribe_world(peer, cursor.world);
            cursor.world_access = self.mod_revision();
            if cursor.mod_consent.is_some() {
                self.mod_access_changed();
            }
        }
        cursor.world = channel;
        let world = self.chat_group(Stream::world(channel));
        let mut world = world.lock().unwrap();
        world.members.insert(peer.player.uid, peer.clone());
        peer.send(
            1931,
            packet,
            wire(pb::ChangeChatChannelRsp {
                status: 1,
                channel_id: channel,
            }),
        )?;
        emit_history(peer, 1, &world.history)
    }
    #[cfg(test)]
    pub(super) fn publish_chat(
        &self,
        peer: &Peer,
        packet_id: u32,
        kind: i32,
        target_uid: u32,
        message: pb::ChatMsgData,
    ) -> io::Result<()> {
        let stream = store::ChatStore::stream(self, peer, kind, target_uid)?;
        self.publish_saved_chat(peer, packet_id, target_uid, store::Saved {
            stream, status: 1, seq: None, message,
        })
    }
    pub(super) fn publish_public(
        &self,
        peer: &Peer,
        stream: store::Stream,
        seq: Option<u64>,
        mut msg: pb::ChatMsgData,
        origin: String,
    ) -> io::Result<String> {
        emotes::display(&mut msg);
        let text = msg.text.clone();
        let notice = crate::network::Broadcast::new(1936, wire(pb::ChatMsgNotice {
            status: 1,
            r#type: stream.kind,
            msg: Some(msg.clone()),
        }))?;
        let group = self.chat_group(stream);
        let mut group = group.lock().unwrap();
        if let (Some(journal), Some(seq)) = (&mut group.mod_journal, seq) {
            journal.push(mod_view::committed(stream, seq, &msg, origin));
            self.mod_changed();
        }
        remember(&mut group.history, msg);
        let mut recipients = 0;
        for other in group.members.values() {
            if other.player.uid != peer.player.uid {
                notice.offer(other);
                recipients += 1;
            }
        }
        crate::telemetry::room_fanout(peer.player.uid, 1936, recipients);
        Ok(text)
    }
    pub(super) fn publish_saved_chat(
        &self,
        peer: &Peer,
        packet_id: u32,
        target_uid: u32,
        saved: store::Saved,
    ) -> io::Result<()> {
        let mut msg = saved.message;
        let kind = saved.stream.kind;
        let text = if kind != 2 {
            self.publish_public(peer, saved.stream, saved.seq, msg, String::new())?
        } else {
            self.entry(peer)?;
            emotes::display(&mut msg);
            let text = msg.text.clone();
            let notice = crate::network::Broadcast::new(1936, wire(pb::ChatMsgNotice {
                status: 1,
                r#type: kind,
                msg: Some(msg),
            }))?;
            // Do not take two cursor locks. Opposite DMs can run concurrently.
            let target = self.players[target_uid as usize % 64]
                .lock()
                .unwrap()
                .get(&target_uid)
                .cloned();
            if let Some(target) = target {
                let dest = target.cursor.lock().unwrap();
                if let Some((_, room)) = &dest.location {
                    if let Some(other) = room.lock().unwrap().members.get(&target_uid) {
                        notice.offer(&other.peer);
                    }
                }
            }
            text
        };
        peer.send(
            1934,
            packet_id,
            wire(pb::SendChatMsgRsp { status: 1, text }),
        )
    }
}
