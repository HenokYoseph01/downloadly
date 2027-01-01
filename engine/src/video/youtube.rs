//! Resolve one watch page on demand. Only its stable ID goes into the queue.
//! Expiring format URLs stay in the extractor's JSON, passed through private pipes.
use super::Quality;
use crate::{bandwidth, interrupt};
use reqwest::Url;
use serde::Deserialize;
use std::{io, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};

const INSTALL: &str =
    "Install yt-dlp with JavaScript support. See YouTube setup in the LinuxIDM README.";
const UNAVAILABLE: &str = "Could not read this YouTube video. Check public access, your connection and the yt-dlp version.";
const UNSUPPORTED: &str =
    "Choose a single, accessible YouTube video with unprotected on-demand tracks.";
const FAILED: &str =
    "YouTube transfer incomplete. Check access and retry with an up-to-date yt-dlp.";
const MAX_INFO: u64 = 16 * 1024 * 1024;

pub(crate) fn youtube_host(url: &Url) -> bool {
    matches!(
        url.host_str(),
        Some("youtube.com" | "www.youtube.com" | "m.youtube.com" | "youtu.be")
    )
}

pub fn youtube_id(url: &Url) -> Option<String> {
    if !youtube_host(url)
        || !matches!(url.scheme(), "http" | "https")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let path = url.path().strip_suffix('/').unwrap_or(url.path());
    let id = if url.host_str() == Some("youtu.be") {
        path.strip_prefix('/')?.to_owned()
    } else if path == "/watch" {
        url.query_pairs()
            .find(|(key, _)| key == "v")?
            .1
            .into_owned()
    } else {
        path.strip_prefix("/shorts/")
            .or_else(|| path.strip_prefix("/embed/"))?
            .to_owned()
    };
    (id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
    .then_some(id)
}

fn extractor() -> Command {
    let bin = std::env::var_os("HOME")
        .map(|home| Path::new(&home).join(".local/lib/linuxidm/yt-dlp-env/bin"));
    let executable = bin
        .as_ref()
        .map(|dir| dir.join("yt-dlp"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| "yt-dlp".into());
    let mut cmd = Command::new(executable);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .args([
            "--ignore-config",
            "--no-plugin-dirs",
            "--no-cache-dir",
            "--no-playlist",
            "--no-warnings",
            "--socket-timeout",
            "15",
            "--retries",
            "1",
            "--no-progress",
            "--js-runtimes",
        ]);
    // A browser launched outside the shell may have no Node version manager on PATH.
    if let Some(node) = bin.map(|dir| dir.join("node")).filter(|p| p.is_file()) {
        cmd.arg(format!("node:{}", node.display()));
    } else {
        cmd.arg("node");
    }
    cmd
}

#[derive(Deserialize)]
struct Info {
    id: String,
    title: Option<String>,
    duration: f64,
    availability: String,
    live_status: String,
    formats: Vec<Track>,
}

#[derive(Deserialize)]
struct Track {
    format_id: String,
    protocol: Option<String>,
    ext: Option<String>,
    acodec: Option<String>,
    vcodec: Option<String>,
    height: Option<u32>,
    has_drm: Option<serde_json::Value>,
    filesize: Option<u64>,
    filesize_approx: Option<f64>,
}

impl Track {
    fn demuxer(&self) -> Option<&'static str> {
        match self.ext.as_deref()? {
            "mp4" | "m4a" => Some("mov"),
            "webm" => Some("matroska"),
            _ => None,
        }
    }
    fn audio(&self) -> bool {
        self.acodec.as_deref().is_some_and(|c| c != "none")
    }
    fn video(&self) -> bool {
        self.vcodec.as_deref().is_some_and(|c| c != "none")
    }
}

struct Choice<'a> {
    height: u32,
    tracks: Vec<&'a Track>,
}

impl Choice<'_> {
    fn quality(&self) -> Quality {
        let bytes = self.tracks.iter().try_fold(0u64, |sum, t| {
            sum.checked_add(
                t.filesize
                    .or_else(|| t.filesize_approx.map(|size| size.round() as u64))?,
            )
        });
        Quality {
            height: self.height,
            bytes,
        }
    }
}

