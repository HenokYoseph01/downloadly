use linuxidm::daemon::{self, Reply, Request, state_dir};
use linuxidm::{DownloadManager, Preferences};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{
    AppHandle, Manager,
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
};

#[derive(Serialize, Deserialize)]
pub struct Settings {
    preferences: Preferences,
    startup: bool,
    #[serde(skip_deserializing)]
    saved: bool,
}

fn startup_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app
        .path()
        .config_dir()
        .map_err(|e| e.to_string())?
        .join("autostart/org.linuxidm.desktop"))
}

// Keep the desktop entry confined to our own filename. No shell is involved.
const MARKER: &str = "X-LinuxIDM-Managed=true";
fn startup_enabled(path: &Path) -> io::Result<bool> {
    match fs::read_to_string(path) {
        Ok(data) => Ok(data.lines().any(|line| line == MARKER)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn set_startup(path: &Path, enabled: bool) -> io::Result<()> {
    if !enabled {
        if startup_enabled(path)? {
            fs::remove_file(path)?;
        }
        return Ok(());
    }
    if path.try_exists()? && !startup_enabled(path)? {
        return Err(io::Error::other(
            "An unmanaged LinuxIDM startup entry already exists",
        ));
    }
    let exe = std::env::current_exe()?;
    let exe = exe
        .to_str()
        .filter(|s| !s.contains(['\n', '\r']))
        .ok_or_else(|| io::Error::other("Unsupported startup path"))?;
    let mut escaped = String::new();
    for ch in exe.chars() {
        match ch {
            '%' => escaped.push_str("%%"),
            '\\' => escaped.push_str(r"\\\\"),
            '"' | '$' | '`' => {
                escaped.push_str(r"\\");
                escaped.push(ch);
            }
            _ => escaped.push(ch),
        }
    }
    fs::create_dir_all(path.parent().unwrap())?;
    let data = format!(
        "[Desktop Entry]\nType=Application\nName=LinuxIDM\nExec=\"{escaped}\"\nTerminal=false\n{MARKER}\n"
    );
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = fs::File::create_new(&tmp)?;
    use std::io::Write;
    let result = file
        .write_all(data.as_bytes())
        .and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[derive(Default)]
pub struct CloseToTray(AtomicBool);

pub fn hide_on_close(app: &AppHandle) -> bool {
    app.state::<CloseToTray>().0.load(Ordering::Relaxed)
}

pub fn set_tray(app: &AppHandle, enabled: bool) -> tauri::Result<()> {
    if let Some(tray) = app.tray_by_id("linuxidm") {
        tray.set_visible(enabled)?;
    } else if enabled {
        let show = MenuItem::with_id(app, "show", "Show LinuxIDM", true, None::<&str>)?;
        let quit = MenuItem::with_id(app, "quit", "Quit desktop app", true, None::<&str>)?;
        let menu = Menu::with_items(app, &[&show, &quit])?;
        let mut builder = TrayIconBuilder::with_id("linuxidm").menu(&menu);
        if let Some(icon) = app.default_window_icon() {
            builder = builder.icon(icon.clone());
        }
        builder
            .on_menu_event(|app, event| match event.id().as_ref() {
                "show" => {
                    if let Some(window) = app.get_webview_window("main") {
                        let _ = window.show();
                        let _ = window.unminimize();
                        let _ = window.set_focus();
                    }
                }
                "quit" => app.exit(0),
                _ => (),
            })
            .build(app)?;
    }
    app.state::<CloseToTray>()
        .0
        .store(enabled, Ordering::Relaxed);
    Ok(())
}

#[tauri::command]
pub fn settings(app: AppHandle) -> Result<Settings, String> {
    let preferences = state_dir()
        .and_then(|dir| DownloadManager::open(&dir)?.saved_preferences())
        .map_err(|e| e.to_string())?;
    let startup = startup_enabled(&startup_path(&app)?).map_err(|e| e.to_string())?;
    Ok(Settings {
        saved: preferences.is_some(),
        preferences: preferences.unwrap_or_default(),
        startup,
    })
}

async fn persist(dir: &Path, preferences: Preferences) -> linuxidm::Result<()> {
    let manager = DownloadManager::open(dir)?;
    let old = manager.preferences()?;
    let live_change = (
        old.jobs,
        old.speed_kbps,
        old.notifications,
        old.adaptive_connections,
    ) != (
        preferences.jobs,
        preferences.speed_kbps,
        preferences.notifications,
        preferences.adaptive_connections,
    );
    // Desktop-only preferences never require an IPC call. A legacy worker
    // can't accept Configure, so its successor loads the saved settings.
    if live_change
        && let Some(Reply::Status {
            supports_preferences: true,
            supports_palettes,
            ..
        }) = daemon::call(dir, &Request::Status).await?
    {
        // Older workers reject unknown colors. Send a compatible value for
        // the live update, then persist the actual selection below.
        let mut live = preferences.clone();
        if !supports_palettes {
            live.accent = linuxidm::Accent::Mint;
        }
        let request = Request::Configure { preferences: live };
        match daemon::call(dir, &request).await? {
            Some(Reply::Ok) | None => (),
            _ => {
                return Err(linuxidm::ManagerError::Invalid(
                    "Unexpected settings reply".into(),
                ));
            }
        }
    }
    if manager.preferences()? != preferences {
        manager.save_preferences(&preferences)?;
    }
    Ok(())
}

#[tauri::command]
pub async fn save_settings(app: AppHandle, value: Settings) -> Result<(), String> {
    value.preferences.validate().map_err(|e| e.to_string())?;
    let dir = state_dir().map_err(|e| e.to_string())?;
    let path = startup_path(&app)?;
    let old = settings(app.clone())?;
    let changed = old.startup != value.startup;
    let previous_tray = hide_on_close(&app);
    set_tray(&app, value.preferences.tray).map_err(|e| e.to_string())?;
    if changed && let Err(e) = set_startup(&path, value.startup) {
        let _ = set_tray(&app, previous_tray);
        return Err(format!("Could not change login startup. {e}"));
    }
    if let Err(e) = persist(&dir, value.preferences).await {
        if changed {
            let _ = set_startup(&path, old.startup);
        }
        let _ = set_tray(&app, previous_tray);
        return Err(format!("Could not apply preferences. {e}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_is_opt_in_and_never_replaces_an_unmanaged_entry() {
        let dir = std::env::temp_dir().join(format!("idm-startup-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("entry.desktop");
        assert!(!startup_enabled(&file).unwrap());
        set_startup(&file, true).unwrap();
        assert!(startup_enabled(&file).unwrap());
        assert!(fs::read_to_string(&file).unwrap().contains("Exec=\"/"));
        set_startup(&file, false).unwrap();
        assert!(!file.exists());
        fs::write(&file, "user entry").unwrap();
        assert!(set_startup(&file, true).is_err());
        set_startup(&file, false).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "user entry");
        fs::remove_dir_all(dir).unwrap();
    }
}
