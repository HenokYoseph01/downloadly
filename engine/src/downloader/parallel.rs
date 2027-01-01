use super::*;
use crate::partial::{Segment, strong};
use futures_util::{StreamExt, stream};
use ring::digest::{Context, SHA256};
use std::cell::{Cell, RefCell};
use std::fs::File;
use std::ops::Range;
use std::os::unix::fs::FileExt;
use tokio::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};
use tokio::time::{Instant, sleep_until};

// Normal transfers hold shared permits. Once the host throttles us,
// let active responses drain and admit only one request at a time.
#[derive(Default)]
struct RequestGate {
    active: RwLock<()>,
    until: Cell<Option<Instant>>,
    consecutive: Cell<u32>,
}

impl RequestGate {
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
        let (error, delay) = match status_error(response) {
            Failure::Retry(error, seconds) => (error, seconds),
            Failure::Stop(error) => return Err(error),
        };
        let previous = self.until.get();
        let same_wave = previous.is_some_and(|deadline| deadline > now);
        let retries = self.consecutive.get();
        if !same_wave && retries >= 3 {
            return Err(error);
        }
        let seconds = delay.max(1 << retries);
        let deadline = now + Duration::from_secs(seconds);
        self.until
            .set(Some(previous.map_or(deadline, |old| old.max(deadline))));
        if !same_wave {
            self.consecutive.set(retries + 1);
            eprintln!(
                "\nHTTP 429. Waiting at least {seconds}s before continuing one range at a time."
            );
        }
        Ok(())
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

pub(super) fn spans(size: u64, count: usize) -> Vec<Range<u64>> {
    let boundary = |i: usize| ((size as u128 * i as u128) / count as u128) as u64;
    (0..count).map(|i| boundary(i)..boundary(i + 1)).collect()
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
}

impl Piece {
    fn checkpoint(&self) -> Segment {
        Segment {
            written: self.written,
            hash: self.hash.clone().finish().as_ref().to_vec(),
        }
    }

    fn restore(file: &File, span: Range<u64>, saved: &Segment) -> io::Result<Self> {
        if saved.written > span.end - span.start {
            return Err(io::Error::other("invalid saved segment length"));
        }
        let hash = hash_prefix(file, span.start, saved.written)?;
        if saved.written > 0 && hash.clone().finish().as_ref() != saved.hash {
            return Err(io::Error::other("saved segment checksum mismatch"));
        }
        Ok(Self {
            span,
            written: saved.written,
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
        if self.received - self.checkpoint_at >= 16 * 1024 * 1024 {
            self.save()?;
        }
        Ok(())
    }

    fn save(&mut self) -> io::Result<()> {
        self.part
            .checkpoint(self.pieces.iter().map(Piece::checkpoint).collect())?;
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
    connections: usize,
    progress: &mut Progress<'_>,
    send: &impl AsyncFn(RequestBuilder) -> reqwest::Result<Response>,
) -> io::Result<Option<(u64, Option<u64>, u64)>> {
    if let Some(saved) = &part.saved {
        let bytes: u64 = saved
            .segments
            .iter()
            .map(|s| s.written)
            .fold(0, u64::saturating_add);
        eprintln!("{bytes} bytes recorded. Checking server range support before resuming.");
    }
    let gate = RequestGate::default();
    let mut retries = 0;
    let version = loop {
        let _permit = gate.enter().await?;
        let get = request(client, url, None).header(RANGE, "bytes=0-0");
        let result = match interrupt::wait(send(get)).await? {
            Ok(response) if response.status() == StatusCode::OK => {
                // A server ignoring Range has already sent the full response.
                eprintln!("Server ignored the range probe. Using one connection.");
                match receive(response, part, false, progress).await {
                    Ok(done) => return Ok(Some(done)),
                    Err(failure) => {
                        backoff(failure, &mut retries).await?;
                        return Ok(None);
                    }
                }
            }
            Ok(response) if response.status() == StatusCode::TOO_MANY_REQUESTS => {
                gate.throttle(&response)?;
                continue;
            }
            Ok(response) => probe(response).await,
            Err(e) => Err(e.into()),
        };
        match result {
            Ok(Some(v)) => {
                gate.consecutive.set(0);
                break v;
            }
            Ok(None) => return Ok(None),
            Err(failure) => backoff(failure, &mut retries).await?,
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
        vec![Segment::default(); size.min(connections as u64) as usize]
    };
    if map.is_empty() || map.len() > crate::MAX_CONNECTIONS || map.len() as u64 > size {
        return Err(io::Error::other("invalid saved segment count"));
    }
    let pieces: Vec<_> = spans(size, map.len())
        .into_iter()
        .zip(&map)
        .map(|(span, saved)| Piece::restore(&part.file, span, saved))
        .collect::<io::Result<_>>()?;
    let offset = pieces.iter().map(|p| p.written).sum();
    let jobs: Vec<_> = pieces
        .iter()
        .enumerate()
        .filter_map(|(index, p)| {
            let start = p.span.start + p.written;
            (start < p.span.end).then_some((index, start..p.span.end))
        })
        .collect();
    eprintln!(
        "{} ranges remaining, up to {} concurrent. {offset}/{size} bytes saved.",
        jobs.len(),
        if gate.until.get().is_some() {
            1
        } else {
            connections
        }
        .min(jobs.len())
    );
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
    let result = {
        let shared = RefCell::new(&mut state);
        let workers = stream::iter(jobs)
            .map(|(index, span)| {
                let shared = &shared;
                worker(client, url, &version, &gate, span, send, move |chunk| {
                    shared.borrow_mut().write(index, chunk)
                })
            })
            .buffer_unordered(connections);
        tokio::pin!(workers);
        loop {
            match workers.next().await {
                None => break Ok(true),
                Some(Ok(true)) => continue,
                Some(other) => break other,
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

enum RangeOutcome {
    Complete,
    Throttled,
    FullDownload,
}

async fn worker(
    client: &Client,
    url: &Url,
    version: &Version,
    gate: &RequestGate,
    mut span: Range<u64>,
    send: &impl AsyncFn(RequestBuilder) -> reqwest::Result<Response>,
    mut write: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<bool> {
    let mut retries = 0;
    loop {
        let permit = gate.enter().await?;
        let serial = gate.until.get().is_some();
        let result: Result<RangeOutcome, Failure> = async {
            let bounds = format!("{}-{}", span.start, span.end - 1);
            let get = request(client, url, None)
                .header(RANGE, format!("bytes={bounds}"))
                .header(IF_RANGE, &version.tag);
            let mut response = interrupt::wait(send(get)).await??;
            match response.status() {
                StatusCode::TOO_MANY_REQUESTS => {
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
                    write(&remaining[..count])?;
                    remaining = &remaining[count..];
                    span.start += count as u64;
                }
                if span.start == span.end {
                    return Ok(RangeOutcome::Complete);
                }
            }
            Err(Failure::Retry(io::Error::other("truncated segment"), 0))
        }
        .await;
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
            Err(failure) => backoff(failure, &mut retries).await?,
        }
    }
}