impl Info {
    fn parse(data: &[u8], id: &str) -> io::Result<Self> {
        let mut info: Self =
            serde_json::from_slice(data).map_err(|_| io::Error::other(UNSUPPORTED))?;
        if info.id != id
            || !matches!(info.availability.as_str(), "public" | "unlisted")
            || !matches!(info.live_status.as_str(), "not_live" | "was_live")
            || !info.duration.is_finite()
            || info.duration <= 0.
        {
            return Err(io::Error::other(UNSUPPORTED));
        }
        info.formats.retain(|t| {
            matches!(t.has_drm, None | Some(serde_json::Value::Bool(false)))
                && t.protocol.as_deref() == Some("https")
                && t.demuxer().is_some()
                // Multi-language tracks can have IDs such as 251-1. Never
                // accept yt-dlp selector expressions from the metadata.
                && t.format_id.split('-').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
        });
        Ok(info)
    }

    fn choices(&self) -> io::Result<Vec<Choice<'_>>> {
        // yt-dlp sorts formats from least to most preferred. Keep the best
        // playable pair for each height, including already combined files.
        let audio = self.formats.iter().rev().find(|t| t.audio() && !t.video());
        let mut options = std::collections::BTreeMap::new();
        if let Some(track) = audio {
            options.insert(0, vec![track]);
        }
        for track in self.formats.iter().filter(|t| t.video()) {
            let Some(height) = track.height.filter(|h| *h > 0) else {
                continue;
            };
            if track.audio() {
                options.insert(height, vec![track]);
                options.entry(0).or_insert_with(|| vec![track]);
            } else if let Some(audio) = audio {
                options.insert(height, vec![track, audio]);
            }
        }
        if options.is_empty() {
            return Err(io::Error::other(UNSUPPORTED));
        }
        Ok(options
            .into_iter()
            .rev()
            .map(|(height, tracks)| Choice { height, tracks })
            .collect())
    }
}

async fn inspect(url: &Url, id: &str) -> io::Result<(Info, Vec<u8>)> {
    timeout(Duration::from_secs(60), async {
        let mut child = extractor()
            .args(["--dump-single-json", "--skip-download", "--", url.as_str()])
            .spawn()
            .map_err(|_| io::Error::other(INSTALL))?;
        let mut data = Vec::new();
        child
            .stdout
            .take()
            .unwrap()
            .take(MAX_INFO + 1)
            .read_to_end(&mut data)
            .await?;
        if data.len() as u64 > MAX_INFO || !child.wait().await?.success() {
            return Err(io::Error::other(UNAVAILABLE));
        }
        Ok((Info::parse(&data, id)?, data))
    })
    .await
    .map_err(|_| io::Error::other("YouTube quality check timed out."))?
}

/// Convert an untrusted title to one visible Linux filename component.
/// Leave room for a duplicate number, extension and partial-file suffixes.
pub fn title_stem(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter_map(|c| match c {
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' => None,
            '/' | '\\' => Some('-'),
            c if c.is_control() => Some(' '),
            c => Some(c),
        })
        .collect();
    let mut title = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut end = title.len().min(200);
    while !title.is_char_boundary(end) {
        end -= 1;
    }
    title.truncate(end);
    let title = title.trim_matches(|c: char| c == '.' || c.is_whitespace());
    (!title.is_empty() && title.chars().any(|c| c != '-' && !c.is_whitespace()))
        .then(|| title.to_owned())
}

pub(super) async fn details(url: &Url, id: &str) -> io::Result<super::VideoDetails> {
    let (info, _) = inspect(url, id).await?;
    Ok(super::VideoDetails {
        title: info.title.as_deref().and_then(title_stem),
        options: info.choices()?.iter().map(Choice::quality).collect(),
    })
}

