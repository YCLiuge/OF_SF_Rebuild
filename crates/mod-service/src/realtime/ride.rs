//! A presentation-only subscription. The game owns movement, the pet and its
//! transform. The relay accepts no actor ID, position, model or scale from a peer.
use super::*;

#[cfg(test)]
mod tests;

// Both clients reject larger snapshots. Enforce the limit on activation,
// never by truncating an authoritative snapshot or by blocking a release.
const MAX_MOUNTED: usize = 4096;

#[derive(Default)]
pub(super) struct Rides {
    subscriptions: BTreeMap<u32, Subscription>,
    mounted: BTreeMap<u32, BTreeSet<u32>>,
}

struct Subscription {
    peer: String,
    scene: u32,
}

impl Rides {
    fn dismount(&mut self, scene: u32, uid: u32) -> bool {
        let Some(riders) = self.mounted.get_mut(&scene) else {
            return false;
        };
        let changed = riders.remove(&uid);
        if riders.is_empty() {
            self.mounted.remove(&scene);
        }
        changed
    }
}

fn actor(peer: &Peer) -> Option<u32> {
    peer.binding.as_ref().filter(|b| b.current())?.scene_actor()
}

impl Room {
    fn ride_event(&self, uid: u32, scene: u32, mounted: bool) {
        let event = frame(
            "RIDEMSG",
            &json!({
                "channel": self.name, "scene": scene, "uid": uid, "mounted": mounted,
            }),
        );
        for (&id, member) in &self.rides.subscriptions {
            if member.scene == scene {
                if let Some(p) = self
                    .members
                    .get(&member.peer)
                    .filter(|p| actor(p) == Some(id))
                {
                    p.send(&event, Some(&self.bytes));
                }
            }
        }
    }

    fn forget_ride(&mut self, uid: u32) {
        if let Some(old) = self.rides.subscriptions.remove(&uid) {
            if self.rides.dismount(old.scene, uid) {
                self.ride_event(uid, old.scene, false);
            }
        }
    }

    pub(super) fn leave_ride(&mut self, peer: &Peer) {
        // A revoked binding is deliberately still eligible for cleanup. A
        // late socket close must not unmount this actor's replacement socket.
        if let Some(uid) = peer.binding.as_ref().and_then(RelayBinding::scene_actor) {
            if self
                .rides
                .subscriptions
                .get(&uid)
                .is_some_and(|old| old.peer == peer.id)
            {
                self.forget_ride(uid);
            }
        }
    }

    pub(super) fn handle_ride(
        &mut self,
        session: &mut Session,
        request: &Value,
        size: usize,
    ) -> ServiceResult {
        const INVALID: Fault = Fault("bad_ride", "Expected channel, scene and sync/on/off");
        if size > 256 || !only_fields(request, &["id", "channel", "scene", "action"]) {
            return Err(INVALID);
        }
        let scene = request["scene"]
            .as_u64()
            .filter(|n| (1..=i32::MAX as u64).contains(n))
            .ok_or(INVALID)? as u32;
        let action = request["action"]
            .as_str()
            .filter(|x| matches!(*x, "sync" | "on" | "off"))
            .ok_or(INVALID)?;
        let peer = &session.peer;
        let uid = actor(peer)
            .filter(|_| peer.physical().as_deref() == Some(self.name.as_str()))
            .ok_or(Fault("ride_unbound", "A live game character is required"))?;
        // Rate limit snapshots and activations. A valid release is always
        // possible, and repeated releases never emit more notifications.
        if action != "off" && !session.ride.take(Duration::from_secs(2), 6, 1536, size) {
            return Err(Fault("ride_rate_limited", "Too many mount changes"));
        }
        let current = self
            .rides
            .subscriptions
            .get(&uid)
            .is_some_and(|s| s.peer == peer.id && s.scene == scene);
        if !current {
            if action != "sync" {
                return Err(Fault("ride_sync_required", "Subscribe to this scene first"));
            }
            self.forget_ride(uid);
            self.rides.subscriptions.insert(
                uid,
                Subscription {
                    peer: peer.id.clone(),
                    scene,
                },
            );
        }
        let (mounted, changed) = match action {
            "on" => {
                let riders = self.rides.mounted.entry(scene).or_default();
                if riders.len() >= MAX_MOUNTED && !riders.contains(&uid) {
                    return Err(Fault("ride_scene_full", "Too many riders in this scene"));
                }
                (true, riders.insert(uid))
            }
            "off" => (false, self.rides.dismount(scene, uid)),
            _ => (
                self.rides
                    .mounted
                    .get(&scene)
                    .is_some_and(|r| r.contains(&uid)),
                false,
            ),
        };
        let mut reply =
            json!({ "channel": self.name, "scene": scene, "uid": uid, "mounted": mounted });
        if action == "sync" {
            let riders: Vec<_> = self
                .rides
                .mounted
                .get(&scene)
                .into_iter()
                .flatten()
                .filter_map(|&id| {
                    let s = self.rides.subscriptions.get(&id)?;
                    (self.members.get(&s.peer).and_then(|p| actor(p)) == Some(id)).then_some(id)
                })
                .collect();
            reply["riders"] = json!(riders);
        } else if changed {
            self.ride_event(uid, scene, mounted);
        }
        // Sequence the snapshot with deltas under the same room lock. Sending
        // only enqueues a bounded frame, it never awaits a socket write.
        session.reply(request, Ok(reply));
        Ok(Value::Null)
    }
}
