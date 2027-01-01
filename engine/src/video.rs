//! User-selected, on-demand HLS and DASH. Ordinary files use the HTTP engine.
use crate::interrupt;
use reqwest::Url;
use serde::Deserialize;
use std::fs;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::time::{sleep, timeout};

const INSTALL: &str = "Install FFmpeg (including ffprobe) to download streams.";
const UNAVAILABLE: &str = "Cannot read this stream. Check the link and access permissions.";
const UNSUPPORTED: &str = "Choose an unprotected, on-demand HLS or DASH stream.";
const INCOMPLETE: &str = "Video incomplete. Check the stream link and retry.";
const MAX_METADATA: usize = 2 * 1024 * 1024;

pub(crate) fn manifest_url(raw: &str) -> io::Result<Url> {
    let invalid =
        || io::Error::other("Enter an HTTP or HTTPS .m3u8 or .mpd link without credentials.");
    let mut url = Url::parse(raw).map_err(|_| invalid())?;
    let path = url.path().to_ascii_lowercase();
    if raw.len() > 16384
        || raw.chars().any(char::is_control)
        || !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || !(path.ends_with(".m3u8") || path.ends_with(".mpd"))
    {
        return Err(invalid());
    }
    url.set_fragment(None);
    Ok(url)
}

fn check_manifest(text: &str, dash: bool) -> io::Result<()> {
    let text = text.to_ascii_lowercase();
    let ok = if dash {
        let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        compact.contains("<mpd")
            && !compact.contains("contentprotection")
            && !compact.contains("type=\"dynamic\"")
            && !compact.contains("type='dynamic'")
    } else {
        text.trim_start_matches('\u{feff}')
            .trim_start()
            .starts_with("#extm3u")
            && !text.contains("#ext-x-key:")
            && !text.contains("#ext-x-session-key:")
            && (text.contains("#ext-x-stream-inf:") || text.contains("#ext-x-endlist"))
    };
    if !ok {
        return Err(io::Error::other(UNSUPPORTED));
    }
    Ok(())
}

async fn preflight(url: &Url) -> io::Result<()> {
    let failed = |_: reqwest::Error| io::Error::other(UNAVAILABLE);
    let mut response = reqwest::get(url.clone())
        .await
        .map_err(failed)?
        .error_for_status()
        .map_err(failed)?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(failed)? {
        if bytes.len() + chunk.len() > MAX_METADATA {
            return Err(io::Error::other(UNSUPPORTED));
        }
        bytes.extend_from_slice(&chunk);
    }
    check_manifest(
        std::str::from_utf8(&bytes).map_err(|_| io::Error::other(UNSUPPORTED))?,
        url.path().to_ascii_lowercase().ends_with(".mpd"),
    )
}

fn tool(name: &str) -> Command {
    let mut cmd = Command::new(name);
    // Tool diagnostics can include signed links. Keep them out of the queue and logs.
    cmd.kill_on_drop(true)
        .env_remove("FFREPORT")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .args(["-v", "error"]);
    cmd
}

fn remote(cmd: &mut Command, url: &Url) {
    // In particular, nested playlists cannot open file:, pipe: or crypto: resources.
    cmd.args([
        "-protocol_whitelist",
        "http,https,tcp,tls",
        "-rw_timeout",
        "20000000",
    ]);
    if url.scheme() == "https" {
        cmd.args(["-tls_verify", "1"]);
    }
    let format = if url.path().to_ascii_lowercase().ends_with(".mpd") {
        "dash"
    } else {
        "hls"
    };
    cmd.args(["-f", format, "-i", url.as_str()]);
}

