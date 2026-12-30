//! Per-delivery relay authorization. The game owns identity, current channel,
//! login generation and relationships. No message content enters the game.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Role {
    uid: u32,
    generation: u64,
    epoch: i64,
    consent: u64,
    channel: u32,
    access: u64,
}

pub(super) struct Pair {
    request: p::CheckPrivateEmoji,
    roles: [Role; 2],
}

fn denied() -> Failure {
    failure(ErrorCode::PermissionDenied)
}

fn permitted(same_channel: bool, forward: i32, reverse: i32) -> bool {
    // An absent relationship is status 0. Pending requests cannot authorize
    // remote delivery. A block (3) or any unknown status denies both ways.
    matches!(forward, 0..=2)
        && matches!(reverse, 0..=2)
        && (same_channel || (forward == 2 && reverse == 2))
}

impl<W: AsyncWrite + Unpin> State<'_, W> {
    fn relay_role(&self, id: u64, nick: Option<&str>) -> Result<Role, Failure> {
        let binding = self.binding(id)?;
        let ticket = &binding.ticket;
        let (uid, generation) = ticket.role();
        let cap = Capability::ChatPublicSend;
        if !allows(ticket.capabilities, cap)
            || self.roles.get(&(uid, generation)) != Some(&id)
            || !current_peer(uid).is_some_and(|peer| {
                peer.generation == generation
                    && peer.mod_session_active()
                    && peer.player.epoch == ticket.peer.player.epoch
            })
        {
            return Err(denied());
        }
        self.runtime
            .scene
            .with_mod_role(&ticket.peer, ticket.consent, cap, |role| {
                let Some(ModScope {
                    key: ModKey::Nearby(_, channel),
                    access,
                }) = role.scope(cap, PublicChatKind::Nearby)
                else {
                    return Err(denied());
                };
                if channel == 0
                    || access == 0
                    || nick.is_some_and(|nick| !role.matches_emoji_nick(nick))
                    || !binding.scopes.iter().any(|s| {
                        s.access_generation == access
                            && s.stream.is_some_and(|stream| {
                                stream.kind == PublicChatKind::Nearby as i32
                                    && stream.channel_id == channel
                            })
                    })
                {
                    return Err(denied());
                }
                Ok(Role {
                    uid,
                    generation,
                    epoch: ticket.peer.player.epoch,
                    consent: ticket.consent,
                    channel,
                    access,
                })
            })
    }

    pub(super) fn check_relay_speech(&self, req: p::CheckRelaySpeech) -> ResultReply {
        let fingerprint = req
            .fingerprint
            .try_into()
            .map_err(|_| failure(ErrorCode::InvalidArgument))?;
        let sender = self.relay_role(req.binding_id, None)?;
        if (sender.channel, sender.access) != (req.channel_id, req.access_generation) {
            return Err(failure(ErrorCode::ScopeChanged));
        }
        let peer = &self.binding(req.binding_id)?.ticket.peer;
        if !crate::moderation::relay_allowed(peer, Some(fingerprint), false) {
            return Err(failure(ErrorCode::ChatRejected));
        }
        Ok(Reply::RelaySpeechAllowed(p::RelaySpeechAllowed {}))
    }

    fn emoji_roles(&self, req: &p::CheckPrivateEmoji) -> Result<[Role; 2], Failure> {
        // Never hold two player locks. If the scene changed while reading the
        // pair, recheck the first party. Unrelated channel changes are harmless.
        let before = self.runtime.scene.mod_access_version();
        let sender = self.relay_role(req.sender_binding_id, Some(&req.sender_nick))?;
        let target = self.relay_role(req.target_binding_id, Some(&req.target_nick))?;
        if sender.uid == target.uid {
            return Err(denied());
        }
        if before != self.runtime.scene.mod_access_version()
            && sender != self.relay_role(req.sender_binding_id, Some(&req.sender_nick))?
        {
            return Err(failure(ErrorCode::ScopeChanged));
        }
        Ok([sender, target])
    }

    pub(super) fn begin_private_emoji(
        &mut self,
        id: u64,
        request: p::CheckPrivateEmoji,
    ) -> Result<(), Failure> {
        if self.commands.len() >= MAX_REQUESTS {
            return Err(failure(ErrorCode::Overloaded));
        }
        if request.sender_binding_id == request.target_binding_id
            || [&request.sender_nick, &request.target_nick]
                .iter()
                .any(|name| name.is_empty() || name.encode_utf16().count() > 32)
        {
            return Err(failure(ErrorCode::InvalidArgument));
        }
        let roles = self.emoji_roles(&request)?;
        let peer = &self.binding(request.sender_binding_id)?.ticket.peer;
        if !crate::moderation::relay_allowed(peer, None, true) {
            return Err(denied());
        }
        let pair = Pair { request, roles };
        let db = self.runtime.accounts.pool.clone();
        self.commands.spawn(async move {
            let result = timeout(Duration::from_secs(2), pair.check(&db))
                .await
                .unwrap_or_else(|_| Err(failure(ErrorCode::Unavailable)));
            (id, Authorization::PrivateEmoji(pair), result)
        });
        Ok(())
    }
}

