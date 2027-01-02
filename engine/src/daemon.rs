//! One newline-delimited JSON request per local connection. Only the process
//! holding daemon.lock may bind, replace or remove the socket.
use crate::{DownloadManager, Job, ManagerError, Result};
use futures_util::stream::{FuturesUnordered, StreamExt};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::time::{sleep, timeout};

pub fn state_dir() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .ok_or_else(|| ManagerError::Invalid("set HOME or XDG_STATE_HOME".into()))?;
    Ok(base.join("linuxidm"))
}

const SOCKET: &str = "control.sock";
/// Bump when an idle service should pick up new download behavior.
/// Releases before adaptive fast trials report revision zero by default.
pub const ENGINE_REVISION: u32 = 1;
const MAX_REQUEST: u64 = 64 * 1024;
const MAX_REPLY: u64 = 32 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Status,
    Stop,
    Configure {
        preferences: crate::Preferences,
    },
    Add {
        url: String,
        #[serde(with = "crate::wire_path")]
        output: PathBuf,
        connections: usize,
        priority: i32,
    },
    List,
    Errors {
        id: i64,
    },
    Pause {
        id: i64,
    },
    Resume {
        id: i64,
    },
    Cancel {
        id: i64,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "result")]
pub enum Reply {
    Status {
        pid: u32,
        jobs: usize,
        #[serde(default)]
        supports_preferences: bool,
        #[serde(default)]
        supports_video: bool,
        #[serde(default)]
        supports_stream_resume: bool,
        #[serde(default)]
        supports_youtube: bool,
        #[serde(default)]
        supports_dynamic_ranges: bool,
        #[serde(default)]
        supports_adaptive_connections: bool,
        #[serde(default)]
        supports_palettes: bool,
        #[serde(default)]
        supports_recovery: bool,
        #[serde(default)]
        engine_revision: u32,
    },
    Added {
        id: i64,
    },
    Saved {
        id: i64,
        bytes: u64,
    },
    Jobs {
        jobs: Vec<Job>,
    },
    Errors {
        errors: Vec<(i64, String)>,
    },
    Ok,
    Error {
        message: String,
    },
}

fn invalid(message: impl Into<String>) -> ManagerError {
    ManagerError::Invalid(message.into())
}

impl Request {
    // Share validation and state transitions between the daemon and offline CLI.
    pub fn execute(self, manager: &DownloadManager) -> Result<Reply> {
        match self {
            Self::Add {
                url,
                output,
                connections,
                priority,
            } => {
                if !output.is_absolute() {
                    return Err(invalid("IPC requires an absolute output path"));
                }
                let id = manager.enqueue(&url, &output, connections, priority)?;
                return Ok(Reply::Added { id });
            }
            Self::List => {
                return Ok(Reply::Jobs {
                    jobs: manager.jobs()?,
                });
            }
            Self::Errors { id } => {
                return Ok(Reply::Errors {
                    errors: manager.errors(id)?,
                });
            }
            Self::Configure { preferences } => manager.save_preferences(&preferences)?,
            Self::Pause { id } => manager.pause(id)?,
            Self::Cancel { id } => manager.cancel(id)?,
            Self::Resume { id } => manager.requeue(id)?,
            Self::Stop | Self::Status => return Err(invalid("command requires a running daemon")),
        }
        Ok(Reply::Ok)
    }
}

fn uid() -> u32 {
    // SAFETY: geteuid takes no arguments and has no preconditions.
    unsafe { libc::geteuid() }
}

fn private_dir(dir: &Path) -> Result<()> {
    let info = dir.symlink_metadata()?;
    if !info.is_dir() || info.uid() != uid() || info.mode() & 0o077 != 0 {
        return Err(invalid(format!(
            "{} must be a private directory owned by you (mode 700)",
            dir.display()
        )));
    }
    Ok(())
}

