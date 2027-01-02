use super::*;
use crate::partial::{Segment, strong};
use ring::digest::{Context, SHA256};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fs::File;
use std::future::poll_fn;
use std::ops::Range;
use std::os::unix::fs::FileExt;
use std::pin::Pin;
use std::task::Poll;
use tokio::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};
use tokio::time::{Instant, sleep_until};

// Normal transfers hold shared permits. Once the host throttles us,
// let active responses drain and admit only one request at a time.
struct RequestGate<'a> {
    connections: &'a Connections,
    pressure: Cell<bool>,
    active: RwLock<()>,
    until: Cell<Option<Instant>>,
    consecutive: Cell<u32>,
}

impl RequestGate<'_> {
    async fn enter(&self) -> io::Result<RwLockReadGuard<'_, ()>> {
        if self.until.get().is_none() {
            return interrupt::wait(self.active.read()).await;
        }
        let permit = interrupt::wait(self.active.write()).await?;
        // Other in-flight responses may have extended the deadline.
        if let Some(deadline) = self.until.get() {
            interrupt::wait(sleep_until(deadline)).await?;
        }
        Ok(RwLockWriteGuard::downgrade(permit))
    }

    fn throttle(&self, response: &Response) -> io::Result<()> {
        let now = Instant::now();
        let (error, cause) = match status_error(response) {
            Failure::Retry(error, cause) => (error, cause),
            Failure::Stop(error) => return Err(error),
        };
        let previous = self.until.get();
        let same_wave = previous.is_some_and(|deadline| deadline > now);
        let attempt = self.consecutive.get() + u32::from(!same_wave);
        if attempt > cause.limit() {
            return Err(io::Error::other(format!(
                "{error}. Stopped after {} retries",
                cause.limit()
            )));
        }
        let seconds = cause.delay(attempt);
        let deadline = now + Duration::from_secs(seconds);
        if previous.is_none_or(|old| deadline > old) {
            self.until.set(Some(deadline));
            self.connections.record_wait(deadline, cause, attempt, true);
            self.consecutive.set(attempt);
            eprintln!(
                "\n{error}. Retry {attempt}/{} in {seconds}s, one range at a time.",
                cause.limit()
            );
        }
        Ok(())
    }
}

fn shared_cooldown(response: &Response) -> bool {
    match response.status().as_u16() {
        429 | 503 => true,
        408 | 500 | 502 | 504 => response.headers().contains_key(RETRY_AFTER),
        _ => false,
    }
}

pub(super) struct Version {
    pub size: u64,
    pub tag: String,
    pub target: Url,
}

// Probe actual range behavior. Accept-Ranges alone is neither necessary nor sufficient.
pub(super) async fn probe(response: Response) -> Result<Option<Version>, Failure> {
    if response.status() != StatusCode::PARTIAL_CONTENT {
        return match response.status().as_u16() {
            400 | 416 | 501 => Ok(None),
            _ => Err(status_error(&response)),
        };
    }
    let headers = response.headers();
    let size = headers
        .get(CONTENT_RANGE)
        .and_then(|s| s.to_str().ok())
        .and_then(|s| s.strip_prefix("bytes 0-0/"))
        .and_then(|n| n.parse::<u64>().ok())
        .filter(|&n| n > 1);
    let tag = headers
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .filter(|v| strong(v));
    let (Some(size), Some(tag)) = (size, tag) else {
        return Ok(None);
    };
    let version = Version {
        size,
        tag: tag.to_owned(),
        target: response.url().clone(),
    };
    let mut response = response;
    let mut bytes = 0;
    while let Some(chunk) = interrupt::wait(response.chunk()).await?? {
        bytes += chunk.len();
        if bytes > 1 {
            return Ok(None);
        }
    }
    Ok((bytes == 1).then_some(version))
}

// Bound request churn and keep even a two-identity refresh checkpoint
// within the sidecar size limit. Concurrency is independent of piece count.
const MAX_PIECES: usize = 96;
const MIN_SPLIT_HALF: u64 = 1024 * 1024;

