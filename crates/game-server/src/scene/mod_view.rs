//! The optional extension sees projections of the existing Scene and Chat state.
use super::*;
use crate::mod_extension::failure;
use of_mod_protocol::extension::{
    member_changed::Kind as MemberKind, stream_event::Body, Capability, ErrorCode, Failure,
    MemberChanged, PublicChatCommitted, PublicChatKind, PublicChatSendScope, PublicChatStream,
    RoomMember,
};
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::Notify;

pub(crate) struct ModAuthority {
    next: AtomicU64,
    version: AtomicU64,
    notice: Notify,
}

impl ModAuthority {
    pub(crate) fn invalidate(&self) {
        self.version.fetch_add(1, Ordering::Release);
        self.notice.notify_one();
    }
}

#[derive(Clone, Copy)]
pub(super) struct Consent {
    id: u64,
    capabilities: u8,
}

impl Consent {
    pub(super) fn binds(self, id: u64) -> bool {
        self.id == id && allows(self.capabilities, Capability::RoleBind)
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(crate) enum ModKey {
    Room(u32, u32),
    Nearby(u32, u32),
    World(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ModScope {
    pub(crate) key: ModKey,
    pub(crate) access: u64,
}

impl ModKey {
    pub(super) fn chat_stream(self) -> Option<store::Stream> {
        match self {
            Self::Nearby(scene, channel) => Some(store::Stream::nearby((scene, channel))),
            Self::World(channel) => Some(store::Stream::world(channel)),
            Self::Room(..) => None,
        }
    }
    pub(crate) fn public_chat(self) -> Option<PublicChatStream> {
        let (kind, channel_id) = match self {
            Self::Room(..) => return None,
            Self::Nearby(_, id) => (PublicChatKind::Nearby, id),
            Self::World(id) => (PublicChatKind::World, id),
        };
        Some(PublicChatStream {
            kind: kind as i32,
            channel_id,
        })
    }
}

pub(crate) struct ModRole<'a> {
    peer: &'a Peer,
    cursor: &'a Cursor,
    capabilities: u8,
}

pub(crate) fn allows(bits: u8, cap: Capability) -> bool {
    bits & (1 << cap as u8) != 0
}

impl ModRole<'_> {
    // A rename updates the scene member immediately. The login snapshot in
    // peer.player.name may keep the previous name until the next login.
    #[cfg(windows)]
    pub(crate) fn matches_emoji_nick(&self, nick: &str) -> bool {
        self.cursor.location.as_ref().is_some_and(|(_, room)| {
            room.lock()
                .unwrap()
                .members
                .get(&self.peer.player.uid)
                .is_some_and(|member| {
                    member.peer.generation == self.peer.generation
                        && member.view.player_name == nick
                })
        })
    }

    pub(crate) fn scope(&self, name: Capability, kind: PublicChatKind) -> Option<ModScope> {
        if !allows(self.capabilities, name) {
            return None;
        }
        let (key, _) = self.cursor.location.as_ref()?;
        let regular = self.cursor.instance.is_none() && self.peer.room_team() == 0;
        let (key, access) = match (name, kind) {
            (Capability::SceneMembersWatch, _) if regular => {
                (ModKey::Room(key.0, key.1), self.cursor.room_access)
            }
            (Capability::ChatPublicWatch | Capability::ChatPublicSend, PublicChatKind::Nearby)
                if regular && public_channel(key.1) =>
            {
                (ModKey::Nearby(key.0, key.1), self.cursor.room_access)
            }
            (Capability::ChatPublicWatch | Capability::ChatPublicSend, PublicChatKind::World)
                if world_channel(self.cursor.world) =>
            {
                (ModKey::World(self.cursor.world), self.cursor.world_access)
            }
            _ => return None,
        };
        Some(ModScope { key, access })
    }

    pub(crate) fn scopes(&self) -> Vec<PublicChatSendScope> {
        [PublicChatKind::Nearby, PublicChatKind::World]
            .into_iter()
            .filter_map(|kind| self.scope(Capability::ChatPublicSend, kind))
            .map(|scope| PublicChatSendScope {
                stream: scope.key.public_chat(),
                access_generation: scope.access,
            })
            .collect()
    }
}

const WINDOW: usize = 128;

pub(super) struct Journal<T> {
    generation: u64,
    sequence: u64,
    updates: VecDeque<T>,
}

impl<T> Journal<T> {
    fn new(generation: u64) -> Self {
        Self {
            generation,
            sequence: 0,
            updates: VecDeque::new(),
        }
    }

    pub(super) fn push(&mut self, item: T) {
        self.sequence += 1;
        if self.updates.len() == WINDOW {
            self.updates.pop_front();
        }
        self.updates.push_back(item);
    }

    fn feed(&self, after: Option<(u64, u64)>, encode: fn(T) -> Body) -> Result<ModFeed, Failure>
    where
        T: Clone,
    {
        let mut updates = Vec::new();
        if let Some((generation, sequence)) = after {
            let low = self.sequence - self.updates.len() as u64;
            if generation != self.generation || !(low..=self.sequence).contains(&sequence) {
                return Err(failure(ErrorCode::ResumeRequired));
            }
            updates.extend(
                self.updates
                    .iter()
                    .skip((sequence - low) as usize)
                    .take(16)
                    .cloned()
                    .zip(sequence + 1..)
                    .map(|(item, id)| (id, encode(item))),
            );
        }
        Ok(ModFeed {
            generation: self.generation,
            sequence: self.sequence,
            updates,
        })
    }
}

pub(crate) struct ModFeed {
    pub(crate) generation: u64,
    pub(crate) sequence: u64,
    pub(crate) updates: Vec<(u64, Body)>,
}

impl Scene {
    pub(crate) fn enable_mod_view(&self) {
        self.mod_state.get_or_init(|| {
            Arc::new(ModAuthority {
                next: AtomicU64::new((rand::random::<u64>() >> 2) + 1),
                version: AtomicU64::new(0),
                notice: Notify::new(),
            })
        });
    }

    pub(super) fn mod_revision(&self) -> u64 {
        self.mod_state
            .get()
            .map_or(0, |state| state.next.fetch_add(1, Ordering::Relaxed))
    }

    pub(super) fn mod_changed(&self) {
        if let Some(state) = self.mod_state.get() {
            state.notice.notify_one();
        }
    }

    pub(super) fn mod_access_changed(&self) {
        if let Some(state) = self.mod_state.get() {
            state.invalidate();
        }
    }

    pub(crate) fn mod_access_version(&self) -> u64 {
        self.mod_state
            .get()
            .map_or(0, |state| state.version.load(Ordering::Acquire))
    }

    pub(crate) async fn mod_notification(&self) {
        self.mod_state
            .get()
            .expect("extension projections enabled")
            .notice
            .notified()
            .await;
    }

    pub(crate) fn mod_consent(&self, peer: &Peer, bits: u8) -> Result<u64, Failure> {
        let entry = self
            .entry(peer)
            .map_err(|_| failure(ErrorCode::BindRequired))?;
        let mut cursor = entry.cursor.lock().unwrap();
        if bits != 0 {
            let state = self
                .mod_state
                .get()
                .ok_or_else(|| failure(ErrorCode::Unavailable))?;
            peer.attach_mod_authority(state);
        }
        if cursor.location.is_none() || !peer.mod_session_active() {
            return Err(failure(ErrorCode::BindRequired));
        }
        if bits == 0 {
            cursor.mod_consent = None;
            self.mod_access_changed();
            return Ok(0);
        }
        if let Some(consent) = cursor.mod_consent.filter(|c| c.capabilities == bits) {
            return Ok(consent.id);
        }
        let id = self.mod_revision();
        cursor.mod_consent = Some(Consent {
            id,
            capabilities: bits,
        });
        self.mod_access_changed();
        Ok(id)
    }

    pub(crate) fn with_mod_role<T>(
        &self,
        peer: &Peer,
        consent: u64,
        cap: Capability,
        run: impl FnOnce(ModRole<'_>) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let entry = self
            .entry(peer)
            .map_err(|_| failure(ErrorCode::BindRequired))?;
        let cursor = entry.cursor.lock().unwrap();
        let auth = cursor
            .mod_consent
            .filter(|c| c.id == consent)
            .ok_or_else(|| failure(ErrorCode::BindRequired))?;
        if !peer.mod_session_active() || cursor.location.is_none() {
            return Err(failure(ErrorCode::BindRequired));
        }
        if !allows(auth.capabilities, cap) {
            return Err(failure(ErrorCode::PermissionDenied));
        }
        run(ModRole {
            peer,
            cursor: &cursor,
            capabilities: auth.capabilities,
        })
    }

    pub(super) fn mod_member_changed(
        &self,
        room: &mut Room,
        uid: u32,
        generation: u64,
        joined: bool,
    ) {
        if let Some(journal) = &mut room.mod_journal {
            journal.push(MemberChanged {
                member: Some(RoomMember {
                    role_uid: uid,
                    member_generation: generation,
                }),
                kind: if joined {
                    MemberKind::Joined
                } else {
                    MemberKind::Left
                } as i32,
            });
            self.mod_changed();
        }
    }

    pub(crate) fn mod_room_feed(
        &self,
        peer: &Peer,
        consent: u64,
        scope: ModScope,
        after: Option<(u64, u64)>,
        snapshot: bool,
    ) -> Result<(ModFeed, Option<Vec<RoomMember>>), Failure> {
        let cap = Capability::SceneMembersWatch;
        self.with_mod_role(peer, consent, cap, |role| {
            if role.scope(cap, PublicChatKind::Unspecified) != Some(scope) {
                return Err(failure(ErrorCode::ScopeChanged));
            }
            let (_, room) = role.cursor.location.as_ref().expect("checked scene");
            let mut room = room.lock().unwrap();
            let journal = room
                .mod_journal
                .get_or_insert_with(|| Journal::new(self.mod_revision()));
            let feed = journal.feed(after, Body::MemberChanged)?;
            let mut members = None;
            if snapshot {
                if room.members.len() > 65_536 {
                    return Err(failure(ErrorCode::SnapshotTooLarge));
                }
                members = Some(
                    room.members
                        .values()
                        .filter(|m| m.peer.room_team() == 0)
                        .map(|m| RoomMember {
                            role_uid: m.peer.player.uid,
                            member_generation: m.mod_generation,
                        })
                        .collect(),
                );
            }
            Ok((feed, members))
        })
    }

    pub(crate) fn mod_chat_feed(
        &self,
        peer: &Peer,
        consent: u64,
        scope: ModScope,
        after: Option<(u64, u64)>,
    ) -> Result<ModFeed, Failure> {
        let cap = Capability::ChatPublicWatch;
        let kind = scope
            .key
            .public_chat()
            .ok_or_else(|| failure(ErrorCode::InvalidArgument))?;
        self.with_mod_role(peer, consent, cap, |role| {
            if role.scope(cap, PublicChatKind::try_from(kind.kind).unwrap()) != Some(scope) {
                return Err(failure(ErrorCode::ScopeChanged));
            }
            let stream = scope
                .key
                .chat_stream()
                .ok_or_else(|| failure(ErrorCode::InvalidArgument))?;
            let group = self.chat_group(stream);
            let mut group = group.lock().unwrap();
            let journal = group
                .mod_journal
                .get_or_insert_with(|| Journal::new(self.mod_revision()));
            journal.feed(after, Body::PublicChatCommitted)
        })
    }
}

pub(super) fn committed(
    stream: store::Stream,
    message_id: u64,
    msg: &pb::ChatMsgData,
    origin_module_id: String,
) -> PublicChatCommitted {
    PublicChatCommitted {
        stream: if stream.kind == 0 {
            ModKey::Nearby(stream.sub as u32, stream.room as u32)
        } else {
            ModKey::World(stream.room as u32)
        }
        .public_chat(),
        message_id,
        author_role_uid: msg.player_id,
        text: msg.text.clone(),
        origin_module_id,
        native_expression_id: msg.expression,
        sent_at_unix_ms: msg.send_time as u64,
    }
}