// Hold this for the lifetime of either kind of CLI queue runner so that
// racing "run" and "start" cannot accidentally double the requested limit.
pub fn queue_lock(dir: &Path) -> Result<File> {
    try_lock(&dir.join("daemon.lock"))?
        .ok_or_else(|| invalid("another queue runner or daemon is already running"))
}

fn try_lock(path: &Path) -> Result<Option<File>> {
    let lock = File::options()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    // SAFETY: lock owns this descriptor until after the socket is removed.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let e = io::Error::last_os_error();
        if e.kind() == ErrorKind::WouldBlock {
            return Ok(None);
        }
        return Err(e.into());
    }

    Ok(Some(lock))
}

fn prepare_dir(dir: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    private_dir(dir)
}

struct Endpoint {
    path: PathBuf,
    listener: UnixListener,
    _lock: File,
}

impl Endpoint {
    fn bind(dir: &Path) -> Result<Self> {
        prepare_dir(dir)?;
        let lock = queue_lock(dir)?;
        let path = dir.join(SOCKET);
        match path.symlink_metadata() {
            Ok(info) if info.file_type().is_socket() => fs::remove_file(&path)?,
            Ok(_) => return Err(invalid("refusing to replace a non-socket control path")),
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        let listener = UnixListener::bind(&path)?;
        let endpoint = Self {
            path,
            listener,
            _lock: lock,
        };
        fs::set_permissions(&endpoint.path, fs::Permissions::from_mode(0o600))?;
        Ok(endpoint)
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        if self
            .path
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_socket())
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

async fn read_frame(stream: &mut UnixStream, limit: u64) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    BufReader::new(stream.take(limit))
        .read_until(b'\n', &mut line)
        .await?;
    if !line.ends_with(b"\n") {
        return Err(io::Error::other("incomplete or oversized daemon message"));
    }
    Ok(line)
}

async fn send_reply(stream: &mut UnixStream, reply: Reply) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(&reply)?;
    bytes.push(b'\n');
    stream.write_all(&bytes).await
}

async fn handle(mut stream: UnixStream, manager: &DownloadManager) -> Option<UnixStream> {
    let request = read_frame(&mut stream, MAX_REQUEST)
        .await
        .ok()
        .and_then(|data| serde_json::from_slice::<Request>(&data).ok());
    let reply = match request {
        Some(Request::Stop) => return Some(stream),
        Some(Request::Status) => Reply::Status {
            pid: std::process::id(),
            jobs: manager.job_limit(),
            supports_preferences: true,
            supports_video: true,
            supports_stream_resume: true,
            supports_youtube: true,
            supports_dynamic_ranges: true,
            supports_adaptive_connections: true,
            supports_palettes: true,
            supports_recovery: true,
            engine_revision: ENGINE_REVISION,
        },
        Some(request) => request.execute(manager).unwrap_or_else(|e| Reply::Error {
            message: e.to_string(),
        }),
        None => Reply::Error {
            message: "invalid daemon request".into(),
        },
    };
    let _ = send_reply(&mut stream, reply).await;
    None
}

async fn serve(
    listener: &UnixListener,
    manager: &DownloadManager,
    stopping: &mut Option<UnixStream>,
) -> Result<()> {
    let mut clients = FuturesUnordered::new();
    loop {
        tokio::select! {
            accepted = listener.accept(), if clients.len() < 32 => {
                let (stream, _) = accepted?;
                if stream.peer_cred().is_ok_and(|cred| cred.uid() == uid()) {
                    clients.push(timeout(Duration::from_secs(6), handle(stream, manager)));
                }
            }
            ready = clients.next(), if !clients.is_empty() => {
                if let Some(Ok(Some(stream))) = ready {
                    *stopping = Some(stream);
                    return Ok(());
                }
            }
        }
    }
}

