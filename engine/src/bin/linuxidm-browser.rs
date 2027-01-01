//! One sendNativeMessage call per process. Stdout is exclusively framed JSON.
use linuxidm::DownloadManager;
use linuxidm::daemon::{self, Reply, Request};
use percent_encoding::percent_decode_str;
use reqwest::Url;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const CHROMIUM: &str = "chrome-extension://njkgfhdgjgdkacnhmlpiookockbjnlia/";
const FIREFOX: &str = "linuxidm@linuxidm.local";
const MAX_FRAME: usize = 64 * 1024;
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "lowercase", deny_unknown_fields)]
enum Message {
    Status {},
    Appearance {},
    Probe {
        url: String,
    },
    Audio {
        url: String,
        title: Option<String>,
    },
    Video {
        url: String,
        title: Option<String>,
        height: u32,
    },
    Add {
        url: String,
        #[serde(default)]
        automatic: bool,
    },
}

fn read_message(mut reader: impl Read) -> Result<Message> {
    let mut header = [0; 4];
    reader
        .read_exact(&mut header)
        .map_err(|_| "Missing header")?;
    let len = u32::from_ne_bytes(header) as usize;
    if !(1..=MAX_FRAME).contains(&len) {
        return Err("Invalid message length");
    }
    let mut body = vec![0; len];
    reader
        .read_exact(&mut body)
        .map_err(|_| "Incomplete message")?;
    serde_json::from_slice(&body).map_err(|_| "Invalid browser request")
}

fn link(raw: &str) -> Result<(Url, String)> {
    let invalid = "Choose a direct HTTP or HTTPS link without embedded credentials.";
    if raw.len() > 16384 || raw.chars().any(char::is_control) {
        return Err(invalid);
    }
    let mut url = Url::parse(raw).map_err(|_| invalid)?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid);
    }
    url.set_fragment(None);
    let segment = url.path().rsplit('/').next().unwrap_or_default();
    let decoded = percent_decode_str(segment).decode_utf8_lossy();
    let name = decoded.trim();
    // Never accept a path, hidden file, partial metadata or a disguised suffix.
    if name.starts_with('.')
        || name.len() > 220
        || name.ends_with(".part")
        || name.ends_with(".part.json")
        || name.contains(['/', '\\'])
        || name.chars().any(|c| {
            c.is_control() || matches!(c,'\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        return Err("Unsafe file name. Choose a name in the desktop app.");
    }
    let file = if name.is_empty() { "download" } else { name }.to_owned();
    Ok((url, file))
}

fn downloads() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let fallback = home.join("Downloads");
    if let Ok(out) = Command::new("xdg-user-dir").arg("DOWNLOAD").output() {
        let mut bytes = out.stdout;
        if bytes.last() == Some(&b'\n') {
            bytes.pop();
        }
        let path = PathBuf::from(std::ffi::OsString::from_vec(bytes));
        // xdg-user-dir prints HOME when no Downloads entry is configured.
        if out.status.success()
            && path.is_absolute()
            && path.is_dir()
            && (path != home || !fallback.is_dir())
        {
            return Some(path);
        }
    }
    Some(fallback)
}

