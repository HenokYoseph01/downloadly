use super::parallel::{probe, spans};
use super::*;
use reqwest::header::{CONTENT_ENCODING, IF_MATCH};
use ring::digest::{Context, SHA256};
use std::os::unix::fs::FileExt;

fn failure(error: impl Into<Failure>) -> io::Error {
    match error.into() {
        Failure::Stop(error) | Failure::Retry(error, _) => error,
    }
}

fn mismatch() -> io::Error {
    io::Error::other("replacement does not match the saved file. Original download kept")
}

pub(crate) struct Verified {
    pub target: Url,
    pub etag: String,
    pub size: u64,
}

// ETags are scoped to a resource. Never infer equivalence from a matching
// tag on another URL. Read and compare only the recorded prefixes, not holes.
pub(crate) async fn verify(
    part: &Partial,
    url: &Url,
    mut progress: impl FnMut(u64, u64),
) -> io::Result<Verified> {
    let saved = part
        .saved
        .as_ref()
        .ok_or_else(|| io::Error::other("no resumable data to verify"))?;
    let size = saved.size.ok_or_else(|| {
        io::Error::other("cannot verify a replacement without the original file size")
    })?;
    let mut ranges = Vec::new();
    if saved.segments.is_empty() {
        ranges.push((0, part.offset()?, None));
    } else {
        let count = saved.segments.len();
        if count > crate::MAX_CONNECTIONS || count as u64 > size {
            return Err(mismatch());
        }
        for (span, segment) in spans(size, count).into_iter().zip(&saved.segments) {
            if segment.written > span.end - span.start {
                return Err(mismatch());
            }
            if segment.written > 0 {
                ranges.push((span.start, segment.written, Some(&segment.hash)));
            }
        }
    }
    let total = ranges.iter().map(|(_, len, _)| len).sum::<u64>();
    if total == 0 || total >= size {
        return Err(io::Error::other(
            "refresh requires an incomplete download with saved bytes",
        ));
    }
    progress(0, total);
    let client = client()?;
    let first = request(&client, url, None).header(RANGE, "bytes=0-0");
    let response = interrupt::wait(first.send()).await?.map_err(failure)?;
    if response.status() == StatusCode::OK {
        return Err(io::Error::other("replacement does not support byte ranges"));
    }
    let version = probe(response)
        .await
        .map_err(failure)?
        .ok_or_else(|| io::Error::other("replacement needs byte ranges and a strong ETag"))?;
    if version.size != size {
        return Err(mismatch());
    }

    let mut checked = 0;
    let mut buffer = [0u8; 65536];
    for (start, length, hash) in ranges {
        let end = start + length;
        let bounds = format!("{start}-{}", end - 1);
        let get = request(&client, url, None)
            .header(RANGE, format!("bytes={bounds}"))
            .header(IF_MATCH, &version.tag);
        let mut response = interrupt::wait(get.send()).await?.map_err(failure)?;
        if response.status() == StatusCode::OK {
            return Err(io::Error::other(
                "replacement ignored the verification range",
            ));
        }
        if response.status() != StatusCode::PARTIAL_CONTENT {
            return Err(failure(status_error(&response)));
        }
        let expected = format!("bytes {bounds}/{size}");
        if response.url() != &version.target
            || response
                .headers()
                .get(CONTENT_RANGE)
                .is_none_or(|v| v != expected.as_str())
            || response
                .headers()
                .get(ETAG)
                .is_none_or(|v| v != version.tag.as_str())
            || response
                .headers()
                .get(CONTENT_ENCODING)
                .is_some_and(|v| v != "identity")
            || response.content_length().is_some_and(|n| n != length)
        {
            return Err(mismatch());
        }
        let mut pos = start;
        let mut digest = Context::new(&SHA256);
        while let Some(chunk) = interrupt::wait(response.chunk()).await?.map_err(failure)? {
            if chunk.len() as u64 > end - pos {
                return Err(mismatch());
            }
            let mut remaining = &chunk[..];
            while !remaining.is_empty() {
                let n = crate::bandwidth::grant(remaining.len().min(buffer.len())).await?;
                let (bytes, rest) = remaining.split_at(n);
                remaining = rest;
                let local = &mut buffer[..bytes.len()];
                part.file.read_exact_at(local, pos)?;
                if bytes != local {
                    return Err(mismatch());
                }
                digest.update(local);
                pos += bytes.len() as u64;
                checked += bytes.len() as u64;
            }
            progress(checked, total);
        }
        if pos != end || hash.is_some_and(|h| digest.finish().as_ref() != h.as_slice()) {
            return Err(mismatch());
        }
    }
    interrupt::check()?;
    Ok(Verified {
        target: version.target,
        etag: version.tag,
        size,
    })
}
