use linuxidm::daemon::{self, Reply, Request, state_dir};
use linuxidm::{DownloadManager, Job, ManagerError, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tauri::Manager;

#[derive(Serialize)]
struct Snapshot {
    online: bool,
    limit: Option<usize>,
    directory: PathBuf,
    jobs: Vec<Job>,
}

// Opening the window must never launch a worker or start queued jobs.
async fn read_jobs(dir: &Path) -> Result<Vec<Job>> {
    match daemon::call(dir, &Request::List).await? {
        Some(Reply::Jobs { jobs }) => Ok(jobs),
        None => DownloadManager::open(dir)?.jobs(),
        _ => Err(ManagerError::Invalid("Unexpected job list reply".into())),
    }
}

async fn read_snapshot(dir: &Path, directory: PathBuf) -> Result<Snapshot> {
    let limit = match daemon::call(dir, &Request::Status).await? {
        Some(Reply::Status { jobs, .. }) => Some(jobs),
        None => None,
        _ => return Err(ManagerError::Invalid("Unexpected service status".into())),
    };
    Ok(Snapshot {
        online: limit.is_some(),
        limit,
        directory,
        jobs: read_jobs(dir).await?,
    })
}

#[tauri::command]
async fn snapshot(app: tauri::AppHandle) -> std::result::Result<Snapshot, String> {
    let dir = state_dir().map_err(|e| e.to_string())?;
    let paths = app.path();
    let folder = paths
        .download_dir()
        .ok()
        .filter(|p| p.is_dir())
        .or_else(|| paths.home_dir().ok())
        .unwrap_or_default();
    read_snapshot(&dir, folder).await.map_err(|e| e.to_string())
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Action {
    Desktop(Desktop),
    Job(Request),
}

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case", deny_unknown_fields)]
enum Desktop {
    Start,
    Folder { id: i64 },
}

async fn perform(dir: &Path, action: Action) -> Result<String> {
    let request = match action {
        Action::Desktop(Desktop::Start) => {
            daemon::start(dir, 2).await?;
            return Ok("Background service started".into());
        }
        Action::Desktop(Desktop::Folder { id }) => {
            // Only reveal the parent of an existing job. Never open a downloaded
            // executable or accept a command or arbitrary URI from the webview.
            let job = read_jobs(dir)
                .await?
                .into_iter()
                .find(|job| job.id == id)
                .ok_or_else(|| ManagerError::Invalid("Unknown download".into()))?;
            let parent = job
                .output
                .parent()
                .filter(|p| p.is_absolute() && p.is_dir())
                .ok_or_else(|| ManagerError::Invalid("Folder is unavailable".into()))?
                .to_owned();
            let status = tauri::async_runtime::spawn_blocking(move || {
                std::process::Command::new("xdg-open").arg(parent).status()
            })
            .await
            .map_err(std::io::Error::other)??;
            if !status.success() {
                return Err(ManagerError::Invalid("Could not open the folder".into()));
            }
            return Ok(String::new());
        }
        Action::Job(request) => request,
    };
    if matches!(
        request,
        Request::List | Request::Status | Request::Errors { .. }
    ) {
        return Err(ManagerError::Invalid("Unknown action".into()));
    }
    let stopping = matches!(request, Request::Stop);
    let reply = match daemon::call(dir, &request).await? {
        Some(reply) => reply,
        None if matches!(request, Request::Resume { .. } | Request::Stop) => {
            return Err(ManagerError::Invalid(
                "Start the background service first".into(),
            ));
        }
        None => request.execute(&DownloadManager::open(dir)?)?,
    };
    match reply {
        Reply::Ok if stopping => Ok("Background service stopped".into()),
        Reply::Ok => Ok(String::new()),
        Reply::Added { id } => Ok(format!("Added download #{id}")),
        _ => Err(ManagerError::Invalid("Unexpected service response".into())),
    }
}

#[tauri::command]
async fn choose_folder() -> std::result::Result<Option<String>, String> {
    let output = tauri::async_runtime::spawn_blocking(|| {
        std::process::Command::new("zenity")
            .args([
                "--file-selection",
                "--directory",
                "--title=Save downloads to",
            ])
            .output()
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|_| "Folder picker unavailable. Enter the path manually.")?;
    match output.status.code() {
        Some(0) => {
            let path = String::from_utf8(output.stdout).map_err(|_| "Invalid folder name")?;
            Ok(Some(path.trim_end_matches('\n').to_owned()))
        }
        Some(1) => Ok(None),
        _ => Err("Could not select a folder. Enter the path manually.".into()),
    }
}

#[tauri::command]
async fn control(request: Action) -> std::result::Result<String, String> {
    let dir = state_dir().map_err(|e| e.to_string())?;
    perform(&dir, request).await.map_err(|e| e.to_string())
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    // daemon::start relaunches the current executable in a separate session.
    // Handle that before initializing GTK so closing the GUI cannot stop it.
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let [cmd, flag, count] = &args[..]
        && cmd == "daemon"
        && flag == "--jobs"
    {
        linuxidm::install_interrupt_handler()?;
        let limit = count.to_str().ok_or("Invalid job count")?.parse()?;
        tauri::async_runtime::block_on(daemon::run(&state_dir()?, limit))?;
        return Ok(());
    }
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![snapshot, control, choose_folder])
        .run(tauri::generate_context!())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use linuxidm::Status;

    #[test]
    fn offline_controls_share_cli_state_and_never_start_transfers() {
        let path = std::env::temp_dir().join(format!("linuxidm-ui-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        let dir = path.join("state");
        tauri::async_runtime::block_on(async {
            let request = Request::Add {
                url: "https://example.org/album.zip?token=private".into(),
                output: path.join("album.zip"),
                connections: 4,
                priority: 5,
            };
            perform(&dir, Action::Job(request)).await.unwrap();
            let snapshot = read_snapshot(&dir, path.clone()).await.unwrap();
            assert!(!snapshot.online);
            let job = &snapshot.jobs[0];
            assert_eq!(job.status, Status::Queued);
            assert!(!job.source.contains("private"));
            let id = job.id;
            let cli = DownloadManager::open(&dir).unwrap();
            perform(&dir, Action::Job(Request::Pause { id }))
                .await
                .unwrap();
            assert_eq!(cli.jobs().unwrap()[0].status, Status::Paused);
            assert!(
                perform(&dir, Action::Job(Request::Resume { id }))
                    .await
                    .is_err()
            );
            assert_eq!(cli.jobs().unwrap()[0].status, Status::Paused);
            perform(&dir, Action::Job(Request::Cancel { id }))
                .await
                .unwrap();
            assert_eq!(cli.jobs().unwrap()[0].status, Status::Cancelled);
            assert!(!path.join("album.zip.part").exists());
        });
        std::fs::remove_dir_all(path).unwrap();
    }
}
