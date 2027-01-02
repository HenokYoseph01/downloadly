use super::*;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::process::Stdio;

struct Service<'a>(&'a Fixture);

impl Drop for Service<'_> {
    fn drop(&mut self) {
        let _ = self.0.cli().arg("stop").output();
    }
}

fn wait_until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(6);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for daemon");
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn detached_service_accepts_later_work_and_resumes_in_background() {
    let f = Fixture::new();
    let _service = Service(&f);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    assert!(f.run(&["status"]).contains("not running"));
    assert!(f.run(&["start", "--jobs", "1"]).contains("started"));
    assert!(f.run(&["status"]).contains("up to 1"));
    for cmd in ["start", "run", "daemon"] {
        assert!(!f.cli().arg(cmd).output().unwrap().status.success());
    }
    let socket = f.0.join("linuxidm/control.sock");
    assert_eq!(
        socket.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    // An unresponsive client must not hold up other clients or downloads.
    let _idle = UnixStream::connect(&socket).unwrap();
    let mut bad = UnixStream::connect(&socket).unwrap();
    bad.write_all(b"{bad}\n").unwrap();
    let reply = BufReader::new(bad).lines().next().unwrap().unwrap();
    assert!(reply.contains("invalid daemon request"));

    f.run(&["add", &format!("{url}/one?token=private"), "download"]);
    let (mut stream, _) = accept(&listener);
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nETag: \"v1\"\r\n\r\nhe")
        .unwrap();
    let db = f.manager();
    wait_until(|| db.jobs().unwrap()[0].bytes == 2);
    assert!(f.run(&["list"]).contains("40.0%"));
    let mut watch = f.cli().arg("watch").stdout(Stdio::piped()).spawn().unwrap();
    let mut lines = BufReader::new(watch.stdout.take().unwrap()).lines();
    let progress = lines.next().unwrap().unwrap();
    // SAFETY: watch is our still-unreaped child. Ctrl+C must only stop the viewer.
    assert_eq!(unsafe { libc::kill(watch.id() as i32, libc::SIGINT) }, 0);
    watch.wait().unwrap();
    assert!(progress.contains("40.0%") && progress.contains("MiB/s") && progress.contains("ETA"));
    f.run(&["add", &format!("{url}/two")]);
    f.run(&["add", &format!("{url}/three"), "--priority", "5"]);
    assert!(f.run(&["queue"]).contains("two"));
    f.run(&["pause", "1"]);
    let (mut next, request) = accept(&listener);
    assert!(request.starts_with("GET /three "));
    assert_eq!(fs::read(f.0.join("download.part")).unwrap(), b"he");
    f.run(&["cancel", "2"]);
    assert!(f.run(&["resume", "1"]).contains("Queued"));
    assert!(f.run(&["queue"]).contains("download"));
    next.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
        .unwrap();
    let (mut resumed, request) = accept(&listener);
    assert!(request.to_lowercase().contains("range: bytes=2-"));
    resumed.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 2-4/5\r\nContent-Length: 3\r\nETag: \"v1\"\r\n\r\nllo").unwrap();
    wait_until(|| f.run(&["history"]).contains("Completed"));
    assert_eq!(fs::read(f.0.join("download")).unwrap(), b"hello");
    assert!(f.run(&["history"]).contains("Cancelled"));
    assert!(f.run(&["errors", "3"]).contains("404"));
    assert!(f.run(&["stop"]).contains("stopped"));
    assert!(!socket.exists());
}

