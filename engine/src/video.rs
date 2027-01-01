//! User-selected, on-demand HLS, DASH and YouTube videos. Ordinary files use the HTTP engine.
mod cache;
mod segments;
mod youtube;
use crate::interrupt;
pub(crate) use cache::clear;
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
pub(crate) use youtube::youtube_host;
pub use youtube::{title_stem, youtube_id};

const INSTALL: &str = "Install FFmpeg (including ffprobe) to download streams.";
const UNAVAILABLE: &str = "Cannot read this stream. Check the link and access permissions.";
const UNSUPPORTED: &str = "Choose an unprotected, on-demand HLS or DASH stream.";
const INCOMPLETE: &str = "Video incomplete. Check the stream link and retry.";
const MAX_METADATA: usize = 2 * 1024 * 1024;

fn direct_format(url: &Url) -> Option<&'static str> {
    let path = url.path().to_ascii_lowercase();
    match path.rsplit_once('.')?.1 {
        "mp4" | "mov" | "m4v" => Some("mov"),
        "webm" | "mkv" => Some("matroska"),
        "ogv" => Some("ogg"),
        _ => None,
    }
}

pub(crate) fn media_url(raw: &str, audio: bool) -> io::Result<Url> {
    let invalid =
        || io::Error::other("Enter a YouTube video, .m3u8 or .mpd link without credentials.");
    let mut url = Url::parse(raw).map_err(|_| invalid())?;
    let path = url.path().to_ascii_lowercase();
    if raw.len() > 16384
        || raw.chars().any(char::is_control)
        || !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid());
    }
    if youtube_host(&url) {
        let id = youtube_id(&url)
            .ok_or_else(|| io::Error::other("Paste a link to a single YouTube video."))?;
        return Url::parse(&format!("https://youtu.be/{id}")).map_err(|_| invalid());
    }
    if !(path.ends_with(".m3u8")
        || path.ends_with(".mpd")
        || audio && direct_format(&url).is_some())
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

async fn preflight(url: &Url) -> io::Result<(Url, String)> {
    let failed = |_: reqwest::Error| io::Error::other(UNAVAILABLE);
    let mut response = reqwest::get(url.clone())
        .await
        .map_err(failed)?
        .error_for_status()
        .map_err(failed)?;
    let target = response.url().clone();
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(failed)? {
        if bytes.len() + chunk.len() > MAX_METADATA {
            return Err(io::Error::other(UNSUPPORTED));
        }
        bytes.extend_from_slice(&chunk);
    }
    let text = String::from_utf8(bytes).map_err(|_| io::Error::other(UNSUPPORTED))?;
    check_manifest(&text, url.path().to_ascii_lowercase().ends_with(".mpd"))?;
    Ok((target, text))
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
    bit_rate: Option<String>,
    #[serde(default)]
    tags: std::collections::HashMap<String, String>,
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
        "format=duration:stream=index,height,codec_type,bit_rate:stream_tags=variant_bitrate:program=program_id",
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

#[derive(serde::Serialize)]
pub struct Quality {
    /// Zero is the audio-only option.
    pub height: u32,
    pub bytes: Option<u64>,
}

impl Stream {
    fn rate(&self, variant: bool) -> Option<u64> {
        let tag = if variant {
            self.tags.get("variant_bitrate")
        } else {
            None
        };
        tag.or(self.bit_rate.as_ref())
            .and_then(|v| v.parse().ok())
            .filter(|n| *n > 0)
    }
}
impl Media {
    fn options(&self, dash: bool) -> io::Result<Vec<Quality>> {
        let duration = self.duration()?;
        let estimate =
            |rate: Option<u64>| rate.map(|bps| (bps as f64 * duration / 8.).round() as u64);
        let get = |idx| self.streams.iter().find(|s| s.index == idx);
        let mut choices = Vec::new();
        for height in self.heights()? {
            let (v, a) = self.tracks(height)?;
            let video = get(v).unwrap();
            // HLS variant bandwidth already includes the associated audio.
            let rate = if !dash && video.tags.contains_key("variant_bitrate") {
                video.rate(true)
            } else {
                video.rate(true).and_then(|r| match a {
                    Some(i) => r.checked_add(get(i)?.rate(dash)?),
                    None => Some(r),
                })
            };
            choices.push(Quality {
                height,
                bytes: estimate(rate),
            });
        }
        if let Some(audio) = self.streams.iter().find(|s| s.codec_type == "audio") {
            choices.push(Quality {
                height: 0,
                bytes: estimate(audio.rate(dash)),
            });
        }
        Ok(choices)
    }
}
#[derive(serde::Serialize)]
pub struct VideoDetails {
    pub title: Option<String>,
    pub options: Vec<Quality>,
}

pub async fn details(raw: &str) -> io::Result<VideoDetails> {
    let url = media_url(raw, false)?;
    if let Some(id) = youtube_id(&url) {
        return youtube::details(&url, &id).await;
    }
    let options = inspect(&url)
        .await?
        .options(url.path().to_ascii_lowercase().ends_with(".mpd"))?;
    Ok(VideoDetails {
        title: None,
        options,
    })
}

pub async fn qualities(raw: &str) -> io::Result<Vec<Quality>> {
    Ok(details(raw).await?.options)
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
        for name in ["video.mkv", "0", "1"] {
            let _ = fs::remove_file(self.0.join(name));
        }
        let _ = fs::remove_dir(&self.0);
    }
}

