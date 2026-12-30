use super::*;
pub(super) struct Visit {
    pub did: u32,
    pub home: pb::ScenePlayer,
    settled_boss_actors: Vec<u32>,
}

pub(super) struct BossReturn {
    since: std::time::Instant,
    // A first cleanup packet and retries of that same packet only.
    actors: Vec<(u32, Option<u32>)>,
}
impl Scene {
    pub fn publish_life(&self, p: &Peer, scope: i64, down: &[i64]) -> io::Result<()> {
        let entry = self.entry(p)?;
        let c = entry.cursor.lock().unwrap();
        let (_, room) = c.location.as_ref().ok_or_else(gone)?;
        let mut r = room.lock().unwrap();
        let owner = r.members.get_mut(&p.player.uid).ok_or_else(gone)?;
        // Multiplayer round life is transient. Never persist it into the public actor.
        let mut preview = (scope < 0).then(|| owner.view.clone());
        let view = preview.as_mut().unwrap_or(&mut owner.view);
        if let Some(team) = &mut view.team {
            crate::dungeon::life::apply(team, down);
        }
        if let Some(preview) = preview {
            r.publish_view(p, 8, false, &preview)
        } else {
            publish_actor(&r, p, 8, false)
        }
    }
    pub fn dungeon(&self, p: &Peer) -> Option<u32> {
        self.entry(p)
            .ok()?
            .cursor
            .lock()
            .unwrap()
            .instance
            .as_ref()
            .map(|v| v.did)
    }
    pub fn dungeon_lead(&self, p: &Peer) -> Option<pb::SceneCharacter> {
        let entry = self.entry(p).ok()?;
        let c = entry.cursor.lock().unwrap();
        c.instance.as_ref()?;
        let (_, room) = c.location.as_ref()?;
        let r = room.lock().unwrap();
        r.members
            .get(&p.player.uid)?
            .view
            .team
            .as_ref()?
            .char1
            .clone()
    }
    pub fn start_instance(&self, p: &Peer, did: u32, team: pb::SceneTeam) -> io::Result<()> {
        *p.active_flag.lock().unwrap() = None;
        let entry = self.entry(p)?;
        let mut c = entry.cursor.lock().unwrap();
        let (key, old) = c.location.clone().ok_or_else(gone)?;
        c.boss_return = None;
        if let Some(visit) = &mut c.instance {
            visit.settled_boss_actors.clear();
            let mut room = old.lock().unwrap();
            let m = room.members.get_mut(&p.player.uid).ok_or_else(gone)?;
            m.view.team = Some(team);
            return Ok(());
        }
        // Keep the home reservation (including its garden) while the player
        // is hidden in a private room. Returning reuses it, disconnect releases it.
        let home = self.detach(&old, p, false).ok_or_else(gone)?;
        let mut view = home.clone();
        view.team = Some(team);
        let mut room = Room::default();
        c.room_access = self.mod_revision();
        room.members.insert(
            p.player.uid,
            Member {
                peer: p.clone(),
                public_visit: 0,
                mod_generation: c.room_access,
                restored: crate::profile::roster::restored(&p.resource_version),
                view,
                seat: None,
                mount: None,
                last_record: None,
            },
        );
        c.loading.set(None);
        c.instance = Some(Visit {
            did,
            home,
            settled_boss_actors: Vec::new(),
        });
        c.location = Some((key, Arc::new(Mutex::new(room))));
        if c.mod_consent.is_some() {
            self.mod_access_changed();
        }
        Ok(())
    }
    pub(crate) fn confirm_boss_settlement(
        &self,
        p: &Peer,
        did: u32,
        actors: Vec<u32>,
    ) -> io::Result<()> {
        let entry = self.entry(p)?;
        let mut c = entry.cursor.lock().unwrap();
        if let Some(visit) = c.instance.as_mut().filter(|visit| visit.did == did) {
            visit.settled_boss_actors = actors;
        }
        Ok(())
    }

    pub(crate) fn boss_return_ack(
        &self,
        p: &Peer,
        actor: u32,
        packet: u32,
        dead: bool,
    ) -> io::Result<bool> {
        let entry = self.entry(p)?;
        let mut c = entry.cursor.lock().unwrap();
        if c.boss_return.is_none() {
            return Ok(false);
        }
        if c.instance.is_some()
            || p.room_team() != 0
            || c.location.is_none()
            || c.boss_return
                .as_ref()
                .is_some_and(|r| r.since.elapsed() > std::time::Duration::from_secs(10))
        {
            c.boss_return = None;
            return Ok(false);
        }
        let Some(r) = c.boss_return.as_mut() else {
            return Ok(false);
        };
        if dead {
            // A new public death must be dealt with in the public scope.
            r.actors.retain(|(id, _)| *id != actor);
            return Ok(false);
        }
        let Some((_, first)) = r.actors.iter_mut().find(|(id, _)| *id == actor) else {
            return Ok(false);
        };
        match *first {
            Some(old) => Ok(packet != 0 && old == packet),
            None => {
                *first = Some(packet);
                Ok(true)
            }
        }
    }

    pub fn end_instance(&self, p: &Peer) -> io::Result<()> {
        let entry = self.entry(p)?;
        let mut c = entry.cursor.lock().unwrap();
        let key = c.location.as_ref().ok_or_else(gone)?.0;
        if let Some(v) = c.instance.take() {
            let mut actors = Vec::new();
            if !v.settled_boss_actors.is_empty() && p.room_team() == 0 {
                // Read the private view before restoring home. A mid-fight
                // revive has already cleared is_dead and grants no cleanup.
                let room = c.location.as_ref().ok_or_else(gone)?.1.lock().unwrap();
                if let Some(team) = room
                    .members
                    .get(&p.player.uid)
                    .filter(|m| m.peer.generation == p.generation)
                    .and_then(|m| m.view.team.as_ref())
                {
                    for hero in [&team.char1, &team.char2, &team.char3]
                        .into_iter()
                        .flatten()
                    {
                        if hero.is_dead
                            && hero.char_id != 0
                            && v.settled_boss_actors.contains(&hero.char_id)
                        {
                            actors.push((hero.char_id, None));
                        }
                    }
                }
            }
            self.attach(p, &mut c, key, v.home, None)?;
            if !actors.is_empty() {
                c.boss_return = Some(Box::new(BossReturn {
                    since: std::time::Instant::now(),
                    actors,
                }));
            }
        } else if let Some((_, room)) = &c.location {
            send_snapshot(&room.lock().unwrap(), key, p, &c)?;
        }
        Ok(())
    }
    pub fn update_dungeon(&self, p: &Peer, data: pb::DungeonData) {
        if let Ok(entry) = self.entry(p) {
            entry
                .cursor
                .lock()
                .unwrap()
                .dungeons
                .insert(data.dungeon_id, data);
        }
    }
}