pub async fn run(dir: &Path, limit: usize) -> Result<()> {
    let endpoint = Endpoint::bind(dir)?;
    let manager = DownloadManager::open(dir)?;
    let mut stopping = None;
    let result = manager
        .run_until(limit, serve(&endpoint.listener, &manager, &mut stopping))
        .await;
    drop(endpoint);
    // A successful stop acknowledges durable checkpoints and a released lock.
    if let Some(mut stream) = stopping {
        let reply = match &result {
            Ok(_) => Reply::Ok,
            Err(e) => Reply::Error {
                message: e.to_string(),
            },
        };
        let _ = send_reply(&mut stream, reply).await;
    }
    result.map(|_| ())
}

// Fall back to foreground behavior only when no daemon was contacted.
// Replaying a request after losing its reply could run it twice.
pub async fn call(dir: &Path, request: &Request) -> Result<Option<Reply>> {
    call_peer(dir, request, None).await
}

/// A legacy daemon would claim the job before it understands video tracks.
pub async fn video_ready(dir: &Path) -> Result<bool> {
    match call(dir, &Request::Status).await? {
        None => Ok(false),
        Some(Reply::Status {
            supports_youtube: true,
            ..
        }) => Ok(true),
        _ => Err(invalid(
            "Open the updated desktop app and wait for the service upgrade before adding videos.",
        )),
    }
}

// During handover never send Stop to a different service that won the socket.
async fn call_peer(dir: &Path, request: &Request, expected: Option<u32>) -> Result<Option<Reply>> {
    let path = dir.join(SOCKET);
    if !path.try_exists()? {
        return Ok(None);
    }
    private_dir(dir)?;
    let exchange = async {
        let mut stream = match UnixStream::connect(path).await {
            Ok(stream) => stream,
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        };
        let peer = stream.peer_cred()?;
        if peer.uid() != uid() {
            return Err(invalid("unexpected daemon owner"));
        }
        if expected.is_some_and(|pid| peer.pid() != Some(pid as i32)) {
            return Ok(None);
        }
        let mut bytes = serde_json::to_vec(request).map_err(io::Error::other)?;
        bytes.push(b'\n');
        if bytes.len() as u64 > MAX_REQUEST {
            return Err(invalid("daemon request exceeds 64 KiB"));
        }
        stream.write_all(&bytes).await?;
        let data = read_frame(&mut stream, MAX_REPLY).await?;
        match serde_json::from_slice(&data).map_err(io::Error::other)? {
            Reply::Error { message } => Err(invalid(message)),
            reply => Ok(Some(reply)),
        }
    };
    let seconds = if matches!(request, Request::Stop) {
        60
    } else {
        8
    };
    timeout(Duration::from_secs(seconds), exchange)
        .await
        .map_err(|_| io::Error::new(ErrorKind::TimedOut, "daemon request timed out"))?
}

/// Called only after a new job is durable. Never replay a submission on failure.
pub async fn ensure_running(dir: &Path, limit: usize) -> Result<()> {
    if matches!(
        call(dir, &Request::Status).await?,
        Some(Reply::Status { .. })
    ) {
        return Ok(());
    }
    if let Err(error) = launch(dir, limit).await {
        // Concurrent browser hosts can both see the service offline.
        for _ in 0..10 {
            if matches!(
                call(dir, &Request::Status).await?,
                Some(Reply::Status { .. })
            ) {
                return Ok(());
            }
            sleep(Duration::from_millis(50)).await;
        }
        return Err(error);
    }
    Ok(())
}

pub async fn start(dir: &Path, limit: usize) -> Result<()> {
    let (pid, jobs) = launch(dir, limit).await?;
    println!("Daemon started (PID {pid}, up to {jobs} active jobs)");
    Ok(())
}

async fn launch(dir: &Path, limit: usize) -> Result<(u32, usize)> {
    if call(dir, &Request::Status).await?.is_some() {
        return Err(invalid("daemon already running"));
    }
    // Initialize and validate the state directory while errors are still visible.
    prepare_dir(dir)?;
    drop(queue_lock(dir)?);
    drop(DownloadManager::open(dir)?);
    let mut child = detached(&["daemon", "--jobs", &limit.to_string()])?;
    for _ in 0..150 {
        if let Some(status) = child.try_wait()? {
            return Err(io::Error::other(format!(
                "daemon exited with {status}. Run linuxidm daemon for diagnostics"
            ))
            .into());
        }
        if let Some(Reply::Status { pid, jobs, .. }) = call(dir, &Request::Status).await? {
            if pid == child.id() {
                return Ok((pid, jobs));
            }
            return Err(invalid("another daemon already running"));
        }
        sleep(Duration::from_millis(40)).await;
    }
    Err(io::Error::other("daemon did not become ready. Check linuxidm status").into())
}