pub(super) async fn fetch(
    url: &Url,
    id: &str,
    height: u32,
    scratch: &Path,
    ffmpeg: &mut Command,
    progress: &mut impl FnMut(u64, Option<u64>, u64, bool),
) -> io::Result<f64> {
    progress(0, None, 0, false);
    let (info, data) = interrupt::wait(inspect(url, id)).await??;
    let choice = info
        .choices()?
        .into_iter()
        .find(|c| c.height == height)
        .ok_or_else(|| io::Error::other("YouTube resolution unavailable. Check quality again."))?;
    let size = choice.quality().bytes;
    let mut total = 0;
    let mut buf = vec![0; 128 * 1024];
    for (index, track) in choice.tracks.iter().enumerate() {
        let path = scratch.join(index.to_string());
        let mut file = tokio::fs::File::create_new(&path).await?;
        let mut child = extractor()
            .stdin(Stdio::piped())
            .args([
                "--load-info-json",
                "-",
                "--fixup",
                "never",
                "-f",
                &track.format_id,
                "-o",
                "-",
            ])
            .spawn()
            .map_err(|_| io::Error::other(INSTALL))?;
        let mut stdin = child.stdin.take().unwrap();
        interrupt::wait(stdin.write_all(&data)).await??;
        drop(stdin);
        let mut stream = child.stdout.take().unwrap();
        let start = total;
        loop {
            let n = interrupt::wait(stream.read(&mut buf)).await??;
            if n == 0 {
                break;
            }
            let mut left = n;
            while left > 0 {
                left -= bandwidth::grant(left).await?;
            }
            file.write_all(&buf[..n]).await?;
            total += n as u64;
            progress(total, size, 0, false);
        }
        file.flush().await?;
        if !interrupt::wait(child.wait()).await??.success()
            || total == start
            || track.filesize.is_some_and(|bytes| bytes != total - start)
        {
            return Err(io::Error::other(FAILED));
        }
        ffmpeg
            .args([
                "-protocol_whitelist",
                "file",
                "-f",
                track.demuxer().unwrap(),
                "-i",
            ])
            .arg(path);
    }
    if height > 0 {
        ffmpeg.args(["-map", "0:v:0"]);
    }
    ffmpeg.args([
        "-map",
        if choice.tracks.len() == 2 {
            "1:a:0"
        } else {
            "0:a:0"
        },
    ]);
    Ok(info.duration)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::media_url;
    use serde_json::json;

    #[test]
    fn titles_preserve_unicode_and_fit_one_filename() {
        assert_eq!(
            title_stem("..አማርኛ / Rust\\Demo\n 1.2\u{202e}").as_deref(),
            Some("አማርኛ - Rust-Demo 1.2")
        );
        assert_eq!(title_stem("...\t\0"), None);
        let long = title_stem(&"月".repeat(120)).unwrap();
        assert_eq!(long.len(), 198);
        assert_eq!(title_stem(&long).unwrap(), long);
    }

    #[test]
    fn normalize_one_video_drop_playlist_and_tracking() {
        for raw in [
            "https://www.youtube.com/watch?list=ignore&v=Test_123-45&t=9",
            "https://m.youtube.com/shorts/Test_123-45/",
            "https://youtube.com/embed/Test_123-45",
            "http://youtu.be/Test_123-45?si=ignore",
        ] {
            assert_eq!(
                media_url(raw, false).unwrap().as_str(),
                "https://youtu.be/Test_123-45"
            );
        }
        for raw in [
            "https://www.youtube.com/playlist?list=Test_123-45",
            "https://youtube.com.example.com/watch?v=Test_123-45",
            "https://user@youtu.be/Test_123-45",
            "https://youtu.be:444/Test_123-45",
            "https://youtu.be/Test_123-45/next",
            "https://www.youtube.com/watch?v=Test%2F123-45",
            "https://www.youtube.com/watch?v=too_short",
        ] {
            assert!(media_url(raw, false).is_err(), "{raw}");
        }
    }

    #[test]
    fn pair_tracks_and_filter_unavailable_formats() {
        let mut data = json!({
            "id":"Test_123-45","availability":"public","live_status":"not_live","duration":4,
            "formats":[
                {"format_id":"18","ext":"mp4","protocol":"https","height":360,"vcodec":"h264","acodec":"aac","filesize":101},
                {"format_id":"251-1","ext":"webm","protocol":"https","vcodec":"none","acodec":"opus","filesize":20},
                {"format_id":"136","ext":"mp4","protocol":"https","height":720,"vcodec":"h264","acodec":"none","filesize_approx":240},
                {"format_id":"137","ext":"mp4","protocol":"https","height":1080,"vcodec":"h264","has_drm":true},
                {"format_id":"best+audio","ext":"mp4","protocol":"https","height":2160,"vcodec":"h264"}
            ]
        });
        let parse = |data: &serde_json::Value| {
            Info::parse(&serde_json::to_vec(data).unwrap(), "Test_123-45")
        };
        let info = parse(&data).unwrap();
        let choices = info.choices().unwrap();
        let sizes: Vec<_> = choices
            .iter()
            .map(|c| (c.height, c.quality().bytes))
            .collect();
        assert_eq!(sizes, [(720, Some(260)), (360, Some(101)), (0, Some(20))]);
        data["availability"] = json!("private");
        assert!(parse(&data).is_err());
        data["availability"] = json!("public");
        data["live_status"] = json!("is_live");
        assert!(parse(&data).is_err());
        data["live_status"] = json!("not_live");
        data["id"] = json!("Unexpected1");
        assert!(parse(&data).is_err());
    }
}