pub(super) fn spans(size: u64, map: &[Segment]) -> io::Result<Vec<Range<u64>>> {
    let invalid = || io::Error::other("invalid saved segment layout");
    let count = map.len();
    if count == 0 || count > MAX_PIECES || count as u64 > size {
        return Err(invalid());
    }
    let legacy = map[0].end.is_none();
    if legacy && count > crate::MAX_CONNECTIONS {
        return Err(invalid());
    }
    let mut start = 0;
    let mut ranges = Vec::with_capacity(count);
    for (i, entry) in map.iter().enumerate() {
        let end = match (legacy, entry.end) {
            (true, None) => (size as u128 * (i + 1) as u128 / count as u128) as u64,
            (false, Some(end)) => end,
            _ => return Err(invalid()),
        };
        if end <= start || end > size || entry.written > end - start {
            return Err(invalid());
        }
        ranges.push(start..end);
        start = end;
    }
    if start != size {
        return Err(invalid());
    }
    Ok(ranges)
}

fn hash_prefix(file: &File, start: u64, len: u64) -> io::Result<Context> {
    let mut hash = Context::new(&SHA256);
    let mut buf = [0; 64 * 1024];
    let mut pos = 0;
    while pos < len {
        interrupt::check()?;
        let n = (len - pos).min(buf.len() as u64) as usize;
        file.read_exact_at(&mut buf[..n], start + pos)?;
        hash.update(&buf[..n]);
        pos += n as u64;
    }
    Ok(hash)
}

struct Piece {
    span: Range<u64>,
    written: u64,
    hash: Context,
    retrying: bool,
}

impl Piece {
    fn remaining(&self) -> Range<u64> {
        self.span.start + self.written..self.span.end
    }

    fn checkpoint(&self) -> Segment {
        Segment {
            end: Some(self.span.end),
            written: self.written,
            hash: self.hash.clone().finish().as_ref().to_vec(),
        }
    }

    fn restore(file: &File, span: Range<u64>, saved: &Segment) -> io::Result<Self> {
        let hash = hash_prefix(file, span.start, saved.written)?;
        if saved.written > 0 && hash.clone().finish().as_ref() != saved.hash {
            return Err(io::Error::other("saved segment checksum mismatch"));
        }
        Ok(Self {
            span,
            written: saved.written,
            retrying: false,
            hash,
        })
    }
}

// Poll the workers together on the CLI runtime. A write and the associated
// counters are one synchronous operation, so dropping pending requests on
// fallback cannot leave an outstanding write racing with the full download.
struct State<'a, 'p> {
    part: &'a mut Partial,
    pieces: Vec<Piece>,
    progress: &'a mut Progress<'p>,
    offset: u64,
    received: u64,
    checkpoint_at: u64,
    total: u64,
}

impl State<'_, '_> {
    fn write(&mut self, index: usize, chunk: &[u8]) -> io::Result<()> {
        let piece = &mut self.pieces[index];
        self.part
            .file
            .write_all_at(chunk, piece.span.start + piece.written)?;
        piece.hash.update(chunk);
        piece.written += chunk.len() as u64;
        self.received += chunk.len() as u64;
        (self.progress)(self.received, Some(self.total), self.offset, false);
        // The scheduler syncs the final map before verification. Avoid
        // syncing the same bytes twice when a file ends on a checkpoint.
        if self.received < self.total && self.received - self.checkpoint_at >= 16 * 1024 * 1024 {
            self.save()?;
        }
        Ok(())
    }

    // The scheduler is the only code allowed to change ownership. Keep
    // indices stable for other workers and leave the saved prefix untouched.
    fn split_largest(&mut self) -> Option<(usize, usize)> {
        if self.pieces.len() >= MAX_PIECES {
            return None;
        }
        let (index, piece) = self
            .pieces
            .iter_mut()
            .enumerate()
            .filter(|(_, p)| !p.retrying)
            .max_by_key(|(_, p)| p.span.end - p.span.start - p.written)?;
        let tail = piece.remaining();
        let half = (tail.end - tail.start) / 2;
        if half < MIN_SPLIT_HALF {
            return None;
        }
        let mid = tail.start + half;
        piece.span.end = mid;
        let new_index = self.pieces.len();
        self.pieces.push(Piece {
            span: mid..tail.end,
            written: 0,
            hash: Context::new(&SHA256),
            retrying: false,
        });
        Some((index, new_index))
    }

