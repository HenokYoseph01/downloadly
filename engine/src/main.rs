mod progress;

use linuxidm::daemon::{self, Reply, Request, state_dir};
use std::env;
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;

use linuxidm::{DownloadManager, MAX_CONNECTIONS, ManagerError, Result, Status};

const HELP: &str = "Usage:
  linuxidm URL [OUTPUT] [--connections 1-16]
  linuxidm add URL [OUTPUT] [--connections 1-16] [--priority NUMBER]
  linuxidm qualities URL
  linuxidm add-video URL HEIGHT|audio [OUTPUT]
  linuxidm start | daemon | run [--jobs 1-16]
  linuxidm status | stop | watch
  linuxidm list | queue | history
  linuxidm refresh ID NEW_URL
  linuxidm pause ID | resume ID | cancel ID | errors ID";

fn parse_args(
    args: impl IntoIterator<Item = std::ffi::OsString>,
    default_connections: usize,
) -> Option<(Vec<std::ffi::OsString>, usize)> {
    let mut args = args.into_iter();
    let mut positional = Vec::new();
    let mut count = None;
    while let Some(arg) = args.next() {
        if arg == "--" {
            positional.extend(args);
            break;
        } else if arg == "--connections" && count.is_none() {
            count = Some(args.next()?.to_str()?.parse().ok()?);
        } else if arg.as_encoded_bytes().starts_with(b"-") {
            return None;
        } else {
            positional.push(arg);
        }
    }
    let count = count.unwrap_or(default_connections);
    ((1..=MAX_CONNECTIONS).contains(&count) && (1..=2).contains(&positional.len()))
        .then_some((positional, count))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            match error {
                ManagerError::Io(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                    ExitCode::from(130)
                }
                ManagerError::Invalid(_) => ExitCode::from(2),
                _ => ExitCode::FAILURE,
            }
        }
    }
}

fn usage() -> ManagerError {
    ManagerError::Invalid(HELP.into())
}

