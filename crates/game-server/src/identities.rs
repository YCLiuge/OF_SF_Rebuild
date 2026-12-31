//! A historical role may have a stable database key, a native player ID and a public label.
//! The database tracks sparse alias changes. Packet handling never reads PostgreSQL.
mod fields;
mod publication;
#[cfg(test)]
mod tests;
mod translate;
use prost::bytes::Bytes;
pub(crate) use publication::{commit, refresh, reload, watch_changes};
#[cfg(test)]
pub(crate) use publication::with_test_aliases;
use std::{collections::HashMap, io};

#[derive(Clone, Copy)]
enum Field {
    Wire,
    Label,
    WireText,
    Nested(usize),
}
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Direction {
    Input,
    Output,
}
#[derive(Default, Clone)]
struct Labels {
    by_key: HashMap<u32, (u32, u32)>,
    by_wire: HashMap<u32, u32>,
    by_label: HashMap<u32, u32>,
    different_wire: usize,
}
impl Labels {
    fn insert(&mut self, key: u32, wire: u32, label: u32) {
        if key == wire && key == label {
            return;
        }
        self.by_key.insert(key, (wire, label));
        self.by_wire.insert(wire, key);
        self.by_label.insert(label, key);
        self.different_wire += usize::from(key != wire);
    }
    fn remove(&mut self, key: u32) {
        if let Some((wire, label)) = self.by_key.remove(&key) {
            self.by_wire.remove(&wire);
            self.by_label.remove(&label);
            self.different_wire -= usize::from(key != wire);
        }
    }
    fn number(&self, id: u32, label: bool, direction: Direction) -> u32 {
        if id == 0 {
            return 0;
        }
        if direction == Direction::Output {
            return self
                .by_key
                .get(&id)
                .map_or(id, |&(wire, public)| if label { public } else { wire });
        }
        let index = if label { &self.by_label } else { &self.by_wire };
        index.get(&id).copied().unwrap_or_else(|| {
            if self.by_key.contains_key(&id)
                || self.by_label.contains_key(&id)
                || self.by_wire.contains_key(&id)
            {
                u32::MAX
            } else {
                id
            }
        })
    }
}
pub(crate) fn public(key: u32) -> u32 {
    publication::with_index(|idx| idx.map_or(key, |ids| ids.number(key, true, Direction::Output)))
}
/// Text search must resolve a label against the same published index as profile replies.
pub(crate) fn key_for_public(label: u32) -> Option<u32> {
    let key = publication::with_index(|idx| {
        idx.map_or(label, |ids| ids.number(label, true, Direction::Input))
    });
    (key != u32::MAX && key != 0).then_some(key)
}
pub(crate) fn wire_id(key: u32) -> u32 {
    publication::with_index(|idx| idx.map_or(key, |ids| ids.number(key, false, Direction::Output)))
}
/// Check all four mappings in one generation before admitting a player.
pub(crate) fn published(key: u32, wire: u32, label: u32) -> bool {
    publication::with_index(|idx| match idx {
        None => key == wire && key == label,
        Some(ids) => {
            ids.number(key, false, Direction::Output) == wire
                && ids.number(key, true, Direction::Output) == label
                && ids.number(wire, false, Direction::Input) == key
                && ids.number(label, true, Direction::Input) == key
        }
    })
}
pub(crate) fn packet(id: u32, bytes: Bytes, direction: Direction) -> io::Result<Bytes> {
    publication::with_index(|idx| {
        let Some(labels) = idx else { return Ok(bytes) };
        let Some(message) = fields::packet(id) else {
            return Ok(bytes);
        };
        if labels.different_wire == 0
            && direction == Direction::Output
            && !fields::CONTAINS_LABEL[message]
        {
            return Ok(bytes);
        }
        Ok(translate::message(message, &bytes, labels, direction, 0)?
            .map(Bytes::from)
            .unwrap_or(bytes))
    })
}