#[derive(Deserialize)]
struct Stream {
    index: u32,
    codec_type: String,
    height: Option<u32>,
}
#[derive(Deserialize)]
struct Program {
    streams: Vec<Stream>,
}
#[derive(Deserialize)]
struct Format {
    duration: Option<String>,
}
#[derive(Deserialize)]
struct Media {
    streams: Vec<Stream>,
    #[serde(default)]
    programs: Vec<Program>,
    format: Format,
}
impl Media {
    fn duration(&self) -> io::Result<f64> {
        self.format
            .duration
            .as_ref()
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|n| n.is_finite() && *n > 0.0)
            .ok_or_else(|| io::Error::other(UNSUPPORTED))
    }
    fn heights(&self) -> io::Result<Vec<u32>> {
        let mut values: Vec<_> = self
            .streams
            .iter()
            .filter(|s| s.codec_type == "video")
            .filter_map(|s| s.height)
            .filter(|h| *h > 0)
            .collect();
        values.sort_unstable_by(|a, b| b.cmp(a));
        values.dedup();
        if values.is_empty() {
            return Err(io::Error::other(UNSUPPORTED));
        }
        Ok(values)
    }
    fn tracks(&self, height: u32) -> io::Result<(u32, Option<u32>)> {
        let video = self
            .streams
            .iter()
            .find(|s| s.codec_type == "video" && s.height == Some(height))
            .ok_or_else(|| {
                io::Error::other("Resolution unavailable. Check video quality again.")
            })?;
        // HLS variants can have different audio tracks. DASH often lists audio separately.
        let audio = |streams: &[Stream]| {
            streams
                .iter()
                .find(|s| s.codec_type == "audio")
                .map(|s| s.index)
        };
        let paired = self
            .programs
            .iter()
            .find(|p| p.streams.iter().any(|s| s.index == video.index))
            .and_then(|p| audio(&p.streams));
        Ok((video.index, paired.or_else(|| audio(&self.streams))))
    }
}

async fn probe(mut command: Command) -> io::Result<Media> {
    command.args([
        "-show_entries",
        "format=duration:stream=index,height,codec_type:program=program_id",
        "-of",
        "json",
    ]);
    let mut child = command
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| io::Error::other(INSTALL))?;
    let mut json = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .take(MAX_METADATA as u64 + 1)
        .read_to_end(&mut json)
        .await?;
    if json.len() > MAX_METADATA || !child.wait().await?.success() {
        return Err(io::Error::other(UNAVAILABLE));
    }
    serde_json::from_slice(&json).map_err(|_| io::Error::other(UNSUPPORTED))
}

async fn inspect(url: &Url) -> io::Result<Media> {
    timeout(Duration::from_secs(30), async {
        preflight(url).await?;
        let mut cmd = tool("ffprobe");
        remote(&mut cmd, url);
        let media = probe(cmd).await?;
        media.duration()?;
        Ok(media)
    })
    .await
    .map_err(|_| io::Error::other("Stream check timed out."))?
}

/// The UI stores only a resolution. Re-resolve track indices when the job starts.
pub async fn qualities(raw: &str) -> io::Result<Vec<u32>> {
    inspect(&manifest_url(raw)?).await?.heights()
}

// A private sibling keeps FFmpeg from overwriting a user's file and lets
// publication use the same no-clobber hard link as an ordinary download.
struct Scratch(PathBuf);
impl Scratch {
    fn new(output: &Path) -> io::Result<Self> {
        let mut id = [0u8; 16];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut id)
            .map_err(|_| io::Error::other("Cannot create video workspace"))?;
        let path = output.with_file_name(format!(".linuxidm-{:032x}", u128::from_ne_bytes(id)));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("video.mkv"));
        let _ = fs::remove_dir(&self.0);
    }
}