async fn run() -> Result<()> {
    let mut args: Vec<_> = env::args_os().skip(1).collect();
    let command = args
        .first()
        .and_then(|v| v.to_str())
        .ok_or_else(usage)?
        .to_owned();
    if matches!(command.as_str(), "-h" | "--help" | "help") {
        println!("{HELP}");
        return Ok(());
    }
    let dir = state_dir()?;
    if command == "watch" {
        if args.len() != 1 {
            return Err(usage());
        }
        return watch(&dir).await;
    }
    linuxidm::install_interrupt_handler()?;
    match command.as_str() {
        "qualities" => {
            let [_, url] = &args[..] else {
                return Err(usage());
            };
            let url = url.to_str().ok_or_else(usage)?;
            for option in linuxidm::video::qualities(url).await? {
                let label = if option.height == 0 {
                    "audio".to_string()
                } else {
                    format!("{}p", option.height)
                };
                match option.bytes {
                    Some(bytes) => println!("{label}  ≈{:.2} MiB", bytes as f64 / 1048576.),
                    None => println!("{label}"),
                }
            }
        }
        "add-video" => {
            let [_, url, quality, output @ ..] = &args[..] else {
                return Err(usage());
            };
            let url = url.to_str().ok_or_else(usage)?;
            let height = match quality.to_str().ok_or_else(usage)? {
                "audio" => 0,
                value => value
                    .strip_suffix('p')
                    .unwrap_or(value)
                    .parse::<u32>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(usage)?,
            };
            let path = match output {
                [name] => env::current_dir()?.join(name),
                [] => {
                    let title = linuxidm::video::details(url).await?.title.ok_or_else(|| {
                        ManagerError::Invalid(
                            "No video title available. Supply an output filename.".into(),
                        )
                    })?;
                    let extension = if height == 0 { "mka" } else { "mkv" };
                    env::current_dir()?.join(format!("{title}.{extension}"))
                }
                _ => return Err(usage()),
            };
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(usage)?;
            let online = daemon::video_ready(&dir).await?;
            let id = DownloadManager::open(&dir)?.enqueue_video(
                path.parent().ok_or_else(usage)?,
                url,
                name,
                height,
                0,
                false,
            )?;
            println!("Queued job {id} for {}", path.display());
            if !online {
                println!("Run linuxidm start to process the queue.");
            }
        }
        "start" | "daemon" | "run" => {
            let limit: usize = match &args[..] {
                [_] => DownloadManager::open(&dir)?.job_limit(),
                [_, flag, n] if flag == "--jobs" => n
                    .to_str()
                    .and_then(|s| s.parse().ok())
                    .filter(|n| (1..=16).contains(n))
                    .ok_or_else(usage)?,
                _ => return Err(usage()),
            };
            return match command.as_str() {
                "start" => daemon::start(&dir, limit).await,
                "daemon" => daemon::run(&dir, limit).await,
                _ => run_queue(&dir, limit).await,
            };
        }
        "stop" | "status" => {
            if args.len() != 1 {
                return Err(usage());
            }
            let request = if command == "status" {
                Request::Status
            } else {
                Request::Stop
            };
            match daemon::call(&dir, &request).await? {
                Some(Reply::Status { pid, jobs, .. }) => {
                    println!("Daemon running (PID {pid}, up to {jobs} active jobs)")
                }
                Some(Reply::Ok) => println!("Daemon stopped"),
                None => println!("Daemon not running"),
                _ => return Err(unexpected()),
            }
        }
        "list" | "queue" | "history" => {
            if args.len() != 1 {
                return Err(usage());
            }
            print_jobs(&command, list(&dir).await?);
        }
        "refresh" => {
            let [_, raw_id, new_url] = &args[..] else {
                return Err(usage());
            };
            let id = raw_id
                .to_str()
                .and_then(|v| v.parse().ok())
                .ok_or_else(usage)?;
            let url = new_url.to_str().ok_or_else(usage)?;
            let mut verification = Some(progress::Progress::new());
            let mut progress = progress::Progress::new();
            let bytes = DownloadManager::open(&dir)?
                .refresh(
                    id,
                    url,
                    |checked, total| {
                        if checked == 0 {
                            eprintln!("Checking {total} saved bytes against the replacement URL.");
                        }
                        if let Some(display) = verification.as_mut() {
                            display.update(checked, Some(total), 0, checked == total);
                        }
                        if checked == total {
                            verification.take();
                        }
                    },
                    |b, s, o, f| progress.update(b, s, o, f),
                )
                .await?;
            drop(progress);
            println!("Job {id} saved {bytes} bytes");
        }
        "pause" | "cancel" | "resume" | "errors" => {
            if args.len() != 2 {
                return Err(usage());
            }
            let id = args[1]
                .to_str()
                .and_then(|s| s.parse().ok())
                .ok_or_else(usage)?;
            let request = match command.as_str() {
                "errors" => Request::Errors { id },
                "pause" => Request::Pause { id },
                "cancel" => Request::Cancel { id },
                _ => Request::Resume { id },
            };
            match dispatch(&dir, request).await? {
                Reply::Errors { errors } => {
                    for (time, message) in errors {
                        println!("{time} {message}");
                    }
                }
                Reply::Saved { id, bytes } => println!("Job {id} saved {bytes} bytes"),
                Reply::Ok if command == "pause" => println!("Pause requested for job {id}"),
                Reply::Ok if command == "cancel" => println!("Cancellation requested for job {id}"),
                Reply::Ok => println!("Queued job {id} for resume"),
                _ => return Err(unexpected()),
            }
        }
        _ => {
            let mut priority = 0;
            if command == "add" {
                args.remove(0);
                if let Some(index) = args
                    .iter()
                    .take_while(|v| *v != "--")
                    .position(|v| v == "--priority")
                {
                    priority = args
                        .get(index + 1)
                        .and_then(|v| v.to_str())
                        .and_then(|v| v.parse().ok())
                        .ok_or_else(usage)?;
                    args.drain(index..=index + 1);
                }
            }
            let defaults = DownloadManager::open(&dir)?.preferences()?;
            let (args, connections) = parse_args(args, defaults.connections).ok_or_else(usage)?;
            let url = args[0].to_str().ok_or_else(usage)?;
            let output = args
                .get(1)
                .map(Path::new)
                .unwrap_or_else(|| Path::new(default_name(url)));
            if command == "add" {
                let request = Request::Add {
                    url: url.to_owned(),
                    output: env::current_dir()?.join(output),
                    connections,
                    priority,
                };
                let Reply::Added { id } = dispatch(&dir, request).await? else {
                    return Err(unexpected());
                };
                println!("Queued job {id} for {}", output.display());
            } else {
                let mut progress = progress::Progress::new();
                let result = DownloadManager::open(&dir)?
                    .start(url, output, connections, |b, s, o, f| {
                        progress.update(b, s, o, f)
                    })
                    .await;
                drop(progress);
                match result {
                    Ok(bytes) => println!("Saved {bytes} bytes to {}", output.display()),
                    Err(ManagerError::Io(e)) => {
                        return Err(std::io::Error::new(
                            e.kind(),
                            format!("{}: {e}", output.display()),
                        )
                        .into());
                    }
                    Err(e) => return Err(e),
                }
            }
        }
    }
    Ok(())
}

fn unexpected() -> ManagerError {
    std::io::Error::other("unexpected daemon reply").into()
}

async fn dispatch(dir: &Path, request: Request) -> Result<Reply> {
    if let Some(reply) = daemon::call(dir, &request).await? {
        return Ok(reply);
    }
    let manager = DownloadManager::open(dir)?;
    if let Request::Resume { id } = request {
        let mut progress = progress::Progress::new();
        let bytes = manager
            .resume(id, |b, s, o, f| progress.update(b, s, o, f))
            .await?;
        drop(progress);
        return Ok(Reply::Saved { id, bytes });
    }
    request.execute(&manager)
}

