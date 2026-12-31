use super::*;
use rand::random;
use std::{sync::Weak, time::Duration};
use tokio::task::JoinHandle;
const WIDTH: usize = 13;
const CELLS: usize = WIDTH * WIDTH;

pub(super) struct Board {
    id: i64,
    pub(super) seats: BTreeMap<u32, (u8, Peer)>,
    cells: [u8; CELLS],
    state: i32,
    first: u32,
    turn: u32,
    deadline: i64,
    clock: Option<JoinHandle<()>>,
}
impl Drop for Board {
    fn drop(&mut self) {
        if let Some(h) = self.clock.take() {
            h.abort()
        }
    }
}
impl Board {
    fn new(id: i64) -> Self {
        Self {
            id,
            seats: BTreeMap::new(),
            cells: [0; CELLS],
            state: 0,
            first: 0,
            turn: 0,
            deadline: 0,
            clock: None,
        }
    }
    fn player(&self, seat: u8) -> u32 {
        self.seats
            .iter()
            .find(|(_, s)| s.0 == seat)
            .map_or(0, |(&uid, _)| uid)
    }
    fn opponent(&self, uid: u32) -> u32 {
        self.seats
            .iter()
            .find(|(&id, v)| id != uid && v.0 != 0)
            .map_or(0, |(&id, _)| id)
    }
    fn notice(&self, id: u32, msg: impl Message) {
        let Ok(notice) = crate::network::Broadcast::new(id, wire(msg)) else {
            return;
        };
        for (_, p) in self.seats.values() {
            notice.offer(p);
        }
    }
    fn finish(&mut self, winner: u32, reason: i32) {
        self.state = 3;
        self.turn = 0;
        self.deadline = 0;
        if let Some(t) = self.clock.take() {
            t.abort()
        }
        for (&uid, (seat, p)) in &self.seats {
            if *seat != 0 {
                offer(
                    p,
                    4620,
                    &wire(pb::GomokuOnlineSettlementNotice {
                        status: 1,
                        id: self.id,
                        is_win: uid == winner,
                        over_reason: reason,
                        ..Default::default()
                    }),
                )
            }
        }
        self.notice(
            4608,
            pb::GomokuOnlinePlayerRemoveNotice {
                status: 1,
                id: self.id,
                winner_id: i64::from(winner),
                over_reason: reason,
            },
        );
    }
    fn expire(&mut self) {
        if self.state == 2 && self.deadline <= millis() {
            self.finish(self.opponent(self.turn), 4)
        }
    }
    fn watch_clock(&mut self, room: Weak<Mutex<Room>>, span: u64) {
        if let Some(t) = self.clock.take() {
            t.abort()
        }
        let id = self.id;
        self.deadline = millis() + span as i64;
        let deadline = self.deadline;
        self.clock = Some(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(span)).await;
            if let Some(room) = room.upgrade() {
                let mut r = room.lock().unwrap();
                if let Some(b) = r.boards.get_mut(&id) {
                    if b.state == 2 && b.deadline == deadline {
                        b.finish(b.opponent(b.turn), 4)
                    }
                }
            }
        }));
    }
    fn depart(&mut self, uid: u32) {
        let Some((seat, _)) = self.seats.get(&uid) else {
            return;
        };
        let playing = *seat != 0;
        self.notice(
            4616,
            pb::GomokuOnlinePlayerLeaveNotice {
                status: 1,
                id: self.id,
                player_id: uid,
                is_player: playing,
            },
        );
        if playing {
            if self.state == 2 {
                self.finish(self.opponent(uid), 2)
            } else if self.state != 3 {
                self.state = 0;
                self.turn = 0;
                self.first = 0;
                self.deadline = 0;
                self.cells = [0; CELLS]
            }
        }
        self.seats.remove(&uid);
    }
}
pub(super) fn depart(room: &mut Room, uid: u32) {
    if let Some(id) = room
        .boards
        .iter()
        .find(|(_, b)| b.seats.contains_key(&uid))
        .map(|(&id, _)| id)
    {
        let b = room.boards.get_mut(&id).unwrap();
        b.depart(uid);
        if b.seats.is_empty() {
            room.boards.remove(&id);
        }
    }
}
pub(crate) fn line(board: &[u8], row: usize, col: usize) -> bool {
    let stone = board[row * WIDTH + col];
    if stone == 0 {
        return false;
    }
    [(1, 0), (0, 1), (1, 1), (1, -1)]
        .into_iter()
        .any(|(dy, dx)| {
            let mut count = 1;
            for sign in [-1, 1] {
                let (mut y, mut x) = (row as i32 + sign * dy, col as i32 + sign * dx);
                while (0..13).contains(&x)
                    && (0..13).contains(&y)
                    && board[y as usize * WIDTH + x as usize] == stone
                {
                    count += 1;
                    y += sign * dy;
                    x += sign * dx;
                }
            }
            count >= 5
        })
}
pub(crate) struct Query {
    pub id: i64,
    kind: Kind,
}
enum Kind {
    Ready(u32),
    Watch,
    Get,
    Place(i32, i32),
    Leave,
    Start,
}
pub(crate) enum Answer {
    Frame(Bytes),
    Board(pb::GetGomokuOnlineChessboardRsp, Vec<(u32, bool)>),
}
fn status(code: i32) -> Answer {
    Answer::Frame(wire(pb::GomokuOnlinePlayerReadyRsp { status: code }))
}
impl Query {
    pub fn read(p: &Packet) -> Result<Self, prost::DecodeError> {
        let b = p.body.clone();
        let (id, kind) = match p.msg_id {
            4602 => {
                let q = pb::GomokuOnlinePlayerReadyReq::decode(b)?;
                (q.id, Kind::Ready(q.coin_num))
            }
            4604 => (pb::GomokuOnlinePlayerWatchReq::decode(b)?.id, Kind::Watch),
            4609 => (pb::GetGomokuOnlineChessboardReq::decode(b)?.id, Kind::Get),
            4611 => {
                let q = pb::GomokuOnlinePlayerPlaceStoneReq::decode(b)?;
                (q.id, Kind::Place(q.row, q.col))
            }
            4614 => (pb::GomokuOnlinePlayerLeaveReq::decode(b)?.id, Kind::Leave),
            _ => (
                pb::GomokuOnlinePlayerStartPlayReq::decode(b)?.id,
                Kind::Start,
            ),
        };
        Ok(Self { id, kind })
    }
}
impl Scene {
    pub fn remove_board(&self, key: Key, id: i64) {
        if let Some(room) = self.existing_room(key) {
            if let Some(mut b) = room.lock().unwrap().boards.remove(&id) {
                if b.state != 3 {
                    b.finish(0, 3)
                }
            }
        }
    }
    pub fn board(&self, key: Key, p: &Peer, q: Query, span: u64, exists: bool) -> Answer {
        let Some(room) = self.existing_room(key) else {
            return status(3);
        };
        let mut r = room.lock().unwrap();
        let uid = p.player.uid;
        if !r
            .members
            .get(&uid)
            .is_some_and(|m| m.peer.generation == p.generation && m.peer.room_team() == 0)
        {
            return status(3);
        }
        if !exists {
            return status(1706);
        }
        let id = q.id;
        if let Some(b) = r.boards.get_mut(&id) {
            b.expire()
        }
        if matches!(q.kind, Kind::Get) {
            let blank = Board::new(id);
            let b = r.boards.get(&id).unwrap_or(&blank);
            let mut persons: Vec<_> = b.seats.iter().map(|(&id, (seat, _))| (*seat, id)).collect();
            persons.sort_unstable();
            return Answer::Board(
                pb::GetGomokuOnlineChessboardRsp {
                    status: 1,
                    board_state: b.state,
                    next_player_id: b.turn,
                    turn_deadline: b.deadline,
                    board: b.cells.into_iter().map(i32::from).collect(),
                    ..Default::default()
                },
                persons.into_iter().map(|(s, id)| (id, s != 0)).collect(),
            );
        }
        if matches!(q.kind, Kind::Ready(_) | Kind::Watch) {
            let playing = matches!(q.kind, Kind::Ready(_));
            if matches!(q.kind,Kind::Ready(n) if n!=0)
                || r.boards.iter().any(|(&other, b)| {
                    b.seats
                        .get(&uid)
                        .is_some_and(|(seat, _)| other != id || (*seat != 0) != playing)
                })
            {
                return status(3);
            }
            let b = r.boards.entry(id).or_insert_with(|| Board::new(id));
            if playing && b.state == 3 {
                b.seats.retain(|_, (n, _)| *n == 0);
                b.state = 0;
                b.first = 0;
                b.turn = 0;
                b.cells = [0; CELLS];
            }
            if b.seats.contains_key(&uid) {
                return status(1);
            }
            let seat = if !playing {
                0
            } else if b.state != 2 && b.player(1) == 0 {
                1
            } else if b.state != 2 && b.player(2) == 0 {
                2
            } else {
                return status(3);
            };
            b.seats.insert(uid, (seat, p.clone()));
            if seat == 0 {
                b.notice(
                    4607,
                    pb::GomokuOnlinePlayerWatchNotice {
                        status: 1,
                        id,
                        player_id: uid,
                    },
                )
            } else {
                let (first, second) = (b.player(1), b.player(2));
                if first != 0 && second != 0 {
                    b.state = 1;
                    b.first = if random() { first } else { second }
                }
                b.notice(
                    4606,
                    pb::GomokuOnlinePlayerNotice {
                        status: 1,
                        player1_id: i64::from(first),
                        player2_id: i64::from(second),
                        first_player_id: i64::from(b.first),
                    },
                )
            }
            return status(1);
        }
        let Some(b) = r.boards.get_mut(&id) else {
            return status(3);
        };
        let Some(&(seat, _)) = b.seats.get(&uid) else {
            return status(3);
        };
        match q.kind {
            Kind::Leave => {
                b.depart(uid);
                if b.seats.is_empty() {
                    r.boards.remove(&id);
                }
                status(1)
            }
            Kind::Start if seat != 0 && matches!(b.state, 1 | 2) => {
                if b.state == 1 {
                    b.state = 2;
                    b.turn = b.first;
                    b.cells = [0; CELLS];
                    b.watch_clock(Arc::downgrade(&room), span);
                    b.notice(
                        4619,
                        pb::GomokuOnlinePlayerStartPlayNotice {
                            status: 1,
                            id,
                            first_player_id: b.first,
                            turn_deadline: b.deadline,
                        },
                    )
                }
                Answer::Frame(wire(pb::GomokuOnlinePlayerStartPlayRsp {
                    status: 1,
                    turn_deadline: b.deadline,
                }))
            }
            Kind::Place(row, col)
                if b.state == 2
                    && b.turn == uid
                    && (0..13).contains(&row)
                    && (0..13).contains(&col) =>
            {
                let idx = row as usize * WIDTH + col as usize;
                if b.cells[idx] != 0 {
                    return status(3);
                }
                let stone = if b.first == uid { 1 } else { 2 };
                b.cells[idx] = stone;
                let win = line(&b.cells, row as usize, col as usize);
                let done = win || !b.cells.contains(&0);
                if done {
                    b.turn = 0;
                    b.deadline = 0
                } else {
                    b.turn = b.opponent(uid);
                    b.watch_clock(Arc::downgrade(&room), span)
                }
                b.notice(
                    4613,
                    pb::GomokuOnlinePlayerPlaceStoneNotice {
                        status: 1,
                        id,
                        row,
                        col,
                        chess: i32::from(stone),
                        next_player_id: b.turn,
                        turn_deadline: b.deadline,
                        is_win: win,
                    },
                );
                if done {
                    b.finish(if win { uid } else { 0 }, if win { 1 } else { 0 })
                }
                Answer::Frame(wire(pb::GomokuOnlinePlayerPlaceStoneRsp {
                    status: 1,
                    is_win: win,
                    next_player_id: b.turn,
                    turn_deadline: b.deadline,
                }))
            }
            _ => status(3),
        }
    }
}