fn detached(args: &[&str]) -> Result<Child> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(args)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: only async-signal-safe setsid and errno access between fork and exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(command.spawn()?)
}

/// Launch the replacement before stopping anything. It can wait for the queue
/// to drain even if the user closes the window in the meantime.
pub fn prepare_upgrade(pid: u32) -> Result<Child> {
    detached(&["--upgrade-service", &pid.to_string()])
}

fn managed_by_systemd(pid: u32) -> io::Result<bool> {
    let groups = fs::read_to_string(format!("/proc/{pid}/cgroup"))?;
    Ok(groups
        .lines()
        .any(|line| line.split('/').any(|group| group == "linuxidm.service")))
}

async fn legacy_limit(dir: &Path, pid: u32) -> Result<Option<usize>> {
    Ok(match call_peer(dir, &Request::Status, Some(pid)).await? {
        Some(Reply::Status {
            pid: actual,
            jobs,
            engine_revision,
            ..
        }) if actual == pid && engine_revision < ENGINE_REVISION => Some(jobs),
        _ => None,
    })
}

/// Only replace a live, incompatible worker. A user stop or another client
/// winning the upgrade makes this process exit without starting a new queue.
pub async fn upgrade(dir: &Path, pid: u32) -> Result<()> {
    private_dir(dir)?;
    let Some(guard) = try_lock(&dir.join("upgrade.lock"))? else {
        return Ok(());
    };
    if legacy_limit(dir, pid).await?.is_none() {
        return Ok(());
    }
    let systemd = managed_by_systemd(pid)?;
    let manager = DownloadManager::open(dir)?;
    loop {
        crate::interrupt::check()?;
        let Some(Reply::Jobs { jobs }) = call_peer(dir, &Request::List, Some(pid)).await? else {
            return Ok(());
        };
        if !jobs.iter().any(|job| {
            matches!(
                job.status,
                crate::Status::Queued
                    | crate::Status::Running
                    | crate::Status::Pausing
                    | crate::Status::Cancelling
            )
        }) {
            break;
        }
        sleep(Duration::from_secs(1)).await;
    }
    let Some(previous_limit) = legacy_limit(dir, pid).await? else {
        return Ok(());
    };
    if systemd {
        // Never take ownership away from the user service. Restart only when
        // its installed executable has been replaced, avoiding restart loops.
        let exe = fs::read_link(format!("/proc/{pid}/exe"))?;
        use std::os::unix::ffi::OsStrExt;
        let installed = exe
            .as_os_str()
            .as_bytes()
            .strip_suffix(b" (deleted)")
            .map(std::ffi::OsStr::from_bytes)
            .and_then(|path| fs::metadata(path).ok());
        if !installed.is_some_and(|m| m.is_file() && m.mode() & 0o111 != 0) {
            return Err(invalid("The systemd executable still needs updating"));
        }
        let status = Command::new("systemctl")
            .args(["--user", "try-restart", "linuxidm.service"])
            .status()?;
        if !status.success() {
            return Err(invalid("systemd could not update LinuxIDM"));
        }
        return Ok(());
    }
    // Retain an explicit --jobs override unless settings were saved while waiting.
    let limit = manager
        .saved_preferences()?
        .map_or(previous_limit, |p| p.jobs);
    drop(manager);
    if !matches!(
        call_peer(dir, &Request::Stop, Some(pid)).await?,
        Some(Reply::Ok)
    ) {
        return Ok(());
    }
    drop(guard);
    run(dir, limit).await
}