#[test]
fn shutdown_flushes_active_jobs_and_leaves_pending_work_queued() {
    let f = Fixture::new();
    let _service = Service(&f);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    for name in ["first", "second"] {
        f.run(&["add", &format!("{url}/{name}")]);
    }
    f.run(&["start", "--jobs", "1"]);
    let (mut stream, _) = accept(&listener);
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nETag: \"v1\"\r\n\r\nhe")
        .unwrap();
    let db = f.manager();
    wait_until(|| db.jobs().unwrap()[0].bytes == 2);
    f.run(&["stop"]);
    assert_eq!(db.jobs().unwrap()[0].status, Status::Paused);
    assert_eq!(db.jobs().unwrap()[1].status, Status::Queued);
    assert_eq!(fs::read(f.0.join("first.part")).unwrap(), b"he");
    let mut worker = f.cli().arg("daemon").spawn().unwrap();
    let (_next, request) = accept(&listener);
    assert!(request.starts_with("GET /second "));
    // SAFETY: the process is our still-unreaped child.
    assert_eq!(unsafe { libc::kill(worker.id() as i32, libc::SIGTERM) }, 0);
    wait_until(|| worker.try_wait().unwrap().is_some());
    assert!(worker.wait().unwrap().success());
    assert_eq!(db.jobs().unwrap()[1].status, Status::Paused);
    assert!(!f.0.join("linuxidm/control.sock").exists());
}

#[test]
fn restart_recovers_stale_socket_and_refuses_unrelated_files() {
    let f = Fixture::new();
    let _service = Service(&f);
    let socket = f.0.join("linuxidm/control.sock");
    let mut worker = f.cli().arg("daemon").spawn().unwrap();
    wait_until(|| f.run(&["status"]).contains("Daemon running"));
    worker.kill().unwrap();
    worker.wait().unwrap();
    assert!(socket.exists());
    f.run(&["start"]);
    assert!(f.run(&["status"]).contains("Daemon running"));
    f.run(&["stop"]);
    fs::write(&socket, "keep me").unwrap();
    assert!(!f.cli().arg("daemon").output().unwrap().status.success());
    assert_eq!(fs::read_to_string(&socket).unwrap(), "keep me");
}

#[test]
fn fills_spare_slot_while_first_transfer_is_stalled() {
    let f = Fixture::new();
    let _service = Service(&f);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    f.run(&["start"]);
    f.run(&["add", &format!("{url}/first?sig=sensitive")]);
    let (_first, _) = accept(&listener);
    f.run(&["add", &format!("{url}/second")]);
    let (mut second, headers) = accept(&listener);
    assert!(headers.starts_with("GET /second "));
    second
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
        .unwrap();
    wait_until(|| f.run(&["history"]).contains("Completed"));
    let mut client = UnixStream::connect(f.0.join("linuxidm/control.sock")).unwrap();
    client.write_all(b"{\"cmd\":\"list\"}\n").unwrap();
    let line = BufReader::new(client).lines().next().unwrap().unwrap();
    assert!(!line.contains("sensitive"));
    let data: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(data["jobs"][0]["status"], "Running");
    assert_eq!(data["jobs"][1]["status"], "Completed");
    assert_eq!(data["jobs"][0]["active_connections"], 1);
    assert!(data["jobs"][1].get("active_connections").is_none());
    f.run(&["cancel", "1"]);
    wait_until(|| f.run(&["history"]).contains("Cancelled"));
}

