use linuxidm::{DownloadManager, Preferences, Status};
use serde_json::{Value, json};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const CHROME: &str = "chrome-extension://njkgfhdgjgdkacnhmlpiookockbjnlia/";
const FIREFOX: &str = "linuxidm@linuxidm.local";

struct Profile(PathBuf);
impl Profile {
    fn new(test: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("linuxidm-browser-{}-{test}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        let profile = Self(path);
        let prefs = Preferences {
            directory: Some(profile.0.clone()),
            connections: 4,
            auto_start: false,
            ..Default::default()
        };
        profile.db().save_preferences(&prefs).unwrap();
        profile
    }

    fn db(&self) -> DownloadManager {
        DownloadManager::open(&self.0.join("linuxidm")).unwrap()
    }

    fn frame(&self, args: &[&str], len: u32, body: &[u8]) -> Value {
        let mut process = Command::new(env!("CARGO_BIN_EXE_linuxidm-browser"))
            .env("XDG_STATE_HOME", &self.0)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = process.stdin.take().unwrap();
        input.write_all(&len.to_ne_bytes()).unwrap();
        input.write_all(body).unwrap();
        drop(input);
        let output = process.wait_with_output().unwrap();
        assert!(output.status.success());
        assert_eq!(
            output.stdout.len(),
            4 + u32::from_ne_bytes(output.stdout[..4].try_into().unwrap()) as usize
        );
        serde_json::from_slice(&output.stdout[4..]).unwrap()
    }

    fn send(&self, args: &[&str], msg: Value) -> Value {
        let bytes = serde_json::to_vec(&msg).unwrap();
        self.frame(args, bytes.len() as u32, &bytes)
    }
}
impl Drop for Profile {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn manual_browser_links_appear_in_the_same_queue_without_starting_it() {
    let p = Profile::new("manual");
    let link =
        json!({"cmd":"add","url":"https://example.org/My%20file.zip?token=private#fragment"});
    assert_eq!(
        p.send(&[CHROME], json!({"cmd":"status"})),
        json!({"ok":true,"online":false,"autoStart":false})
    );
    let result = p.send(&["/tmp/host.json", FIREFOX], link.clone());
    assert_eq!(result, json!({"ok":true,"online":false,"id":1}));
    let duplicate = p.send(&[CHROME], link);
    assert_eq!(duplicate["ok"], false);
    assert!(!duplicate.to_string().contains("private"));
    let jobs = p.db().jobs().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].output, p.0.join("My file.zip"));
    assert_eq!(jobs[0].status, Status::Queued);
    assert_eq!(jobs[0].connections, 4);
    assert!(!jobs[0].source.contains("private"));
    assert!(!p.0.join("linuxidm/control.sock").exists());
}

#[test]
fn invalid_frames_origins_and_unsafe_links_cannot_enqueue_or_control_jobs() {
    let p = Profile::new("reject");
    let msg = json!({"cmd":"add","url":"https://example.org/file.zip"});
    assert_eq!(p.send(&["chrome-extension://wrong/"], msg)["ok"], false);
    assert_eq!(p.frame(&[CHROME], 65537, b"")["ok"], false);
    assert_eq!(p.frame(&[CHROME], 300, b"{}")["ok"], false);
    assert_eq!(p.frame(&[CHROME], 3, b"bad")["ok"], false);
    for msg in [
        json!({"cmd":"stop"}),
        json!({"cmd":"add","url":"https://example.org/file","output":"/tmp/file"}),
        json!({"cmd":"add","url":"https://example.org/file","automatic":true}),
    ] {
        assert_eq!(p.send(&[CHROME], msg)["ok"], false);
    }
    std::fs::write(p.0.join("existing"), "unchanged").unwrap();
    std::fs::write(p.0.join("archive.part"), "partial").unwrap();
    for link in [
        "file:///tmp/file",
        "javascript:alert(1)",
        "https://user:secret@example.org/file",
        "https://example.org/%2Fetc%2Ffile",
        "https://example.org/.profile",
        "https://example.org/abc%00.png",
        "https://example.org/abc%E2%80%AE.png",
        "https://example.org/archive",
        "https://example.org/existing",
    ] {
        let result = p.send(&[CHROME], json!({"cmd":"add","url":link}));
        assert_eq!(result["ok"], false, "{link}");
        assert!(!result.to_string().contains("secret"));
    }
    assert!(p.db().jobs().unwrap().is_empty());
    assert_eq!(
        std::fs::read_to_string(p.0.join("existing")).unwrap(),
        "unchanged"
    );
}