    fn save(&mut self) -> io::Result<()> {
        let mut segments: Vec<_> = self.pieces.iter().map(Piece::checkpoint).collect();
        segments.sort_unstable_by_key(|s| s.end);
        self.part.checkpoint(segments)?;
        self.checkpoint_at = self.received;
        Ok(())
    }

    fn verify(&self) -> io::Result<()> {
        if self.received != self.total || self.part.offset()? != self.total {
            return Err(io::Error::other("segmented file length mismatch"));
        }
        for p in &self.pieces {
            if p.span.start + p.written != p.span.end
                || hash_prefix(&self.part.file, p.span.start, p.written)?
                    .finish()
                    .as_ref()
                    != p.hash.clone().finish().as_ref()
            {
                return Err(io::Error::other("segment integrity check failed"));
            }
        }
        Ok(())
    }
}

pub(super) async fn run(
    client: &Client,
    url: &Url,
    part: &mut Partial,
    connections: &Connections,
    progress: &mut Progress<'_>,
    send: &impl AsyncFn(RequestBuilder) -> reqwest::Result<Response>,
    budget: &mut Budget,
) -> io::Result<Option<(u64, Option<u64>, u64)>> {
    if let Some(saved) = &part.saved {
        let bytes: u64 = saved
            .segments
            .iter()
            .map(|s| s.written)
            .fold(0, u64::saturating_add);
        eprintln!("{bytes} bytes recorded. Checking server range support before resuming.");
    }
    let gate = RequestGate {
        connections,
        pressure: Cell::new(false),
        active: RwLock::new(()),
        until: Cell::new(None),
        consecutive: Cell::new(0),
    };
    let version = loop {
        let _permit = gate.enter().await?;
        let request_slot = connections.enter();
        let get = request(client, url, None).header(RANGE, "bytes=0-0");
        let result = match interrupt::wait(send(get)).await? {
            Ok(response) if response.status() == StatusCode::OK => {
                // A server ignoring Range has already sent the full response.
                eprintln!("Server ignored the range probe. Using one connection.");
                match receive(response, part, false, progress).await {
                    Ok(done) => return Ok(Some(done)),
                    Err(failure) => {
                        drop(request_slot);
                        budget.backoff(failure, part.offset()?, connections).await?;
                        return Ok(None);
                    }
                }
            }
            Ok(response) if shared_cooldown(&response) => {
                gate.throttle(&response)?;
                continue;
            }
            Ok(response) => probe(response).await,
            Err(e) => Err(e.into()),
        };
        drop(request_slot);
        match result {
            Ok(Some(v)) => {
                gate.consecutive.set(0);
                break v;
            }
            Ok(None) => return Ok(None),
            Err(failure) => budget.backoff(failure, part.offset()?, connections).await?,
        }
    };
    let size = version.size;
    let same = part.saved.as_ref().filter(|s| {
        s.size == Some(size) && s.etag == version.tag && s.target == fingerprint(&version.target)
    });
    let map = if let Some(saved) = same {
        saved.segments.clone()
    } else {
        part.restart(&version.target, Some(&version.tag), Some(size))?;
        let maximum = adaptive::Controller::maximum(connections.limit, size, connections.adaptive);
        vec![Segment::default(); size.min(maximum as u64) as usize]
    };
    let pieces: Vec<_> = spans(size, &map)?
        .into_iter()
        .zip(&map)
        .map(|(span, saved)| Piece::restore(&part.file, span, saved))
        .collect::<io::Result<_>>()?;
    let offset = pieces.iter().map(|p| p.written).sum();
    let mut pending: VecDeque<_> = pieces
        .iter()
        .enumerate()
        .filter_map(|(i, p)| (!p.remaining().is_empty()).then_some(i))
        .collect();
    progress(offset, Some(size), offset, false);
    let mut state = State {
        part,
        pieces,
        progress,
        offset,
        received: offset,
        checkpoint_at: offset,
        total: size,
    };
    // Persist a segmented layout before any sparse writes can take place.
    state.save()?;
    // Start measuring only after verifying saved hashes and syncing the map.
    let mut controller = adaptive::Controller::new(connections.limit, size, connections.adaptive);
    eprintln!(
        "{} ranges remaining, starting with {} of {} connections. {offset}/{size} bytes saved.",
        pending.len(),
        if gate.until.get().is_some() {
            1
        } else {
            controller.target.min(pending.len())
        },
        connections.limit
    );
    let result = {
        let shared = RefCell::new(&mut state);
        let mut active = Vec::new();
        let mut announced = false;
        loop {
            let throttled = gate.until.get().is_some();
            let target = if throttled { 1 } else { controller.target };
            // Existing work has priority. Split only if another connection
            // would be idle, never after a host has asked us to slow down.
            while !throttled && active.len() + pending.len() < target {
                let Some((owner, extra)) = shared.borrow_mut().split_largest() else {
                    break;
                };
                if !announced {
                    eprintln!("\nRedistributing remaining bytes across idle connections.");
                    announced = true;
                }
                // Drop the original response before issuing either shorter
                // request. No worker can write during this synchronous step.
                if let Some(slot) = active.iter().position(|(index, _)| *index == owner) {
                    drop(active.swap_remove(slot));
                    pending.push_back(owner);
                }
                pending.push_back(extra);
            }
            while active.len() < target {
                let Some(index) = pending.pop_front() else {
                    break;
                };
                let task = worker(client, url, &version, &gate, index, send, &shared);
                active.push((index, Box::pin(task)));
            }
            if active.is_empty() {
                break Ok(true);
            }
            tokio::select! {
                biased;
                result = wait_for_slot(&mut active) => match result {
                    Ok(true) => continue,
                    other => break other,
                },
                _ = sleep_until(controller.deadline()), if connections.adaptive && controller.maximum > 1 && !throttled => {
                    if gate.until.get().is_some() {
                        continue;
                    }
                    let received = shared.borrow().received;
                    let pressure = gate.pressure.replace(false);
                    if let Some(reason) = controller.sample(
                        received - offset, size - received, connections.active(), pressure,
                        crate::bandwidth::bytes_per_second(),
                    ) {
                        eprintln!("\nAdaptive target {} of {} ({reason}).", controller.target, connections.limit);
                        // End unproductive trials without waiting for a very large range to
                        // finish. On errors let the healthy transfers drain instead, and
                        // never cancel backoff or discard a worker's retry budget.
                        while !pressure && active.len() > controller.target {
                            let Some(slot) = active.iter().rposition(|(index, _)| {
                                let state = shared.borrow();
                                let piece = &state.pieces[*index];
                                let tail = piece.remaining();
                                !piece.retrying && tail.end - tail.start >= MIN_SPLIT_HALF
                            }) else { break };
                            let (index, task) = active.swap_remove(slot);
                            drop(task);
                            pending.push_front(index);
                        }
                    }
                }
            }
        }
    };
    state.save()?;
    if !result? {
        // A fallback request must also respect a pending Retry-After.
        let _permit = gate.enter().await?;
        return Ok(None);
    }
    state.verify()?;
    Ok(Some((size, Some(size), offset)))
}

