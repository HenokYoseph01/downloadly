use reqwest::{Client, StatusCode, Url};
use std::io;
use std::path::Path;
use std::time::Duration;
use tokio::fs::{self, File};
use tokio::io::{AsyncWriteExt, BufWriter};

pub async fn download(
    url: &str,
    output: &Path,
    mut progress: impl FnMut(u64, Option<u64>, bool),
) -> io::Result<u64> {
    let url = Url::parse(url)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .ok_or_else(|| io::Error::other("expected an HTTP or HTTPS URL"))?;
    if output.try_exists()? {
        return Err(io::Error::other("destination already exists"));
    }

    let mut partial = output.as_os_str().to_owned();
    partial.push(".part");
    let file = File::options()
        .write(true)
        .create_new(true)
        .open(&partial)
        .await?;

    let result = async {
        let (bytes, size) = fetch(url, file, &mut progress).await?;
        // Publish atomically even if another writer created the destination meanwhile.
        fs::hard_link(&partial, output).await?;
        progress(bytes, size, true);
        Ok(bytes)
    }
    .await;
    if let Err(error) = fs::remove_file(&partial).await {
        eprintln!("Could not remove {partial:?}: {error}");
    }
    result
}

fn http_error(error: reqwest::Error) -> io::Error {
    io::Error::other(error.without_url())
}

async fn fetch(
    url: Url,
    file: File,
    progress: &mut impl FnMut(u64, Option<u64>, bool),
) -> io::Result<(u64, Option<u64>)> {
    let client = Client::builder()
        .user_agent(concat!("LinuxIDM/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(http_error)?;
    let mut response = client.get(url).send().await.map_err(http_error)?;
    // A partial response cannot represent a successful full-file request.
    let status = response.status();
    if status != StatusCode::OK {
        let reason = match status {
            StatusCode::FORBIDDEN => "the server denied access",
            StatusCode::UNAUTHORIZED => "authentication required",
            StatusCode::NOT_FOUND => "file not found",
            StatusCode::TOO_MANY_REQUESTS => "rate limited, try again later",
            StatusCode::PARTIAL_CONTENT => "unexpected partial response",
            _ => "expected a complete file response",
        };
        return Err(io::Error::other(format!("HTTP {status}: {reason}")));
    }

    let size = response.content_length();
    let mut writer = BufWriter::with_capacity(64 * 1024, file);
    let mut bytes = 0_u64;
    while let Some(chunk) = response.chunk().await.map_err(http_error)? {
        writer.write_all(&chunk).await?;
        bytes += chunk.len() as u64;
        progress(bytes, size, false);
    }
    if let Some(expected) = size {
        if expected != bytes {
            return Err(io::Error::other(format!(
                "received {bytes} of {expected} bytes"
            )));
        }
    }
    writer.flush().await?;
    writer.get_ref().sync_all().await?;
    Ok((bytes, size))
}
