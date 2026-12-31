//! One connected UDP socket, one fixed partner. Treat a very small number of
//! transient I/O failures as lost datagrams only after the first valid heartbeat.
//! KCP remains the only retransmitter. No extra sends, no extension of leases.
use super::{Fault, Result, Up, LINK_TIMEOUT};
use crate::ipc::{DatagramIssue, UdpCause, UdpOp};
use std::{
    io::{self, ErrorKind},
    net::{SocketAddrV4, UdpSocket},
    time::{Duration, Instant},
};

fn cause(error: &io::Error) -> UdpCause {
    // Winsock may report a truncated datagram as an error before recv returns
    // a size. Never send partially received data to the decoder.
    #[cfg(windows)]
    if error.raw_os_error() == Some(10040) {
        return UdpCause::Oversize;
    }
    match error.kind() {
        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted => UdpCause::Busy,
        ErrorKind::ConnectionReset | ErrorKind::ConnectionRefused => UdpCause::Reset,
        ErrorKind::NetworkUnreachable | ErrorKind::HostUnreachable => UdpCause::Unreachable,
        _ => UdpCause::Other,
    }
}

#[derive(Default)]
struct Recovery {
    ready: bool,
    // Oldest first. The same rolling budget covers both directions, even
    // across successful reads and heartbeats. No allocation or periodic timer.
    losses: [Option<Instant>; 2],
}

impl Recovery {
    fn report(
        &mut self,
        op: UdpOp,
        err: io::Error,
        now: Instant,
        up: &mut impl FnMut(&Up) -> io::Result<()>,
    ) -> Result<()> {
        let cause = cause(&err);
        // On deployed Windows hosts, recv can report WSA_IO_PENDING (997)
        // on an established UDP link. No bytes were returned. Give this one
        // receive error the same rolling loss budget as a missed datagram.
        // It never counts as activity and cannot extend the heartbeat lease.
        #[cfg(windows)]
        let cause = if op == UdpOp::Receive && err.raw_os_error() == Some(997) {
            UdpCause::Busy
        } else {
            cause
        };
        let kept = self.ready
            && op != UdpOp::Open
            && matches!(
                cause,
                UdpCause::Busy | UdpCause::Reset | UdpCause::Unreachable
            )
            && self.losses[0].is_none_or(|first| {
                now.saturating_duration_since(first) >= Duration::from_millis(LINK_TIMEOUT)
            });
        up(&Up::DatagramIssue(DatagramIssue {
            op,
            cause,
            os_code: err.raw_os_error(),
            kept,
        }))
        .map_err(|_| Fault::Worker)?;
        if !kept {
            return Err(Fault::Transport);
        }
        self.losses = [self.losses[1], Some(now)];
        Ok(())
    }
}

pub(super) struct LinkSocket {
    raw: UdpSocket,
    recovery: Recovery,
}

impl LinkSocket {
    pub(super) fn open(
        address: SocketAddrV4,
        up: &mut impl FnMut(&Up) -> io::Result<()>,
    ) -> Result<Self> {
        let bind = || -> io::Result<UdpSocket> {
            let socket = UdpSocket::bind("0.0.0.0:0")?;
            socket.connect(address)?;
            let timeout = Some(Duration::from_millis(10));
            socket.set_read_timeout(timeout)?;
            socket.set_write_timeout(timeout)?;
            Ok(socket)
        };
        let mut recovery = Recovery::default();
        match bind() {
            Ok(raw) => Ok(Self { raw, recovery }),
            Err(e) => {
                recovery.report(UdpOp::Open, e, Instant::now(), up)?;
                Err(Fault::Transport)
            }
        }
    }

    pub(super) fn ready(&mut self) {
        self.recovery.ready = true;
    }

    pub(super) fn send(
        &mut self,
        data: &[u8],
        up: &mut impl FnMut(&Up) -> io::Result<()>,
    ) -> Result<()> {
        let err = match self.raw.send(data) {
            Ok(n) if n == data.len() => return Ok(()),
            Ok(_) => io::Error::from(ErrorKind::WriteZero),
            Err(err) => err,
        };
        self.recovery.report(UdpOp::Send, err, Instant::now(), up)
    }

