//! One task owns the socket sequence and releases charges after the write.
use super::*;

pub(super) fn next_sequence(msg_id: u32, seq: &mut u32) -> u32 {
    if matches!(msg_id, 1002 | 1004 | 1006 | 1008) {
        return 0;
    }
    let current = *seq;
    *seq = seq.wrapping_add(1).max(1);
    current
}

pub(super) async fn write_batch<W: AsyncWrite + Unpin>(
    writer: &mut W,
    frames: &[Outbound],
    seq: &mut u32,
    small: &mut Vec<u8>,
) -> io::Result<()> {
    // A game header contains four u32 varints. Coalesce short updates in a
    // reusable socket-local buffer; inventory snapshots keep their shared bodies.
    let footprint: usize = frames.iter().map(|f| 26 + f.packet.body.len()).sum();
    if footprint <= 2048 {
        small.clear();
        small.reserve(footprint);
        for out in frames {
            wire::append_header(small, &out.packet, next_sequence(out.packet.msg_id, seq));
            small.extend_from_slice(&out.packet.body);
        }
        return writer.write_all(small).await;
    }
    // Retain zero-copy bodies for larger batches. Reuse one header buffer
    // instead of allocating one Vec per frame on every busy socket.
    small.clear();
    small.reserve(frames.len() * 26);
    let mut ends = [0usize; WRITE_BATCH];
    for (i, out) in frames.iter().enumerate() {
        wire::append_header(small, &out.packet, next_sequence(out.packet.msg_id, seq));
        ends[i] = small.len();
    }
    let mut slices = Vec::with_capacity(frames.len() * 2);
    let mut start = 0;
    for (end, out) in ends.into_iter().zip(frames) {
        slices.push(IoSlice::new(&small[start..end]));
        start = end;
        if !out.packet.body.is_empty() {
            slices.push(IoSlice::new(&out.packet.body));
        }
    }
    let mut tail = slices.as_mut_slice();
    while !tail.is_empty() {
        let n = writer.write_vectored(tail).await?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        IoSlice::advance_slices(&mut tail, n);
    }
    Ok(())
}

// The same timeout covers flush and final shutdown. Preserve a completed
// flush even when shutdown fails or the timeout cancels the rest of the task.
pub(super) async fn flush_batch<W: AsyncWrite + Unpin>(
    socket: &mut W,
    logout: bool,
    flushed_at: &mut Option<Instant>,
) -> io::Result<()> {
    socket.flush().await?;
    *flushed_at = Some(Instant::now());
    if logout {
        socket.shutdown().await?;
    }
    Ok(())
}

pub(super) async fn writer<W: AsyncWrite + Unpin>(
    mut socket: W,
    mut outgoing: mpsc::Receiver<Outbound>,
    mut close: watch::Receiver<bool>,
    write_timeout: Duration,
) -> io::Result<()> {
    let mut sequence = 1;
    let mut batch = Vec::with_capacity(WRITE_BATCH);
    let mut small = Vec::new();
    loop {
        let received = tokio::select! {
            biased;
            _ = stopped(&mut close) => break,
            n = outgoing.recv_many(&mut batch, WRITE_BATCH) => n,
        };
        if received == 0 {
            break;
        }
        // Native logout is the final accepted frame. A concurrent broadcaster
        // may already have passed admission when it was enqueued.
        let final_frame = batch.iter().position(|frame| frame.packet.msg_id == 1010);
        if let Some(i) = final_frame {
            batch.truncate(i + 1);
            outgoing.close();
        }
        // Finish a batch already handed to the transport at a frame boundary.
        // A blocked writer still releases its permits within the write timeout.
        let started = Instant::now();
        let mut flushed_at = None;
        let result = timeout(write_timeout, async {
            write_batch(&mut socket, &batch, &mut sequence, &mut small).await?;
            flush_batch(&mut socket, final_frame.is_some(), &mut flushed_at).await
        })
        .await;
        // socket_write includes closing the transport. Queue-to-flush does not.
        let finished = match flushed_at {
            Some(at) if final_frame.is_none() => at,
            _ => Instant::now(),
        };
        delay::WRITE.record(batch[0].packet.msg_id, finished.duration_since(started));
        delivery::complete(
            &batch,
            started,
            flushed_at.unwrap_or(finished),
            flushed_at.is_some(),
        );
        result??;
        batch.clear();
        if final_frame.is_some() {
            break;
        }
    }
    Ok(())
}