impl Pair {
    async fn check(&self, db: &PgPool) -> ResultReply {
        let [a, b] = self.roles;
        // One consistent snapshot, two player PKs and two (owner, other_uid)
        // PKs. Match current database names byte-for-byte, not aliases.
        let (forward, reverse) = sqlx::query_as::<_, (i32, i32)>(
            r#"SELECT coalesce(f.status,0), coalesce(r.status,0)
               FROM of_native_players a
               JOIN of_native_players b ON b.uid=$2
               LEFT JOIN of_native_friends f ON f.owner=a.uid AND f.other_uid=b.uid
               LEFT JOIN of_native_friends r ON r.owner=b.uid AND r.other_uid=a.uid
               WHERE a.uid=$1 AND a.epoch=$3 AND b.epoch=$4
                 AND a.name COLLATE "C"=$5 AND b.name COLLATE "C"=$6"#,
        )
        .bind(i64::from(a.uid))
        .bind(i64::from(b.uid))
        .bind(a.epoch)
        .bind(b.epoch)
        .bind(&self.request.sender_nick)
        .bind(&self.request.target_nick)
        .fetch_optional(db)
        .await
        .map_err(|_| failure(ErrorCode::Unavailable))?
        .ok_or_else(denied)?;
        if !permitted(a.channel == b.channel, forward, reverse) {
            return Err(denied());
        }
        Ok(Reply::PrivateEmojiAllowed(p::PrivateEmojiAllowed {
            sender_checked: true,
        }))
    }

    pub(super) fn recheck<W: AsyncWrite + Unpin>(
        &self,
        state: &State<'_, W>,
    ) -> Result<(), Failure> {
        if state.emoji_roles(&self.request)? != self.roles {
            return Err(failure(ErrorCode::ScopeChanged));
        }
        // A mute can start during the existing relationship lookup. Do not
        // consume the sender's rate budget twice or silence the recipient.
        if crate::moderation::muted(self.roles[0].uid) {
            return Err(denied());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_emoji_requires_mutual_friends_outside_the_channel_and_respects_blocks() {
        for f in -1..=4 {
            for r in -1..=4 {
                assert_eq!(permitted(false, f, r), (f, r) == (2, 2));
                assert_eq!(
                    permitted(true, f, r),
                    [0, 1, 2].contains(&f) && [0, 1, 2].contains(&r)
                );
            }
        }
    }

    #[test]
    fn private_emoji_ipc_tags_are_additive() {
        let req = p::ClientFrame {
            request_id: 1,
            body: Some(Request::CheckPrivateEmoji(p::CheckPrivateEmoji {
                sender_binding_id: 7,
                target_binding_id: 8,
                sender_nick: "A".into(),
                target_nick: "B".into(),
            })),
        };
        assert_eq!(
            req.encode_to_vec(),
            [8, 1, 74, 10, 8, 7, 16, 8, 26, 1, 65, 34, 1, 66]
        );
        let reply = p::Reply {
            request_id: 1,
            result: Some(Reply::PrivateEmojiAllowed(p::PrivateEmojiAllowed::default())),
        };
        assert_eq!(reply.encode_to_vec(), [8, 1, 82, 0]);
        let checked = p::Reply {
            request_id: 1,
            result: Some(Reply::PrivateEmojiAllowed(p::PrivateEmojiAllowed {
                sender_checked: true,
            })),
        };
        assert_eq!(checked.encode_to_vec(), [8, 1, 82, 2, 8, 1]);
    }
}