#[test]
fn live_preferences_limit_downloads_and_keep_active_time_across_restart() {
    let f = Fixture::new();
    let _service = Service(&f);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    f.run(&["start"]);
    let configure = |jobs| {
        let mut socket = UnixStream::connect(f.0.join("linuxidm/control.sock")).unwrap();
        let request = serde_json::json!({"cmd":"configure","preferences":{"jobs":jobs,"connections":3,"speed_kbps":100}});
        writeln!(socket, "{request}").unwrap();
        BufReader::new(socket).lines().next().unwrap().unwrap()
    };
    assert!(configure(1).contains("\"ok\""));
    assert!(configure(0).contains("\"error\""));
    assert!(f.run(&["status"]).contains("up to 1"));
    f.run(&["add", &format!("{url}/one"), "--connections", "1"]);
    f.run(&["add", &format!("{url}/two")]);
    let (mut first, _) = accept(&listener);
    first
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100000\r\nETag: \"v1\"\r\n\r\n")
        .unwrap();
    first.write_all(&[1; 50_000]).unwrap();
    let db = f.manager();
    wait_until(|| db.jobs().unwrap()[0].bytes == 50_000);
    assert_eq!(db.jobs().unwrap()[1].status, Status::Queued);
    assert_eq!(db.jobs().unwrap()[1].connections, 3);
    assert!(configure(2).contains("\"ok\""));
    let (_stream, req) = accept(&listener);
    assert!(req.contains("/two"));
    f.run(&["stop"]);
    let before = db.jobs().unwrap()[0].elapsed_ms.unwrap();
    assert!(before >= 480, "speed limit ignored, {before} ms");
    std::thread::sleep(Duration::from_millis(300));
    f.run(&["start"]);
    assert_eq!(db.jobs().unwrap()[0].elapsed_ms, Some(before));
    let resumed = Instant::now();
    f.run(&["resume", "1"]);
    let (mut second, headers) = accept(&listener);
    assert!(headers.to_ascii_lowercase().contains("range: bytes=50000-"));
    second.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 50000-99999/100000\r\nContent-Length: 50000\r\nETag: \"v1\"\r\n\r\n").unwrap();
    second.write_all(&[2; 50_000]).unwrap();
    wait_until(|| db.jobs().unwrap()[0].status == Status::Completed);
    let total = f.manager().jobs().unwrap()[0].elapsed_ms.unwrap();
    assert!(total >= before + 480);
    assert!(total <= before + resumed.elapsed().as_millis() as u64 + 1);
    assert_eq!(db.preferences().unwrap().connections, 3);
    assert!(f.run(&["history"]).contains("ACTIVE TIME"));
}

#[test]
fn legacy_history_has_unknown_duration_and_remains_readable() {
    let f = Fixture::new();
    f.run(&["add", "https://example.org/archive"]);
    let db = rusqlite::Connection::open(f.0.join("linuxidm/downloads.sqlite3")).unwrap();
    db.execute_batch(
        "ALTER TABLE jobs DROP COLUMN elapsed_ms; DROP TABLE preferences;
        UPDATE jobs SET status='completed', created_at=10, finished_at=110, bytes=42;",
    )
    .unwrap();
    drop(db);
    let manager = f.manager();
    let job = &manager.jobs().unwrap()[0];
    assert_eq!(job.bytes, 42);
    assert_eq!(job.elapsed_ms, None);
    assert_eq!(
        manager.preferences().unwrap(),
        linuxidm::Preferences::default()
    );
}