pub(crate) async fn download(
    raw: &str,
    output: &Path,
    height: u32,
    mut progress: impl FnMut(u64, Option<u64>, u64, bool),
) -> io::Result<u64> {
    let url = manifest_url(raw)?;
    progress(0, None, 0, false);
    let media = interrupt::wait(inspect(&url)).await??;
    let (video, audio) = media.tracks(height)?;
    let scratch = Scratch::new(output)?;
    let path = scratch.0.join("video.mkv");
    let mut cmd = tool("ffmpeg");
    cmd.args(["-nostdin", "-n", "-xerror"]);
    remote(&mut cmd, &url);
    cmd.arg("-map").arg(format!("0:{video}"));
    if let Some(index) = audio {
        cmd.arg("-map").arg(format!("0:{index}"));
    }
    cmd.args(["-map_metadata", "-1", "-c", "copy", "-f", "matroska"])
        .arg(&path);
    let mut child = cmd
        .stdout(Stdio::null())
        .spawn()
        .map_err(|_| io::Error::other(INSTALL))?;
    loop {
        interrupt::check()?;
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                return Err(io::Error::other(INCOMPLETE));
            }
            break;
        }
        if let Ok(meta) = path.metadata() {
            progress(meta.len(), None, 0, false);
        }
        sleep(Duration::from_millis(150)).await;
    }
    // A demuxer can skip a missing segment and still return success.
    let mut verify = tool("ffprobe");
    verify
        .args(["-protocol_whitelist", "file", "-f", "matroska", "-i"])
        .arg(&path);
    let saved = interrupt::wait(timeout(Duration::from_secs(15), probe(verify)))
        .await?
        .map_err(|_| io::Error::other(INCOMPLETE))??;
    let expected = media.duration()?;
    if saved.tracks(height)?.1.is_some() != audio.is_some()
        || saved.duration()? + (expected * 0.05).min(1.0) < expected
    {
        return Err(io::Error::other(INCOMPLETE));
    }
    let file = fs::File::open(&path)?;
    file.sync_all()?;
    let bytes = file.metadata()?.len();
    interrupt::check()?;
    fs::hard_link(&path, output)?;
    progress(bytes, Some(bytes), 0, true);
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_http_manifests_are_accepted() {
        for raw in [
            "file:///tmp/master.m3u8",
            "https://user:pass@example.org/list.mpd",
            "https://example.org/watch?media=a.m3u8",
            "https://example.org/a\n.mpd",
        ] {
            assert!(manifest_url(raw).is_err());
        }
        assert_eq!(
            manifest_url("https://example.org/clip.MPD?key=one#t=5")
                .unwrap()
                .as_str(),
            "https://example.org/clip.MPD?key=one"
        );
    }

    #[test]
    fn rejects_live_and_protected_manifests() {
        for text in [
            "#EXTM3U\n#EXTINF:5,\nfoo.ts",
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128\n#EXT-X-ENDLIST",
            "#EXTM3U\n#EXT-X-SESSION-KEY:METHOD=SAMPLE-AES\n#EXT-X-STREAM-INF:",
        ] {
            assert!(check_manifest(text, false).is_err());
        }
        for text in ["<MPD type = 'dynamic'>", "<MPD><ContentProtection/>"] {
            assert!(check_manifest(text, true).is_err());
        }
        assert!(check_manifest("#EXTM3U\n#EXT-X-ENDLIST", false).is_ok());
        assert!(check_manifest("<MPD type=\"static\">", true).is_ok());
    }

    #[test]
    fn resolutions_are_unique_and_use_the_matching_audio_program() {
        let media: Media = serde_json::from_value(serde_json::json!({
            "format":{"duration":"5.0"},
            "streams":[
                {"index":0,"codec_type":"audio"},
                {"index":1,"codec_type":"video","height":360},
                {"index":2,"codec_type":"video","height":720},
                {"index":3,"codec_type":"audio"},
                {"index":4,"codec_type":"video","height":720}
            ],
            "programs":[{"streams":[
                {"index":2,"codec_type":"video","height":720},
                {"index":3,"codec_type":"audio"}
            ]}]
        }))
        .unwrap();
        assert_eq!(media.heights().unwrap(), [720, 360]);
        assert_eq!(media.tracks(720).unwrap(), (2, Some(3)));
        assert_eq!(media.tracks(360).unwrap(), (1, Some(0)));
        assert!(media.tracks(1080).is_err());
    }
}
