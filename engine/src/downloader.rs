mod adaptive;
mod parallel;
mod refresh;
mod retry;
use crate::interrupt;
use crate::partial::{Partial, Saved, fingerprint};
pub(crate) use refresh::verify;
use reqwest::header::{ACCEPT_ENCODING, CONTENT_RANGE, ETAG, IF_RANGE, RANGE, RETRY_AFTER};
use reqwest::{Client, RequestBuilder, Response, StatusCode, Url};
pub use retry::RetryInfo;
use retry::{Budget, Cause};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufWriter};

pub(crate) struct Connections {
    limit: usize,
    adaptive: bool,
    active: AtomicUsize,
    waits: std::sync::Mutex<Vec<retry::Wait>>,
}

impl Connections {
    pub fn new(limit: usize, adaptive: bool) -> Self {
        Self {
            limit,
            adaptive,
            active: AtomicUsize::new(0),
            waits: Default::default(),
        }
    }

    pub fn active(&self) -> usize {
        self.active.load(Ordering::Relaxed)
    }

    fn enter(&self) -> ActiveRequest<'_> {
        self.active.fetch_add(1, Ordering::Relaxed);
        ActiveRequest(self)
    }
}

// Dropping a response for redistribution or fallback also releases its count.
struct ActiveRequest<'a>(&'a Connections);
impl Drop for ActiveRequest<'_> {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::Relaxed);
    }
}

type Progress<'a> = dyn FnMut(u64, Option<u64>, u64, bool) + 'a;

pub async fn download(
    url: &str,
    output: &Path,
    connections: usize,
    progress: impl FnMut(u64, Option<u64>, u64, bool),
) -> io::Result<u64> {
    configured(url, output, &Connections::new(connections, true), progress).await
}

pub(crate) async fn configured(
    url: &str,
    output: &Path,
    connections: &Connections,
    progress: impl FnMut(u64, Option<u64>, u64, bool),
) -> io::Result<u64> {
    if !(1..=crate::MAX_CONNECTIONS).contains(&connections.limit) {
        return Err(io::Error::other("invalid connection limit"));
    }
    download_with_policy(url, output, connections, progress, RequestBuilder::send).await
}

fn client() -> io::Result<Client> {
    Client::builder()
        .user_agent(concat!("LinuxIDM/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(io::Error::other)
}

async fn download_with_policy(
    url: &str,
    output: &Path,
    connections: &Connections,
    mut progress: impl FnMut(u64, Option<u64>, u64, bool),
    send: impl AsyncFn(RequestBuilder) -> reqwest::Result<Response>,
) -> io::Result<u64> {
    let url = Url::parse(url)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .ok_or_else(|| io::Error::other("expected an HTTP or HTTPS URL"))?;
    let client = client()?;
    let mut part = Partial::open(&url, output)?;
    let result = async {
        let mut budget = Budget::new(part.offset()?);
        if part.segmented() || (connections.limit > 1 && part.saved.is_none()) {
            if let Some(done) = parallel::run(
                &client,
                &url,
                &mut part,
                connections,
                &mut progress,
                &send,
                &mut budget,
            )
            .await?
            {
                return Ok(done);
            }
            eprintln!("Using a single full download instead.");
        }
        transfer(
            &client,
            &url,
            &mut part,
            connections,
            &mut progress,
            send,
            &mut budget,
        )
        .await
    }
    .await
    .and_then(|(bytes, size, offset)| {
        part.publish(output)?;
        progress(bytes, size, offset, true);
        Ok(bytes)
    });
    if result.is_err() && part.saved.is_some() && part.offset()? > 0 {
        eprintln!("\nPartial file kept. Run the same command to resume.");
    } else {
        part.cleanup();
    }
    result
}

#[derive(Debug)]
enum Failure {
    Stop(io::Error),
    Retry(io::Error, Cause),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Stop(error)
    }
}

// HTTP, DNS and TLS libraries can wrap failures in types other than io::Error.
// Avoid printing nested URLs, which may include credentials or signed queries.
fn error_chain(error: &dyn std::error::Error) -> String {
    let mut messages = vec![error.to_string()];
    let mut cause = error.source();
    while let Some(source) = cause {
        let detail = source.to_string();
        if !detail.is_empty() && !detail.contains("://") && !messages.contains(&detail) {
            messages.push(detail);
        }
        cause = source.source();
    }
    messages.join(": ")
}

impl From<reqwest::Error> for Failure {
    fn from(error: reqwest::Error) -> Self {
        let transient = error.is_request()
            || error.is_connect()
            || error.is_timeout()
            || error.is_body()
            || error.is_decode();
        let phase = if error.is_timeout() {
            "network timeout"
        } else if error.is_connect() {
            "connection failed"
        } else if error.is_request() {
            "request failed before receiving an HTTP response"
        } else {
            "transfer failed"
        };
        let error = io::Error::other(format!("{phase}: {}", error_chain(&error.without_url())));
        if transient {
            Self::Retry(error, Cause::Network)
        } else {
            Self::Stop(error)
        }
    }
}

fn status_error(response: &Response) -> Failure {
    let status = response.status();
    let reason = match status {
        StatusCode::FORBIDDEN => "the server denied access",
        StatusCode::UNAUTHORIZED => "authentication required",
        StatusCode::NOT_FOUND => "file not found",
        StatusCode::TOO_MANY_REQUESTS => "rate limited",
        StatusCode::SERVICE_UNAVAILABLE => "service unavailable",
        StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => "request timed out",
        StatusCode::INTERNAL_SERVER_ERROR | StatusCode::BAD_GATEWAY => "temporary server error",
        StatusCode::PARTIAL_CONTENT => "unexpected partial response",
        _ => "expected a complete file response",
    };
    let error = io::Error::other(format!("HTTP {status}: {reason}"));
    if matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504) {
        return retry::http_failure(response, error);
    }
    Failure::Stop(error)
}