#[test]
fn color_themes_round_trip_and_older_settings_default_to_mint() {
    use linuxidm::{Accent, Preferences};
    let f = Fixture::new();
    let mut prefs: Preferences = serde_json::from_str(r#"{"light":true,"jobs":3}"#).unwrap();
    assert_eq!(prefs.accent, Accent::Mint);
    let old: Preferences = serde_json::from_str(r#"{"accent":"rose"}"#).unwrap();
    assert_eq!(old.accent, Accent::Rose);
    assert!(serde_json::from_str::<Preferences>(r#"{"accent":"unknown"}"#).is_err());
    for key in ["color_theme", "accent"] {
        let old: Preferences = serde_json::from_value(serde_json::json!({key:"crimson"})).unwrap();
        assert_eq!(old.accent, Accent::Wine);
        assert_eq!(serde_json::to_value(old).unwrap()["color_theme"], "wine");
    }
    for color in [
        "mint", "ocean", "iris", "rose", "wine", "amber", "lime", "tropical", "teal", "vintage",
    ] {
        prefs.accent = serde_json::from_value(serde_json::json!(color)).unwrap();
        let encoded = serde_json::to_value(&prefs).unwrap();
        assert_eq!(encoded["color_theme"], color);
        assert!(encoded.get("accent").is_none());
        for light in [false, true] {
            prefs.light = light;
            f.manager().save_preferences(&prefs).unwrap();
            assert_eq!(f.manager().preferences().unwrap(), prefs);
        }
    }
}

#[tokio::test]
async fn upgrade_ignores_a_stopped_or_compatible_service() {
    use linuxidm::daemon::{Reply, Request, call, upgrade};
    let f = Fixture::new();
    let _service = Service(&f);
    let dir = f.0.join("linuxidm");
    f.run(&["start"]);
    let Some(Reply::Status { pid, .. }) = call(&dir, &Request::Status).await.unwrap() else {
        panic!("missing service");
    };
    upgrade(&dir, std::process::id()).await.unwrap();
    upgrade(&dir, pid).await.unwrap();
    assert!(matches!(call(&dir, &Request::Status).await.unwrap(),
        Some(Reply::Status {pid: current, ..}) if current == pid));
    f.run(&["stop"]);
    upgrade(&dir, pid).await.unwrap();
    assert!(!dir.join("control.sock").exists());
}

#[tokio::test]
async fn upgrade_waits_for_idle_and_loads_preferences_saved_while_waiting() {
    use linuxidm::daemon::{Reply, Request, call, upgrade};
    use linuxidm::{Accent, Preferences};
    use serde_json::json;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;
    use tokio::time::{sleep, timeout};

    let f = Fixture::new();
    let dir = f.0.join("linuxidm");
    let db = f.manager();
    let id = db
        .enqueue("https://example.org/file", &f.0.join("file"), 1, 0)
        .unwrap();
    let socket = dir.join("control.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let pid = std::process::id();

    // Model the old wire format and make the job idle only after the first poll.
    let legacy = async {
        let mut polls = 0;
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut line = String::new();
            BufReader::new(&mut stream)
                .read_line(&mut line)
                .await
                .unwrap();
            let response = match serde_json::from_str::<Request>(&line).unwrap() {
                Request::Status => {
                    json!({"result":"status","pid":pid,"jobs":3,"supports_youtube":true,"supports_dynamic_ranges":true,"supports_recovery":true})
                }
                Request::List => {
                    polls += 1;
                    let jobs = db.jobs().unwrap();
                    if polls == 1 {
                        db.pause(id).unwrap();
                        db.save_preferences(&Preferences {
                            jobs: 5,
                            accent: Accent::Ocean,
                            ..Preferences::default()
                        })
                        .unwrap();
                    }
                    json!({"result":"jobs","jobs":jobs})
                }
                Request::Stop => {
                    assert!(polls >= 2);
                    drop(listener);
                    fs::remove_file(&socket).unwrap();
                    stream.write_all(b"{\"result\":\"ok\"}\n").await.unwrap();
                    break;
                }
                _ => panic!("unexpected request to old service"),
            };
            stream
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        }
        while !socket.exists() {
            sleep(Duration::from_millis(10)).await;
        }
        assert!(matches!(
            call(&dir, &Request::Status).await.unwrap(),
            Some(Reply::Status {
                jobs: 5,
                supports_preferences: true,
                ..
            })
        ));
        assert_eq!(db.jobs().unwrap()[0].status, Status::Paused);
        assert!(matches!(
            call(&dir, &Request::Stop).await.unwrap(),
            Some(Reply::Ok)
        ));
    };
    timeout(Duration::from_secs(6), async {
        let (result, ()) = tokio::join!(upgrade(&dir, pid), legacy);
        result.unwrap();
    })
    .await
    .unwrap();
}

#[test]
fn retry_countdown_is_live_and_pause_and_cancel_interrupt_it() {
    let f = Fixture::new();
    let _service = Service(&f);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/file?token=secret",
        listener.local_addr().unwrap()
    );
    f.run(&["start", "--jobs", "1"]);
    for (id, action, status, connections) in [
        ("1", "pause", "Paused", "1"),
        ("2", "cancel", "Cancelled", "8"),
    ] {
        f.run(&[
            "add",
            &url,
            &format!("file{id}"),
            "--connections",
            connections,
        ]);
        let (mut stream, _) = accept(&listener);
        stream
            .write_all(
                b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 60\r\nContent-Length: 0\r\n\r\n",
            )
            .unwrap();
        wait_until(|| f.run(&["list"]).contains("HTTP 503 · retry 1/3 in "));
        let listing = f.run(&["list"]);
        assert!(!listing.contains("secret"));
        assert!(listing.contains(&format!("0/{connections}")));
        f.run(&[action, id]);
        wait_until(|| f.run(&["list"]).contains(status));
        assert!(!f.run(&["list"]).contains("retry"));
        assert!(!f.0.join(format!("file{id}")).exists());
    }
}
