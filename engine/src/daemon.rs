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
use std::process::{Command, Stdio};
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
const MAX_REQUEST: u64 = 64 * 1024;
const MAX_REPLY: u64 = 32 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Status,
    Stop,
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
    Status { pid: u32, jobs: usize },
    Added { id: i64 },
    Saved { id: i64, bytes: u64 },
    Jobs { jobs: Vec<Job> },
    Errors { errors: Vec<(i64, String)> },
    Ok,
    Error { message: String },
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
    let lock = File::options()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join("daemon.lock"))?;
    // SAFETY: lock owns this descriptor until after the socket is removed.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let e = io::Error::last_os_error();
        if e.kind() == ErrorKind::WouldBlock {
            return Err(invalid("another queue runner or daemon is already running"));
        }
        return Err(e.into());
    }

    Ok(lock)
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

async fn handle(
    mut stream: UnixStream,
    manager: &DownloadManager,
    limit: usize,
) -> Option<UnixStream> {
    let request = read_frame(&mut stream, MAX_REQUEST)
        .await
        .ok()
        .and_then(|data| serde_json::from_slice::<Request>(&data).ok());
    let reply = match request {
        Some(Request::Stop) => return Some(stream),
        Some(Request::Status) => Reply::Status {
            pid: std::process::id(),
            jobs: limit,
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
    limit: usize,
    stopping: &mut Option<UnixStream>,
) -> Result<()> {
    let mut clients = FuturesUnordered::new();
    loop {
        tokio::select! {
            accepted = listener.accept(), if clients.len() < 32 => {
                let (stream, _) = accepted?;
                if stream.peer_cred().is_ok_and(|cred| cred.uid() == uid()) {
                    clients.push(timeout(Duration::from_secs(6), handle(stream, manager, limit)));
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
        .run_until(
            limit,
            serve(&endpoint.listener, &manager, limit, &mut stopping),
        )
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
        if stream.peer_cred()?.uid() != uid() {
            return Err(invalid("unexpected daemon owner"));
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

pub async fn start(dir: &Path, limit: usize) -> Result<()> {
    if call(dir, &Request::Status).await?.is_some() {
        return Err(invalid("daemon already running"));
    }
    // Initialize and validate the state directory while errors are still visible.
    prepare_dir(dir)?;
    drop(queue_lock(dir)?);
    drop(DownloadManager::open(dir)?);
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["daemon", "--jobs", &limit.to_string()])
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
    let mut child = command.spawn()?;
    for _ in 0..150 {
        if let Some(status) = child.try_wait()? {
            return Err(io::Error::other(format!(
                "daemon exited with {status}. Run linuxidm daemon for diagnostics"
            ))
            .into());
        }
        if let Some(Reply::Status { pid, jobs }) = call(dir, &Request::Status).await? {
            if pid == child.id() {
                println!("Daemon started (PID {pid}, up to {jobs} active jobs)");
                return Ok(());
            }
            return Err(invalid("another daemon already running"));
        }
        sleep(Duration::from_millis(40)).await;
    }
    Err(io::Error::other("daemon did not become ready. Check linuxidm status").into())
}