async fn transfer(
    client: &Client,
    url: &Url,
    part: &mut Partial,
    connections: &Connections,
    progress: &mut Progress<'_>,
    mut send: impl AsyncFnMut(RequestBuilder) -> reqwest::Result<Response>,
    budget: &mut Budget,
) -> io::Result<(u64, Option<u64>, u64)> {
    loop {
        let result = {
            let _request = connections.enter();
            attempt(client, url, part, progress, &mut send).await
        };
        match result {
            Ok(done) => return Ok(done),
            Err(failure) => budget.backoff(failure, part.offset()?, connections).await?,
        }
    }
}

fn request(client: &Client, url: &Url, resume: Option<(&Saved, u64)>) -> RequestBuilder {
    let get = client.get(url.clone()).header(ACCEPT_ENCODING, "identity");
    match resume {
        Some((saved, offset)) => get
            .header(RANGE, format!("bytes={offset}-"))
            .header(IF_RANGE, &saved.etag),
        None => get,
    }
}

async fn attempt(
    client: &Client,
    url: &Url,
    part: &mut Partial,
    progress: &mut Progress<'_>,
    send: &mut impl AsyncFnMut(RequestBuilder) -> reqwest::Result<Response>,
) -> Result<(u64, Option<u64>, u64), Failure> {
    let offset = part.offset()?;
    let resume = part
        .saved
        .as_ref()
        .filter(|s| s.segments.is_empty() && offset > 0 && s.size != Some(offset))
        .map(|s| (s, offset));
    let mut response = interrupt::wait(send(request(client, url, resume))).await??;
    if resume.is_some() && response.status() == StatusCode::RANGE_NOT_SATISFIABLE {
        // A 416 alone cannot prove the local file is complete.
        response = interrupt::wait(send(request(client, url, None))).await??;
        if response.status() != StatusCode::OK {
            return Err(status_error(&response));
        }
    }
    receive(response, part, resume.is_some(), progress).await
}

fn range_size(response: &Response, saved: &Saved, offset: u64) -> io::Result<u64> {
    let invalid =
        || io::Error::other("invalid resume response: file version or byte range changed");
    let range = response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("bytes "))
        .ok_or_else(invalid)?;
    let (span, total) = range.split_once('/').ok_or_else(invalid)?;
    let total: u64 = total.parse().map_err(|_| invalid())?;
    if total <= offset
        || span != format!("{offset}-{}", total - 1)
        || saved.size.is_some_and(|size| size != total)
        || response
            .content_length()
            .is_some_and(|n| n != total - offset)
        || response
            .headers()
            .get(ETAG)
            .is_some_and(|tag| tag != saved.etag.as_str())
        || saved.target != fingerprint(response.url())
    {
        return Err(invalid());
    }
    Ok(total)
}

async fn receive(
    mut response: Response,
    part: &mut Partial,
    requested_range: bool,
    progress: &mut Progress<'_>,
) -> Result<(u64, Option<u64>, u64), Failure> {
    let (offset, size) = match response.status() {
        StatusCode::OK => {
            if response.headers().contains_key(CONTENT_RANGE) {
                return Err(io::Error::other("unexpected range in full response").into());
            }
            let tag = response.headers().get(ETAG).and_then(|h| h.to_str().ok());
            let size = response.content_length();
            part.restart(response.url(), tag, size)?;
            if requested_range {
                eprintln!("Server returned the full file. Restarting from zero.");
            }
            if part.saved.is_none() {
                eprintln!("No strong ETag. Interrupted downloads will restart from zero.");
            }
            (0, size)
        }
        StatusCode::PARTIAL_CONTENT if requested_range => {
            let offset = part.offset()?;
            let saved = part
                .saved
                .as_ref()
                .ok_or_else(|| io::Error::other("missing resume metadata"))?;
            let total = range_size(&response, saved, offset)?;
            eprintln!("Resuming at byte {offset} of {total}.");
            (offset, Some(total))
        }
        _ => return Err(status_error(&response)),
    };
    progress(offset, size, offset, false);
    let mut writer = BufWriter::with_capacity(64 * 1024, part.writer()?);
    let mut bytes = offset;
    let result: Result<(), Failure> = async {
        while let Some(chunk) = interrupt::wait(response.chunk()).await?? {
            if size.is_some_and(|n| chunk.len() as u64 > n - bytes) {
                return Err(io::Error::other("response exceeded the expected size").into());
            }
            let mut remaining = &chunk[..];
            while !remaining.is_empty() {
                let n = crate::bandwidth::grant(remaining.len()).await?;
                writer.write_all(&remaining[..n]).await?;
                remaining = &remaining[n..];
                bytes += n as u64;
                progress(bytes, size, offset, false);
            }
        }
        Ok(())
    }
    .await;
    // Flush the last short chunk even after Ctrl+C or a dropped connection.
    writer.flush().await?;
    writer.get_ref().sync_data().await?;
    result?;
    if let Some(expected) = size {
        if expected != bytes {
            return Err(Failure::Retry(
                io::Error::other(format!("received {bytes} of {expected} bytes")),
                Cause::Network,
            ));
        }
    }
    Ok((bytes, size, offset))
}

#[cfg(test)]
mod tests;
