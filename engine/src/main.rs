mod progress;

use std::env;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use linuxidm::{DownloadManager, MAX_CONNECTIONS, ManagerError, Result, Status};

const HELP: &str = "Usage:
  linuxidm URL [OUTPUT] [--connections 1-16]
  linuxidm add URL [OUTPUT] [--connections 1-16] [--priority NUMBER]
  linuxidm run [--jobs 1-16]
  linuxidm list | queue | history
  linuxidm refresh ID NEW_URL
  linuxidm pause ID | resume ID | cancel ID | errors ID";

fn state_dir() -> Result<PathBuf> {
    let base = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .ok_or_else(|| ManagerError::Invalid("set HOME or XDG_STATE_HOME".into()))?;
    Ok(base.join("linuxidm"))
}

fn parse_args(
    args: impl IntoIterator<Item = std::ffi::OsString>,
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
    let count = count.unwrap_or(1);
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
    linuxidm::install_interrupt_handler()?;
    let manager = DownloadManager::open(&state_dir()?)?;
    match command.as_str() {
        "list" | "queue" | "history" => {
            if args.len() != 1 {
                return Err(usage());
            }
            println!("ID   STATUS       PRIORITY   PROGRESS   BYTES / TOTAL              OUTPUT");
            for job in manager.jobs()? {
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
                let err = job.error.map(|s| format!(" ({s})")).unwrap_or_default();
                println!(
                    "{:<4} {:<12} {:<10} {:<10} {:<26} {}{}",
                    job.id,
                    status,
                    job.priority,
                    percentage,
                    format!("{} / {size}", job.bytes),
                    job.output.display(),
                    err
                );
            }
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
            let bytes = manager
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
            match command.as_str() {
                "errors" => {
                    for (time, message) in manager.errors(id)? {
                        println!("{time} {message}");
                    }
                }
                "pause" => {
                    manager.pause(id)?;
                    println!("Pause requested for job {id}");
                }
                "cancel" => {
                    manager.cancel(id)?;
                    println!("Cancellation requested for job {id}");
                }
                _ => {
                    let mut progress = progress::Progress::new();
                    let bytes = manager
                        .resume(id, |b, s, o, f| progress.update(b, s, o, f))
                        .await?;
                    drop(progress);
                    println!("Job {id} saved {bytes} bytes");
                }
            }
        }
        "run" => {
            let limit = match &args[..] {
                [_] => 2,
                [_, flag, n] if flag == "--jobs" => {
                    n.to_str().and_then(|s| s.parse().ok()).ok_or_else(usage)?
                }
                _ => return Err(usage()),
            };
            if std::io::IsTerminal::is_terminal(&std::io::stderr()) {
                eprintln!(
                    "Running the queue. Use linuxidm list in another terminal to view progress."
                );
            }
            let report = manager.run_queue(limit).await?;
            println!(
                "{} completed, {} stopped, {} failed",
                report.completed, report.stopped, report.failed
            );
            if report.failed > 0 {
                return Err(
                    std::io::Error::other("See linuxidm history for failed transfers").into(),
                );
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
            let (args, connections) = parse_args(args).ok_or_else(usage)?;
            let url = args[0].to_str().ok_or_else(usage)?;
            let output = args
                .get(1)
                .map(Path::new)
                .unwrap_or_else(|| Path::new(default_name(url)));
            if command == "add" {
                let id = manager.enqueue(url, output, connections, priority)?;
                println!("Queued job {id} for {}", output.display());
            } else {
                let mut progress = progress::Progress::new();
                let result = manager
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
    let parse = |args: &str| parse_args(args.split_whitespace().map(Into::into)).map(|(_, n)| n);
    assert_eq!(parse("url"), Some(1));
    assert_eq!(parse("url file --connections 8"), Some(8));
    assert_eq!(parse("--connections 2 url"), Some(2));
    for invalid in ["0", "17", "abc", "-1", ""] {
        assert_eq!(parse(&format!("url --connections {invalid}")), None);
    }
}
