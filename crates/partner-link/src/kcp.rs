//! Small message-mode peer for the 25-byte / 16-bit fragment wire format.
//! Acknowledges in-window pushes, reorders, handles loss and respects peer backpressure.
//! No stream mode, address discovery or unbounded out-of-order message allocation.
use super::ipc::Fault;
use std::collections::{BTreeMap, VecDeque};
const PUSH: u8 = 81;
const ACK: u8 = 82;
const ASK: u8 = 83;
const TELL: u8 = 84;
const HEADER: usize = 25;
const MTU: usize = 1400;
const MSS: usize = 1130;
const MAX_FRAG: usize = 64;
const WINDOW: u32 = 128;
const MAX_MESSAGE: usize = 66 * 1024;
const QUEUE: usize = 384;

type Result<T> = std::result::Result<T, Fault>;
#[derive(Clone, Debug)]
struct Part {
    sn: u32,
    frg: u16,
    body: Vec<u8>,
    attempts: u8,
    due: u64,
}

pub(super) struct Session {
    conv: u32,
    next: u32,
    expected: u32,
    recv: BTreeMap<u32, (u16, Vec<u8>)>,
    partial: Vec<u8>,
    remaining: u16,
    wait: VecDeque<(u16, Vec<u8>)>,
    flight: BTreeMap<u32, Part>,
    remote: u16,
    probe: u64,
}
fn u32_at(s: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(s[at..at + 4].try_into().unwrap())
}