pub(crate) async fn download(
    raw: &str,
    output: &Path,
    height: u32,
    cache: &Path,
    mut progress: impl FnMut(u64, Option<u64>, u64, bool),
) -> io::Result<u64> {
    let url = media_url(raw, height == 0)?;
    let direct = direct_format(&url);
    let youtube = youtube_id(&url);
    let plan = if direct.is_some() || youtube.is_some() {
        None
    } else {
        interrupt::wait(timeout(
            Duration::from_secs(30),
            segments::plan(&url, height),
        ))
        .await?
        .map_err(|_| io::Error::other(UNAVAILABLE))??
    };
    let scratch = Scratch::new(output)?;
    let path = scratch.0.join("video.mkv");
    let mut cmd = tool("ffmpeg");
    cmd.args(["-nostdin", "-n", "-xerror"]);
    let (expected, needs_audio) = if let Some(id) = youtube {
        let duration =
            youtube::fetch(&url, &id, height, &scratch.0, &mut cmd, &mut progress).await?;
        (duration, true)
    } else if let Some(format) = direct {
        // Direct files can interleave audio and video. Acquire the original
        // with the regular range/ETag engine, then copy just the audio track.
        if !cache.try_exists()? {
            fs::DirBuilder::new().mode(0o700).create(cache)?;
        }
        if !cache.symlink_metadata()?.is_dir() {
            return Err(io::Error::other("Invalid audio workspace"));
        }
        let input = cache.join("source");
        if !input.try_exists()? {
            crate::download(url.as_str(), &input, 1, |bytes, size, offset, _| {
                progress(bytes, size, offset, false)
            })
            .await?;
        }
        if !input.symlink_metadata()?.is_file() {
            return Err(io::Error::other("Invalid media source"));
        }
        cmd.args(["-protocol_whitelist", "file", "-f", format, "-i"])
            .arg(input)
            .args(["-map", "0:a:0"]);
        (0., true)
    } else if let Some(plan) = plan {
        cache::fetch(&plan, cache, &mut progress).await?;
        for (index, track) in plan.tracks.iter().enumerate() {
            cmd.args(["-protocol_whitelist", "file", "-f", track.format, "-i"])
                .arg(cache.join(index.to_string()));
        }
        if height > 0 {
            cmd.args(["-map", "0:v:0"]);
        }
        let separate = plan.tracks.len() == 2;
        cmd.args([
            "-map",
            if separate {
                "1:a:0"
            } else if height == 0 {
                "0:a:0"
            } else {
                "0:a:0?"
            },
        ]);
        (plan.tracks[0].duration, separate || height == 0)
    } else {
        if cache.try_exists()? {
            return Err(io::Error::other(
                "Stream layout changed. Restart the download.",
            ));
        }
        progress(0, None, 0, false);
        let media = interrupt::wait(inspect(&url)).await??;
        remote(&mut cmd, &url);
        let audio = if height == 0 {
            media
                .streams
                .iter()
                .find(|s| s.codec_type == "audio")
                .map(|s| s.index)
        } else {
            let (video, audio) = media.tracks(height)?;
            cmd.arg("-map").arg(format!("0:{video}"));
            audio
        };
        if let Some(index) = audio {
            cmd.arg("-map").arg(format!("0:{index}"));
        } else if height == 0 {
            return Err(io::Error::other("No audio track found"));
        }
        (media.duration()?, audio.is_some())
    };
    let cached = youtube_host(&url) || cache.exists();
    interrupt::check()?;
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
        if !cached {
            if let Ok(meta) = path.metadata() {
                progress(meta.len(), None, 0, false);
            }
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
    if height > 0 {
        saved.tracks(height)?;
    }
    if (needs_audio && !saved.streams.iter().any(|s| s.codec_type == "audio"))
        || (height == 0 && saved.streams.iter().any(|s| s.codec_type == "video"))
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
    fn reject_unsafe_and_indirect_manifest_urls() {
        for raw in [
            "file:///tmp/master.m3u8",
            "https://user:pass@example.org/list.mpd",
            "https://example.org/watch?media=a.m3u8",
            "https://example.org/a\n.mpd",
        ] {
            assert!(media_url(raw, false).is_err());
        }
        assert_eq!(
            media_url("https://example.org/clip.MPD?key=one#t=5", false)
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