async fn handle(dir: &Path, message: Message) -> Result<Value> {
    let unavailable = "Could not reach LinuxIDM. Check the desktop queue.";
    let (url, automatic, height, title) = match message {
        Message::Appearance {} => {
            let prefs = linuxidm::Preferences::read_only(dir).map_err(|_| unavailable)?;
            return Ok(json!({"ok":true,"accent":prefs.accent,"light":prefs.light}));
        }
        Message::Status {} => {
            let online = matches!(
                daemon::call(dir, &Request::Status)
                    .await
                    .map_err(|_| unavailable)?,
                Some(Reply::Status { .. })
            );
            let auto_start = DownloadManager::open(dir)
                .and_then(|db| db.preferences())
                .map_err(|_| unavailable)?
                .auto_start;
            return Ok(json!({"ok": true, "online": online,"autoStart":auto_start}));
        }
        Message::Add { url, automatic } => (url, automatic, None, None),
        Message::Probe { url } => {
            let (url, _) = link(&url)?;
            return Ok(match linuxidm::video::details(url.as_str()).await {
                Ok(linuxidm::video::VideoDetails { title, options }) => {
                    json!({"ok":true,"title":title,"options":options,"heights":options.iter().filter(|q|q.height>0).map(|q|q.height).collect::<Vec<_>>()})
                }
                Err(error) => json!({"ok":false,"error":error.to_string()}),
            });
        }
        Message::Audio { url, title } => (url, false, Some(0), title),
        Message::Video { height: 0, .. } => {
            return Err("Select a video resolution.");
        }
        Message::Video { url, height, title } => (url, false, Some(height), title),
    };
    let (url, mut name) = link(&url)?;
    let youtube = linuxidm::video::youtube_id(&url);
    if let Some(id) = &youtube {
        let height = height.ok_or("Open the YouTube video and choose Find videos in LinuxIDM.")?;
        let stem = title
            .as_deref()
            .and_then(linuxidm::video::title_stem)
            .unwrap_or_else(|| format!("youtube-{id}"));
        let extension = if height == 0 { "mka" } else { "mkv" };
        name = format!("{stem}.{extension}");
    } else if let Some(height) = height {
        let stem = Path::new(&name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("video");
        name = if height == 0 {
            format!("{stem}.mka")
        } else {
            format!("{stem}-{height}p.mkv")
        };
    }
    let manager = DownloadManager::open(dir).map_err(|_| "Cannot open the LinuxIDM queue.")?;
    let prefs = manager
        .preferences()
        .map_err(|_| "Cannot read download preferences.")?;
    let folder = prefs
        .directory
        .or_else(downloads)
        .filter(|p| p.is_absolute() && p.is_dir())
        .ok_or("Choose an existing download folder in LinuxIDM preferences.")?;
    let output = folder.join(&name);
    if height.is_none() {
        for suffix in ["", ".part", ".part.json"] {
            if folder
                .join(format!("{name}{suffix}"))
                .symlink_metadata()
                .is_ok()
            {
                return Err("File already exists. Choose another name in LinuxIDM.");
            }
        }
    }
    if let Some(height) = height {
        let online = daemon::video_ready(dir)
            .await
            .map_err(|_| "Open the updated desktop app and wait for the service upgrade.")?;
        let id = manager
            .enqueue_video(&folder, url.as_str(), &name, height, 0, youtube.is_some())
            .map_err(
                |_| "Cannot queue video. Check the link, resolution and file name in LinuxIDM.",
            )?;
        let online =
            online || (prefs.auto_start && daemon::ensure_running(dir, prefs.jobs).await.is_ok());
        return Ok(json!({"ok":true,"id":id,"online":online}));
    }
    let request = Request::Add {
        url: url.into(),
        output,
        connections: prefs.connections,
        priority: 0,
    };
    // Never replay an ambiguous response. Only an explicitly offline queue
    // accepts a manual submission locally. Automatic capture must fall back.
    let failed = "Could not add file. Check for a duplicate in LinuxIDM.";
    let (reply, online) = match daemon::call(dir, &request).await.map_err(|_| failed)? {
        Some(reply) => (reply, true),
        None if automatic => {
            if !prefs.auto_start || daemon::ensure_running(dir, prefs.jobs).await.is_err() {
                return Err("Service stopped. Kept in browser.");
            }
            (
                daemon::call(dir, &request)
                    .await
                    .map_err(|_| failed)?
                    .ok_or(failed)?,
                true,
            )
        }
        None => (request.execute(&manager).map_err(|_| failed)?, false),
    };
    let Reply::Added { id } = reply else {
        return Err(unavailable);
    };
    let online =
        online || (prefs.auto_start && daemon::ensure_running(dir, prefs.jobs).await.is_ok());
    Ok(json!({"ok":true,"id":id,"online":online}))
}

async fn run() -> Result<Value> {
    let mut args = std::env::args_os().skip(1);
    let first = args.next().ok_or("Unknown browser")?;
    let firefox = Path::new(&first).is_absolute() && args.next().is_some_and(|id| id == FIREFOX);
    if first != CHROMIUM && !firefox {
        return Err("Unknown extension");
    }
    let message = read_message(io::stdin().lock())?;
    let dir = daemon::state_dir().map_err(|_| "Missing LinuxIDM state directory.")?;
    handle(&dir, message).await
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    // The detached worker inherits no native messaging pipes. This mode can
    // only be selected by process arguments, never by a browser message.
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let [cmd, flag, count] = args.as_slice() {
        if cmd == "daemon" && flag == "--jobs" {
            let limit = count
                .to_str()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| io::Error::other("Invalid job limit"))?;
            linuxidm::install_interrupt_handler()?;
            return daemon::run(&daemon::state_dir().map_err(io::Error::other)?, limit)
                .await
                .map_err(io::Error::other);
        }
    }
    let reply = run()
        .await
        .unwrap_or_else(|error| json!({"ok":false,"error":error}));
    let body = serde_json::to_vec(&reply)?;
    let mut out = io::stdout().lock();
    out.write_all(&(body.len() as u32).to_ne_bytes())?;
    out.write_all(&body)?;
    out.flush()
}
