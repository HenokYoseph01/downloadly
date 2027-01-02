use linuxidm::{BulkAction, DownloadManager, Job, ManagerError, Result, Status, daemon::state_dir};
use serde::Deserialize;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case", deny_unknown_fields)]
pub enum Management {
    Bulk {
        ids: Vec<i64>,
        action: BulkAction,
    },
    Edit {
        id: i64,
        connections: usize,
        priority: i32,
    },
    Restart {
        id: i64,
    },
    Refresh {
        id: i64,
        url: String,
    },
    Video {
        folder: PathBuf,
        url: String,
        name: String,
        height: u32,
        priority: i32,
        rename: bool,
    },
    Import {
        folder: PathBuf,
        entries: Vec<(String, String)>,
        connections: usize,
        priority: i32,
        rename: bool,
    },
    Open {
        id: i64,
    },
    Trash {
        id: i64,
        expected: String,
    },
}

fn invalid(message: &str) -> ManagerError {
    ManagerError::Invalid(message.into())
}

fn completed(jobs: &[Job], id: i64, open: bool) -> Result<&Path> {
    let job = jobs
        .iter()
        .find(|j| j.id == id && j.status == Status::Completed)
        .ok_or_else(|| invalid("Choose a completed download"))?;
    let path = &job.output;
    let meta = path
        .symlink_metadata()
        .map_err(|_| invalid("The file is missing or unavailable"))?;
    if !meta.is_file()
        || !path.is_absolute()
        || meta.len() != job.bytes
        || path.canonicalize()? != *path
        || jobs.iter().any(|j| j.output == *path && j.id > id)
        || meta
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)
            .is_ok_and(|t| {
                job.finished_at
                    .is_some_and(|end| t.as_secs() as i64 > end + 1)
            })
    {
        return Err(invalid(
            "This path has changed. Check the file in its folder.",
        ));
    }
    if open
        && (meta.permissions().mode() & 0o111 != 0
            || path
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|ext| {
                    matches!(
                        ext.to_ascii_lowercase().as_str(),
                        "desktop" | "appimage" | "sh" | "run" | "exe"
                    )
                }))
    {
        return Err(invalid(
            "Open executable files from their folder after reviewing them.",
        ));
    }
    Ok(path)
}

fn file_command(operation: &str, path: &Path) -> Result<()> {
    let result = Command::new("gio")
        .args([operation, "--"])
        .arg(path)
        .output()?;
    if !result.status.success() {
        return Err(invalid(if operation == "trash" {
            "Could not move this file to Trash. Its history was kept."
        } else {
            "Could not open this file. Check the default application."
        }));
    }
    Ok(())
}

fn perform(dir: &Path, request: Management) -> Result<String> {
    let manager = DownloadManager::open(dir)?;
    let new_download = matches!(
        request,
        Management::Import { .. } | Management::Video { .. }
    );
    let start = new_download && manager.preferences()?.auto_start;
    let mut result = match request {
        Management::Bulk { ids, action } => {
            let changed = manager.manage(&ids, action)?;
            let verb = match action {
                BulkAction::Pause => "Pause requested",
                BulkAction::Resume => "Queued",
                BulkAction::Remove => "Removed from history",
            };
            format!("{verb} · {changed}")
        }
        Management::Edit {
            id,
            connections,
            priority,
        } => {
            manager.edit(id, connections, priority)?;
            "Download settings saved".into()
        }
        Management::Restart { id } => {
            manager.restart(id)?;
            "Queued from the beginning".into()
        }
        Management::Refresh { id, url } => {
            tauri::async_runtime::block_on(manager.refresh_queued(id, &url, |_, _| {}))?;
            "Download link updated and queued".into()
        }
        Management::Video {
            folder,
            url,
            name,
            height,
            priority,
            rename,
        } => {
            tauri::async_runtime::block_on(linuxidm::daemon::video_ready(dir))?;
            let id = manager.enqueue_video(&folder, &url, &name, height, priority, rename)?;
            if height == 0 {
                format!("Audio #{id} added")
            } else {
                format!("Video #{id} added · {height}p")
            }
        }
        Management::Import {
            folder,
            entries,
            connections,
            priority,
            rename,
        } => {
            let renamed =
                manager.enqueue_batch(&folder, &entries, connections, priority, rename)?;
            let mut message = format!("Added to queue · {}", entries.len());
            if renamed > 0 {
                message.push_str(&format!(" · {renamed} renamed"));
            }
            message
        }
        Management::Open { id } => {
            file_command("open", completed(&manager.jobs()?, id, true)?)?;
            String::new()
        }
        Management::Trash { id, expected } => {
            let jobs = manager.jobs()?;
            let path = completed(&jobs, id, false)?;
            if path.to_str() != Some(&expected) {
                return Err(invalid("File path changed"));
            }
            file_command("trash", path)?;
            manager.manage(&[id], BulkAction::Remove)?;
            "Moved to Trash".into()
        }
    };
    if start
        && tauri::async_runtime::block_on(linuxidm::daemon::ensure_running(
            dir,
            manager.job_limit(),
        ))
        .is_err()
    {
        result.push_str(". Service unavailable. Use Start service to run the queue.");
    }
    Ok(result)
}

#[tauri::command]
pub async fn video_qualities(
    url: String,
) -> std::result::Result<linuxidm::video::VideoDetails, String> {
    linuxidm::video::details(&url)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn manage(request: Management) -> std::result::Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || perform(&state_dir()?, request))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

// GTK clipboard access is restricted to explicit actions on the UI thread.
#[tauri::command]
pub fn copy_link(id: i64) -> std::result::Result<(), String> {
    let url = state_dir()
        .and_then(|dir| DownloadManager::open(&dir)?.link(id))
        .map_err(|e| e.to_string())?;
    gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD).set_text(&url);
    Ok(())
}

#[tauri::command]
pub fn paste_links() -> Vec<String> {
    let Some(text) = gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD).wait_for_text() else {
        return vec![];
    };
    text.lines()
        .map(str::trim)
        .filter(|line| {
            line.split_once("://").is_some_and(|(s, _)| {
                s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https")
            }) && !line.contains(char::is_whitespace)
        })
        .take(201)
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn file_actions_require_the_current_completed_regular_file() {
        let folder = std::env::temp_dir().join(format!("linuxidm-files-{}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        let path = folder.join("sample.txt");
        fs::write(&path, b"document").unwrap();
        let mut job = Job {
            id: 1,
            output: path.clone(),
            source: "https://example.org/".into(),
            video_height: None,
            status: Status::Paused,
            connections: 1,
            active_connections: None,
            retry: None,
            priority: 0,
            bytes: 8,
            size: Some(8),
            elapsed_ms: None,
            created_at: 0,
            finished_at: None,
            error: None,
        };
        let check = |job: &Job, open| completed(std::slice::from_ref(job), 1, open).is_ok();
        assert!(!check(&job, true));
        job.status = Status::Completed;
        assert!(check(&job, true));
        assert!(check(&job, false));
        let mut newer = job.clone();
        newer.id = 2;
        assert!(completed(&[job.clone(), newer], 1, false).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!check(&job, true));
        fs::write(&path, b"new data here").unwrap();
        assert!(!check(&job, false));
        fs::rename(&path, folder.join("other")).unwrap();
        assert!(!check(&job, false));
        symlink(folder.join("other"), &path).unwrap();
        assert!(!check(&job, false));
        fs::remove_dir_all(folder).unwrap();
    }
}