    pub(super) fn receive(
        &mut self,
        buf: &mut [u8],
        up: &mut impl FnMut(&Up) -> io::Result<()>,
    ) -> Result<Option<usize>> {
        match self.raw.recv(buf) {
            Ok(n) => Ok(Some(n)),
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                Ok(None)
            }
            Err(e) => {
                self.recovery
                    .report(UdpOp::Receive, e, Instant::now(), up)?;
                Ok(None)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ipc, kcp::Session};

    #[test]
    fn heartbeat_required_and_no_raw_error_text_in_ipc() {
        let mut recovery = Recovery::default();
        let mut reports = vec![];
        let mut up = |v: &Up| {
            let bytes = ipc::encode(v).unwrap();
            let Up::DatagramIssue(info) = ipc::read(&mut bytes.as_slice()).unwrap() else {
                panic!()
            };
            reports.push(info);
            assert!(!String::from_utf8_lossy(&bytes).contains("private-message"));
            Ok(())
        };
        for op in [UdpOp::Open, UdpOp::Send, UdpOp::Receive] {
            assert_eq!(
                recovery.report(
                    op,
                    io::Error::new(ErrorKind::ConnectionReset, "private-message"),
                    Instant::now(),
                    &mut up
                ),
                Err(Fault::Transport)
            );
        }
        assert!(reports
            .iter()
            .all(|p| !p.kept && p.cause == UdpCause::Reset && p.os_code.is_none()));
    }

    #[test]
    #[cfg(windows)]
    fn pending_receive_requires_heartbeat_and_has_a_budget() {
        let mut recovery = Recovery::default();
        let now = Instant::now();
        let pending = || io::Error::from_raw_os_error(997);
        let mut up = |_: &Up| Ok(());
        let fail = Err(Fault::Transport);
        assert_eq!(recovery.report(UdpOp::Receive, pending(), now, &mut up), fail);
        recovery.ready = true;
        assert_eq!(recovery.report(UdpOp::Send, pending(), now, &mut up), fail);
        for _ in 0..2 {
            assert_eq!(recovery.report(UdpOp::Receive, pending(), now, &mut up), Ok(()));
        }
        assert_eq!(recovery.report(UdpOp::Receive, pending(), now, &mut up), fail);
    }

    #[test]
    fn rolling_budget_is_shared_and_does_not_refresh_on_success() {
        let t = Instant::now();
        let mut recovery = Recovery {
            ready: true,
            ..Default::default()
        };
        let mut kept = vec![];
        let mut up = |event: &Up| {
            let Up::DatagramIssue(note) = event else {
                panic!()
            };
            kept.push(note.kept);
            Ok(())
        };
        for (ms, op, kind, ok) in [
            (0, UdpOp::Receive, ErrorKind::ConnectionRefused, true),
            (7000, UdpOp::Send, ErrorKind::WouldBlock, true),
            (
                LINK_TIMEOUT - 1,
                UdpOp::Receive,
                ErrorKind::ConnectionReset,
                false,
            ),
            (LINK_TIMEOUT, UdpOp::Send, ErrorKind::TimedOut, true),
            (
                LINK_TIMEOUT + 1,
                UdpOp::Send,
                ErrorKind::NetworkUnreachable,
                false,
            ),
            (
                7000 + LINK_TIMEOUT,
                UdpOp::Receive,
                ErrorKind::HostUnreachable,
                true,
            ),
        ] {
            let answer = recovery.report(
                op,
                io::Error::from(kind),
                t + Duration::from_millis(ms),
                &mut up,
            );
            assert_eq!(answer, if ok { Ok(()) } else { Err(Fault::Transport) });
        }
        assert_eq!(kept, [true, true, false, true, false, true]);
    }

    #[test]
    fn dropped_send_is_retried_by_kcp_once_without_redelivery() {
        let mut a = Session::new(1234);
        let mut b = Session::new(1234);
        a.queue(b"test-message").unwrap();
        let first = a.poll(0).unwrap().pop().unwrap();
        let mut recovery = Recovery {
            ready: true,
            ..Default::default()
        };
        recovery
            .report(
                UdpOp::Send,
                ErrorKind::TimedOut.into(),
                Instant::now(),
                &mut |_| Ok(()),
            )
            .unwrap();
        assert!(a.poll(219).unwrap().is_empty());
        let retried = a.poll(220).unwrap().pop().unwrap();
        let (mut acks, mut messages) = (vec![], vec![]);
        b.input(&retried, &mut acks, &mut messages).unwrap();
        b.input(&first, &mut acks, &mut messages).unwrap();
        assert_eq!(messages, vec![b"test-message".to_vec()]);
        for ack in acks {
            a.input(&ack, &mut vec![], &mut messages).unwrap();
        }
        assert!(a.poll(2000).unwrap().is_empty());
        assert_eq!(messages.len(), 1);
    }

    #[test]
    fn nonrecoverable_errors_and_broken_parent_still_stop() {
        let mut r = Recovery {
            ready: true,
            ..Default::default()
        };
        let mut done = |_: &Up| -> io::Result<()> { Ok(()) };
        for kind in [
            ErrorKind::PermissionDenied,
            ErrorKind::InvalidData,
            ErrorKind::WriteZero,
            ErrorKind::Other,
        ] {
            assert_eq!(
                r.report(UdpOp::Receive, kind.into(), Instant::now(), &mut done),
                Err(Fault::Transport)
            );
        }
        assert_eq!(
            r.report(
                UdpOp::Open,
                ErrorKind::TimedOut.into(),
                Instant::now(),
                &mut done
            ),
            Err(Fault::Transport)
        );
        assert_eq!(
            r.report(
                UdpOp::Send,
                ErrorKind::TimedOut.into(),
                Instant::now(),
                &mut |_| Err(io::ErrorKind::BrokenPipe.into())
            ),
            Err(Fault::Worker)
        );
        assert_eq!(r.losses, [None, None]);
    }

    #[cfg(windows)]
    #[test]
    fn truncated_windows_datagram_is_never_decoded_or_retried_in_place() {
        let mut r = Recovery {
            ready: true,
            ..Default::default()
        };
        let mut seen = None;
        let answer = r.report(
            UdpOp::Receive,
            io::Error::from_raw_os_error(10040),
            Instant::now(),
            &mut |msg| {
                let Up::DatagramIssue(note) = msg else {
                    panic!()
                };
                seen = Some(*note);
                Ok(())
            },
        );
        assert_eq!(answer, Err(Fault::Transport));
        assert_eq!(
            seen,
            Some(DatagramIssue {
                op: UdpOp::Receive,
                cause: UdpCause::Oversize,
                os_code: Some(10040),
                kept: false
            })
        );
    }
}