async fn run_queue(dir: &Path, limit: usize) -> Result<()> {
    let manager = DownloadManager::open(dir)?;
    let _lock = daemon::queue_lock(dir)?;
    if std::io::stderr().is_terminal() {
        eprintln!("Running the queue. Use linuxidm watch in another terminal to view progress.");
    }
    let report = manager.run_queue(limit).await?;
    println!(
        "{} completed, {} stopped, {} failed",
        report.completed, report.stopped, report.failed
    );
    if report.failed > 0 {
        return Err(std::io::Error::other("See linuxidm history for failed transfers").into());
    }

    Ok(())
}

async fn list(dir: &Path) -> Result<Vec<linuxidm::Job>> {
    match dispatch(dir, Request::List).await? {
        Reply::Jobs { jobs } => Ok(jobs),
        _ => Err(unexpected()),
    }
}

async fn watch(dir: &Path) -> Result<()> {
    let terminal = std::io::stdout().is_terminal();
    let mut previous = std::collections::HashMap::new();
    loop {
        let jobs = list(dir).await?;
        if terminal {
            print!("\x1b[2J\x1b[H");
        }
        let now = std::time::Instant::now();
        let mut active = std::collections::HashMap::new();
        for job in &jobs {
            if job.status == Status::Running {
                let (start, offset) = previous
                    .remove(&job.id)
                    .filter(|(_, bytes)| *bytes <= job.bytes)
                    .unwrap_or((now, job.bytes));
                active.insert(job.id, (start, offset));
                println!(
                    "Job {}   {}",
                    job.id,
                    progress::line(job.bytes, job.size, offset, now - start)
                );
            }
        }
        previous = active;
        print_jobs("list", jobs);
        std::io::stdout().flush()?;
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

fn elapsed_text(ms: Option<u64>) -> String {
    match ms {
        None => "-".into(),
        Some(ms) if ms < 1000 => format!("{ms}ms"),
        Some(ms) => format!(
            "{}:{:02}:{:02}",
            ms / 3600000,
            ms / 60000 % 60,
            ms / 1000 % 60
        ),
    }
}

fn print_jobs(command: &str, jobs: Vec<linuxidm::Job>) {
    println!(
        "ID   STATUS       PRIORITY   PROGRESS   BYTES / TOTAL              ACTIVE TIME   CONNS   OUTPUT"
    );
    for job in jobs {
        if command == "history" && !job.status.is_terminal() {
            continue;
        }
        if command == "queue" && job.status != Status::Queued {
            continue;
        }
        let status = format!("{:?}", job.status);
        let size = job
            .size
            .map(|s| s.to_string())
            .unwrap_or_else(|| "?".into());
        let percentage = match job.size {
            Some(total) if total > 0 => {
                format!("{:.1}%", 100.0 * job.bytes as f64 / total as f64)
            }
            _ if job.status == Status::Completed => "100.0%".into(),
            _ => "-".into(),
        };
        let err = if let Some(wait) = job.retry {
            format!(
                " ({} · retry {}/{} in {}s)",
                wait.reason, wait.attempt, wait.limit, wait.seconds
            )
        } else {
            job.error.map(|s| format!(" ({s})")).unwrap_or_default()
        };
        let conns = job
            .active_connections
            .map_or_else(|| "-".to_owned(), |n| format!("{n}/{}", job.connections));
        println!(
            "{:<4} {:<12} {:<10} {:<10} {:<26} {:<13} {:<7} {}{}",
            job.id,
            status,
            job.priority,
            percentage,
            format!("{} / {size}", job.bytes),
            elapsed_text(job.elapsed_ms),
            conns,
            job.output.display(),
            err
        );
    }
}

fn default_name(url: &str) -> &str {
    let base = url.split(['?', '#']).next().unwrap_or_default();
    let path = base
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('/'));
    match path.and_then(|(_, path)| path.rsplit('/').next()) {
        None | Some("" | "." | "..") => "download",
        Some(name) => name,
    }
}

#[test]
fn ignores_query_strings_and_fragments() {
    assert_eq!(default_name("https://example.org/a.zip?q=/b#c"), "a.zip");
    assert_eq!(default_name("https://example.org"), "download");
    assert_eq!(default_name("https://example.org/"), "download");
}

#[test]
fn parses_connection_limit() {
    let parse = |args: &str| parse_args(args.split_whitespace().map(Into::into), 1).map(|(_, n)| n);
    assert_eq!(parse("url"), Some(1));
    assert_eq!(parse("url file --connections 8"), Some(8));
    assert_eq!(parse("--connections 2 url"), Some(2));
    for invalid in ["0", "17", "abc", "-1", ""] {
        assert_eq!(parse(&format!("url --connections {invalid}")), None);
    }
}