#[test]
fn video_jobs_keep_the_resolution_and_scrub_manifest_links() {
    let profile = Profile::new("video");
    let url = "https://example.org/sample.m3u8?private=123";
    let message = json!({"cmd":"video","url":url,"height":720});
    let result = profile.send(&[CHROME], message.clone());
    assert_eq!(result, json!({"ok":true,"online":false,"id":1}));
    assert_eq!(profile.send(&[CHROME], message)["ok"], false);
    let db = profile.db();
    let job = &db.jobs().unwrap()[0];
    assert_eq!(job.video_height, Some(720));
    assert_eq!(job.output, profile.0.join("sample-720p.mkv"));
    assert!(!serde_json::to_string(job).unwrap().contains("private"));
    assert_eq!(db.link(1).unwrap(), url);
    db.pause(1).unwrap();
    assert!(db.edit(1, 5, 0).is_err());
    db.edit(1, 1, 5).unwrap();
    db.requeue(1).unwrap();
    assert_eq!(db.jobs().unwrap()[0].video_height, Some(720));
    db.cancel(1).unwrap();
    assert_eq!(db.link(1).unwrap(), "https://example.org/sample.m3u8");
    db.manage(&[1], linuxidm::BulkAction::Remove).unwrap();
    assert!(db.jobs().unwrap().is_empty());
    for msg in [
        json!({"cmd":"video","url":url,"height":0}),
        json!({"cmd":"video","url":"https://example.org/watch","height":360}),
        json!({"cmd":"video","url":url,"height":720,"output":"a.mkv"}),
        json!({"cmd":"probe","url":"file:///tmp/file.mpd"}),
    ] {
        assert_eq!(profile.send(&[CHROME], msg)["ok"], false);
    }
}

#[test]
fn upgrades_positive_only_video_table_without_losing_queued_streams() {
    let profile = Profile::new("upgrade");
    let url = "https://example.org/hls.m3u8?token=hidden";
    let db = profile.db();
    let id = db
        .enqueue_video(&profile.0, url, "clip.mkv", 360, 0, false)
        .unwrap();
    drop(db);
    let old = rusqlite::Connection::open(profile.0.join("linuxidm/downloads.sqlite3")).unwrap();
    old.execute_batch(
        "DROP TRIGGER forget_finished_manifest;
        ALTER TABLE videos RENAME TO temp_videos;
        CREATE TABLE videos(job_id INTEGER PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
        height INTEGER NOT NULL CHECK(height > 0), manifest TEXT);
        INSERT INTO videos SELECT * FROM temp_videos;
        DROP TABLE temp_videos;",
    )
    .unwrap();
    drop(old);
    let db = profile.db();
    assert_eq!(db.link(id).unwrap(), url);
    assert_eq!(db.jobs().unwrap()[0].video_height, Some(360));
    let audio = db
        .enqueue_video(&profile.0, url, "clip.mka", 0, 0, false)
        .unwrap();
    db.cancel(audio).unwrap();
    assert!(!db.link(audio).unwrap().contains("hidden"));
    assert_eq!(db.link(id).unwrap(), url);
}

#[test]
fn youtube_queue_keeps_the_id_and_discards_tracking_parameters() {
    let profile = Profile::new("youtube");
    let url = "https://www.youtube.com/watch?v=Test_123-45&list=test&si=private";
    assert_eq!(
        profile.send(&[CHROME], json!({"cmd":"add","url":url}))["ok"],
        false
    );
    let reply = profile.send(&[CHROME], json!({"cmd":"video","url":url,"height":720}));
    assert_eq!(reply, json!({"ok":true,"online":false,"id":1}));
    let db = profile.db();
    let job = &db.jobs().unwrap()[0];
    assert_eq!(job.output, profile.0.join("youtube-Test_123-45.mkv"));
    assert_eq!(job.source, "https://youtu.be/Test_123-45");
    assert_eq!(db.link(job.id).unwrap(), job.source);
    assert_eq!(job.video_height, Some(720));
}

#[test]
fn appearance_only_exposes_saved_colors_and_works_offline() {
    let profile = Profile::new("appearance");
    let db = profile.db();
    let mut prefs = db.preferences().unwrap();
    prefs.accent = linuxidm::Accent::Crimson;
    prefs.light = true;
    db.save_preferences(&prefs).unwrap();
    assert_eq!(
        profile.send(&[CHROME], json!({"cmd":"appearance"})),
        json!({"ok":true,"accent":"crimson","light":true})
    );
    assert!(!profile.0.join("linuxidm/control.sock").exists());
}

#[test]
fn youtube_titles_stay_in_the_download_folder_and_collisions_are_numbered() {
    let profile = Profile::new("titles");
    let url = "https://youtu.be/Test_123-45";
    let msg = json!({"cmd":"video","url":url,"height":720,"title":"../Test 1.2 / demo"});
    let first = profile.send(&[CHROME], msg.clone());
    let second = profile.send(&[CHROME], msg);
    let audio = profile.send(
        &[CHROME],
        json!({"cmd":"audio","url":url,"title":"Test 1.2"}),
    );
    let jobs = profile.db().jobs().unwrap();
    for (reply, name) in [
        (first, "-Test 1.2 - demo.mkv"),
        (second, "-Test 1.2 - demo (1).mkv"),
        (audio, "Test 1.2.mka"),
    ] {
        let id = reply["id"].as_i64().unwrap();
        assert_eq!(
            jobs.iter().find(|j| j.id == id).unwrap().output,
            profile.0.join(name)
        );
    }
}
