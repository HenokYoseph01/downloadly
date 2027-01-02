mod management;
mod preferences;
use linuxidm::daemon::{self, Reply, Request, state_dir};
use linuxidm::{DownloadManager, Job, ManagerError, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::Mutex;
use tauri::Manager;

#[derive(Serialize)]
struct Snapshot {
    online: bool,
    #[serde(skip)]
    legacy_pid: Option<u32>,
    upgrade: Option<String>,
    limit: Option<usize>,
    directory: PathBuf,
    jobs: Vec<Job>,
}

// Reading the queue must never start a stopped service.
async fn read_jobs(dir: &Path) -> Result<Vec<Job>> {
    match daemon::call(dir, &Request::List).await? {
        Some(Reply::Jobs { jobs }) => Ok(jobs),
        None => DownloadManager::open(dir)?.jobs(),
        _ => Err(ManagerError::Invalid("Unexpected job list reply".into())),
    }
}

async fn read_snapshot(dir: &Path, directory: PathBuf) -> Result<Snapshot> {
    let (limit, legacy_pid) = match daemon::call(dir, &Request::Status).await? {
        Some(Reply::Status {
            pid,
            jobs,
            engine_revision,
            ..
        }) => (
            Some(jobs),
            (engine_revision < daemon::ENGINE_REVISION).then_some(pid),
        ),
        None => (None, None),
        _ => return Err(ManagerError::Invalid("Unexpected service status".into())),
    };
    Ok(Snapshot {
        online: limit.is_some(),
        legacy_pid,
        upgrade: None,
        limit,
        directory,
        jobs: read_jobs(dir).await?,
    })
}

// Retain the child so repeated snapshots cannot keep spawning replacements.
// The helper owns the transition, including when the window closes mid-transfer.
#[derive(Default)]
struct Handover(Mutex<Option<(u32, Child)>>);

impl Handover {
    fn check(&self, legacy_pid: Option<u32>) -> Result<Option<String>> {
        let mut child = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((pid, worker)) = child.as_mut() {
            let exit = worker.try_wait()?;
            if Some(*pid) == legacy_pid {
                if exit.is_some_and(|s| !s.success()) {
                    return Ok(Some("The service update failed. For systemd, update the installed LinuxIDM executable.".into()));
                }
                return Ok(Some("pending".into()));
            }
            if exit.is_some() {
                *child = None;
            }
        }
        if let Some(pid) = legacy_pid {
            *child = Some((pid, daemon::prepare_upgrade(pid)?));
            return Ok(Some("pending".into()));
        }
        Ok(None)
    }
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
    let mut data = read_snapshot(&dir, folder)
        .await
        .map_err(|e| e.to_string())?;
    data.upgrade = app
        .state::<Handover>()
        .check(data.legacy_pid)
        .unwrap_or_else(|e| Some(format!("Unable to schedule service update. {e}")));
    Ok(data)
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
            let limit = DownloadManager::open(dir)?.job_limit();
            daemon::start(dir, limit).await?;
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
        Request::List | Request::Status | Request::Errors { .. } | Request::Configure { .. }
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
    if let [cmd, pid] = &args[..]
        && cmd == "--upgrade-service"
    {
        linuxidm::install_interrupt_handler()?;
        let pid = pid.to_str().ok_or("Invalid service PID")?.parse()?;
        tauri::async_runtime::block_on(daemon::upgrade(&state_dir()?, pid))?;
        return Ok(());
    }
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
        .manage(Handover::default())
        .manage(preferences::CloseToTray::default())
        .setup(|app| {
            let prefs = DownloadManager::open(&state_dir()?)?.preferences()?;
            if let Err(error) = preferences::set_tray(app.handle(), prefs.tray) {
                eprintln!("Could not enable tray. {error}");
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event
                && preferences::hide_on_close(window.app_handle())
                && window.hide().is_ok()
            {
                api.prevent_close();
            }
        })
        .invoke_handler(tauri::generate_handler![
            snapshot,
            control,
            choose_folder,
            management::manage,
            management::video_qualities,
            management::copy_link,
            management::paste_links,
            preferences::settings,
            preferences::save_settings
        ])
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
