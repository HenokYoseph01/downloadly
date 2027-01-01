use super::{INCOMPLETE, segments::Plan};
use crate::{bandwidth, interrupt};
use ring::digest::{Context, SHA256};
use serde::{Deserialize, Serialize};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::time::Duration;
use tokio::fs::{self, File};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const CHANGED: &str = "Stream or saved segments changed. Restart this download from the beginning.";

#[derive(Default, Serialize, Deserialize)]
struct Checkpoint {
    count: usize,
    bytes: u64,
    hash: Vec<u8>,
}

async fn resume(path: &Path, info: &Checkpoint) -> io::Result<(File, Context)> {
    let changed = || io::Error::other(CHANGED);
    let mut file = File::options()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .await?;
    if !file.metadata().await?.is_file() || file.metadata().await?.len() < info.bytes {
        return Err(changed());
    }
    let mut hash = Context::new(&SHA256);
    let mut left = info.bytes;
    let mut buf = vec![0; 128 * 1024];
    while left > 0 {
        interrupt::check()?;
        let len = left.min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..len]).await?;
        hash.update(&buf[..len]);
        left -= len as u64;
    }
    if info.count > 0 && hash.clone().finish().as_ref() != info.hash {
        return Err(changed());
    }
    // Discard only the uncommitted tail of a segment interrupted mid-write.
    file.set_len(info.bytes).await?;
    Ok((file, hash))
}

async fn save(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let temp = dir.join("next");
    let mut file = File::options()
        .create(true)
        .write(true)
        .truncate(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temp)
        .await?;
    file.write_all(bytes).await?;
    file.sync_all().await?;
    fs::rename(temp, dir.join(name)).await
}

pub(super) async fn fetch(
    plan: &Plan,
    dir: &Path,
    progress: &mut impl FnMut(u64, Option<u64>, u64, bool),
) -> io::Result<()> {
    let mut identity = Context::new(&SHA256);
    identity.update(plan.manifest.as_bytes());
    for track in &plan.tracks {
        for url in &track.segments {
            identity.update(&[0]);
            identity.update(url.as_str().as_bytes());
        }
    }
    let identity = identity.finish();
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => save(dir, "identity", identity.as_ref()).await?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if !dir.symlink_metadata()?.is_dir()
                || fs::read(dir.join("identity")).await?.as_slice() != identity.as_ref()
            {
                return Err(io::Error::other(CHANGED));
            }
        }
        Err(e) => return Err(e),
    }
    let mut saved = Vec::new();
    for i in 0..plan.tracks.len() {
        let info: Checkpoint = match fs::read(dir.join(format!("{i}.json"))).await {
            Ok(data) => serde_json::from_slice(&data).map_err(|_| io::Error::other(CHANGED))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Checkpoint::default(),
            Err(e) => return Err(e),
        };
        saved.push(info);
    }
    let offset = saved.iter().map(|s| s.bytes).sum::<u64>();
    let mut total = offset;
    progress(total, None, offset, false);
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .build()
        .map_err(io::Error::other)?;
    for (i, (track, mut info)) in plan.tracks.iter().zip(saved).enumerate() {
        let (mut file, mut hash) = resume(&dir.join(i.to_string()), &info).await?;
        if info.count > track.segments.len() {
            return Err(io::Error::other(CHANGED));
        }
        for url in track.segments.iter().skip(info.count) {
            interrupt::check()?;
            let failed = |_: reqwest::Error| io::Error::other(INCOMPLETE);
            let mut response = interrupt::wait(client.get(url.clone()).send())
                .await?
                .map_err(failed)?;
            if response.status() != reqwest::StatusCode::OK {
                return Err(io::Error::other(INCOMPLETE));
            }
            let mut written = 0;
            while let Some(chunk) = interrupt::wait(response.chunk()).await?.map_err(failed)? {
                let mut left = chunk.len();
                while left > 0 {
                    left -= bandwidth::grant(left).await?;
                }
                file.write_all(&chunk).await?;
                hash.update(&chunk);
                written += chunk.len() as u64;
            }
            if written == 0 {
                return Err(io::Error::other(INCOMPLETE));
            }
            file.flush().await?;
            file.sync_data().await?;
            info.count += 1;
            info.bytes += written;
            info.hash = hash.clone().finish().as_ref().to_vec();
            save(dir, &format!("{i}.json"), &serde_json::to_vec(&info)?).await?;
            total += written;
            progress(total, None, offset, false);
        }
    }
    Ok(())
}

// Only remove files belonging to this job inside the private state directory.
pub(crate) fn clear(dir: &Path) {
    if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return;
    }
    for name in [
        "source",
        "source.part",
        "source.part.json",
        "0",
        "1",
        "0.json",
        "1.json",
        "next",
        "identity",
    ] {
        let _ = std::fs::remove_file(dir.join(name));
    }
    let _ = std::fs::remove_dir(dir);
}