impl Session {
    pub fn new(conv: u32) -> Self {
        Self {
            conv,
            next: 0,
            expected: 0,
            recv: BTreeMap::new(),
            partial: Vec::new(),
            remaining: 0,
            wait: VecDeque::new(),
            flight: BTreeMap::new(),
            remote: 32,
            probe: 0,
        }
    }
    pub fn queue(&mut self, bytes: &[u8]) -> Result<()> {
        let n = bytes.len().div_ceil(MSS);
        if n == 0 || n > MAX_FRAG || self.wait.len() + self.flight.len() + n > QUEUE {
            return Err(Fault::Capacity);
        }
        for (i, s) in bytes.chunks(MSS).enumerate() {
            self.wait.push_back(((n - 1 - i) as u16, s.to_vec()));
        }
        Ok(())
    }
    fn build(&self, cmd: u8, sn: u32, frg: u16, ts: u32, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER + body.len());
        out.extend(self.conv.to_le_bytes());
        out.push(cmd);
        out.extend(frg.to_le_bytes());
        out.extend(((WINDOW as usize - self.recv.len()) as u16).to_le_bytes());
        out.extend(ts.to_le_bytes());
        out.extend(sn.to_le_bytes());
        out.extend(self.expected.to_le_bytes());
        out.extend((body.len() as u32).to_le_bytes());
        out.extend(body);
        out
    }
    pub fn poll(&mut self, now: u64) -> Result<Vec<Vec<u8>>> {
        let mut packets = Vec::new();
        if self.remote == 0 && now >= self.probe {
            packets.push(self.build(ASK, 0, 0, 0, &[]));
            self.probe = now + 1000;
        }
        let base = self.flight.keys().next().copied().unwrap_or(self.next);
        let window = u32::from(self.remote).min(40);
        while self.next - base < window {
            let Some((frg, body)) = self.wait.pop_front() else {
                break;
            };
            let sn = self.next;
            self.next = self.next.checked_add(1).ok_or(Fault::Capacity)?;
            self.flight.insert(
                sn,
                Part {
                    sn,
                    frg,
                    body,
                    attempts: 0,
                    due: 0,
                },
            );
        }
        // Limit bursts even when a delayed worker wakes with a full window.
        let mut due = Vec::new();
        for p in self.flight.values_mut().filter(|p| p.due <= now).take(16) {
            if p.attempts >= 8 {
                return Err(Fault::Timeout);
            }
            p.due = now + (220u64 << p.attempts.min(3));
            p.attempts += 1;
            due.push(p.sn);
        }
        for sn in due {
            let part = &self.flight[&sn];
            packets.push(self.build(PUSH, part.sn, part.frg, now as u32, &part.body));
        }
        Ok(packets)
    }
    /// One datagram may carry several ACKs and PUSH segments. Invalid datagrams
    /// terminate this worker generation; a damaged ordered stream is never reused.
    pub fn input(
        &mut self,
        mut data: &[u8],
        replies: &mut Vec<Vec<u8>>,
        messages: &mut Vec<Vec<u8>>,
    ) -> Result<()> {
        if !(HEADER..=MTU).contains(&data.len()) {
            return Err(Fault::KcpSegment);
        }
        let mut reply = Vec::with_capacity(MTU);
        while !data.is_empty() {
            if data.len() < HEADER || u32_at(data, 0) != self.conv {
                return Err(Fault::KcpSegment);
            }
            let cmd = data[4];
            let frg = u16::from_le_bytes([data[5], data[6]]);
            let window = u16::from_le_bytes([data[7], data[8]]);
            let ts = u32_at(data, 9);
            let sn = u32_at(data, 13);
            let una = u32_at(data, 17);
            let len = u32_at(data, 21) as usize;
            if len > data.len() - HEADER
                || una > self.next
                || !matches!(cmd, PUSH | ACK | ASK | TELL)
                || (cmd != PUSH && (len != 0 || frg != 0))
            {
                return Err(Fault::KcpSegment);
            }
            let body = &data[HEADER..HEADER + len];
            data = &data[HEADER + len..];
            self.remote = window;
            self.flight.retain(|&seq, _| seq >= una);
            match cmd {
                ACK => {
                    self.flight.remove(&sn);
                }
                ASK => reply.extend(self.build(TELL, 0, 0, 0, &[])),
                TELL => {}
                _ => {
                    if len == 0 || frg as usize >= MAX_FRAG {
                        return Err(Fault::Capacity);
                    }
                    if sn >= self.expected.saturating_add(WINDOW) {
                        continue;
                    }
                    if sn >= self.expected {
                        self.recv.entry(sn).or_insert_with(|| (frg, body.to_vec()));
                        while let Some((frag, part)) = self.recv.remove(&self.expected) {
                            if !self.partial.is_empty() && frag + 1 != self.remaining {
                                return Err(Fault::KcpSequence);
                            }
                            if self.partial.len() + part.len() > MAX_MESSAGE {
                                return Err(Fault::Capacity);
                            }
                            self.expected = self.expected.checked_add(1).ok_or(Fault::Capacity)?;
                            self.partial.extend(part);
                            self.remaining = frag;
                            if frag == 0 {
                                messages.push(std::mem::take(&mut self.partial));
                            }
                        }
                    }
                    reply.extend(self.build(ACK, sn, 0, ts, &[]));
                }
            }
        }
        if !reply.is_empty() {
            replies.push(reply)
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wire_header_and_reassembly() {
        let mut a = Session::new(0x05060708);
        let mut b = Session::new(0x05060708);
        let payload = vec![77u8; MSS * 3 + 89];
        a.queue(&payload).unwrap();
        let p = a.poll(1).unwrap();
        assert_eq!(&p[0][..9], &[8, 7, 6, 5, 81, 3, 0, 128, 0]);
        let mut ack = vec![];
        let mut msgs = vec![];
        for idx in [2, 1, 2, 3] {
            b.input(&p[idx], &mut ack, &mut msgs).unwrap();
        }
        assert!(msgs.is_empty());
        a.input(&ack.concat(), &mut vec![], &mut vec![]).unwrap();
        ack.clear();
        assert!(a.poll(10).unwrap().is_empty());
        let retry = a.poll(222).unwrap();
        assert_eq!(retry.len(), 1);
        for _ in 0..2 {
            b.input(&retry[0], &mut ack, &mut msgs).unwrap()
        }
        assert_eq!(msgs, [payload]);
        a.input(&ack.concat(), &mut vec![], &mut vec![]).unwrap();
        assert!(a.poll(3000).unwrap().is_empty());
    }
    #[test]
    fn reject_overflow_and_cross_session_segments() {
        let mut s = Session::new(9);
        let p = s.build(PUSH, 0, 0, 7, &[0]);
        for len in 0..p.len() {
            assert!(s.input(&p[..len], &mut vec![], &mut vec![]).is_err())
        }
        for q in [
            Session::new(10).build(PUSH, 0, 0, 0, &[1]),
            s.build(PUSH, 0, 64, 0, &[1]),
        ] {
            assert!(s
                .input(&[p.clone(), q].concat(), &mut vec![], &mut vec![])
                .is_err());
        }
        let mut seq = Session::new(9);
        let x = seq.build(PUSH, 0, 2, 0, &[1]);
        let y = seq.build(PUSH, 1, 0, 0, &[2]);
        assert!(seq
            .input(&[x, y].concat(), &mut vec![], &mut vec![])
            .is_err());
    }
}