// Poll the bounded set together so multiple completions in one turn
// are handled before redistributing any work. Preserve each pending future.
async fn wait_for_slot<F: Future<Output = io::Result<bool>>>(
    active: &mut Vec<(usize, Pin<Box<F>>)>,
) -> io::Result<bool> {
    poll_fn(|cx| {
        let before = active.len();
        let mut slot = 0;
        while slot < active.len() {
            match active[slot].1.as_mut().poll(cx) {
                Poll::Pending => slot += 1,
                Poll::Ready(Ok(true)) => drop(active.swap_remove(slot)),
                Poll::Ready(other) => return Poll::Ready(other),
            }
        }
        if active.len() == before {
            Poll::Pending
        } else {
            Poll::Ready(Ok(true))
        }
    })
    .await
}

enum RangeOutcome {
    Complete,
    Throttled,
    FullDownload,
}

async fn worker(
    client: &Client,
    url: &Url,
    version: &Version,
    gate: &RequestGate<'_>,
    index: usize,
    send: &impl AsyncFn(RequestBuilder) -> reqwest::Result<Response>,
    shared: &RefCell<&mut State<'_, '_>>,
) -> io::Result<bool> {
    let mut span = shared.borrow().pieces[index].remaining();
    let mut budget = Budget::new(span.start);
    loop {
        let permit = gate.enter().await?;
        let serial = gate.until.get().is_some();
        let request_slot = gate.connections.enter();
        let result: Result<RangeOutcome, Failure> = async {
            let bounds = format!("{}-{}", span.start, span.end - 1);
            let get = request(client, url, None)
                .header(RANGE, format!("bytes={bounds}"))
                .header(IF_RANGE, &version.tag);
            let started = Instant::now();
            let mut response = interrupt::wait(send(get)).await??;
            if started.elapsed() >= Duration::from_secs(2) {
                gate.pressure.set(true);
            }
            match response.status() {
                _ if shared_cooldown(&response) => {
                    gate.throttle(&response)?;
                    return Ok(RangeOutcome::Throttled);
                }
                StatusCode::OK | StatusCode::RANGE_NOT_SATISFIABLE => {
                    return Ok(RangeOutcome::FullDownload);
                }
                StatusCode::PARTIAL_CONTENT => (),
                _ => return Err(status_error(&response)),
            }
            let expected = format!("bytes {bounds}/{}", version.size);
            if response.url() != &version.target
                || response
                    .headers()
                    .get(CONTENT_RANGE)
                    .is_none_or(|v| v != expected.as_str())
                || response
                    .headers()
                    .get(ETAG)
                    .is_some_and(|v| v != version.tag.as_str())
                || response
                    .content_length()
                    .is_some_and(|n| n != span.end - span.start)
            {
                return Err(io::Error::other("segment version or range mismatch").into());
            }
            while let Some(chunk) = interrupt::wait(response.chunk()).await?? {
                let n = chunk.len() as u64;
                if n > span.end - span.start {
                    return Err(io::Error::other("oversized range response").into());
                }
                // Don't checkpoint the last bytes until a clean end of body.
                if n == span.end - span.start && interrupt::wait(response.chunk()).await??.is_some()
                {
                    return Err(io::Error::other("extra bytes after segment").into());
                }
                let mut remaining = &chunk[..];
                while !remaining.is_empty() {
                    let count = crate::bandwidth::grant(remaining.len()).await?;
                    shared.borrow_mut().write(index, &remaining[..count])?;
                    remaining = &remaining[count..];
                    span.start += count as u64;
                }
                if span.start == span.end {
                    return Ok(RangeOutcome::Complete);
                }
            }
            Err(Failure::Retry(
                io::Error::other("truncated segment"),
                Cause::Network,
            ))
        }
        .await;
        drop(request_slot);
        drop(permit);
        match result {
            Ok(RangeOutcome::Throttled) => continue,
            Ok(RangeOutcome::FullDownload) => return Ok(false),
            Ok(RangeOutcome::Complete) => {
                if serial {
                    gate.consecutive.set(0);
                }
                return Ok(true);
            }
            Err(failure) => {
                // Replacing a retrying worker would reset its retry budget
                // and could bypass a server's Retry-After instruction.
                gate.pressure.set(true);
                shared.borrow_mut().pieces[index].retrying = true;
                budget
                    .backoff(failure, span.start, gate.connections)
                    .await?;
            }
        }
    }
}
