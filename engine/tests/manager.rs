use linuxidm::{DownloadManager, Status};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static ID: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "linuxidm-manager-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn cli(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_linuxidm"));
        cmd.current_dir(&self.0)
            .env("XDG_STATE_HOME", &self.0)
            .env("NO_PROXY", "*")
            .env("no_proxy", "*");
        cmd
    }

    fn run(&self, args: &[&str]) -> String {
        let Output {
            status,
            stdout,
            stderr,
        } = self.cli().args(args).output().unwrap();
        assert!(
            status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&stderr)
        );
        String::from_utf8(stdout).unwrap()
    }

    fn manager(&self) -> DownloadManager {
        DownloadManager::open(&self.0.join("linuxidm")).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn accept(listener: &TcpListener) -> (TcpStream, String) {
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let headers = BufReader::new(&stream)
                    .lines()
                    .map(|l| l.unwrap())
                    .take_while(|l| !l.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                return (stream, headers);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10))
            }
            Err(e) => panic!("expected request: {e}"),
        }
    }
}

#[test]
fn queue_survives_reopen_and_drains_in_priority_order_after_failure() {
    let f = Fixture::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    f.run(&["add", &format!("{url}/ok"), "saved"]);
    f.run(&["add", &format!("{url}/missing"), "--priority", "10"]);
    f.run(&["add", &format!("{url}/skip")]);
    f.run(&["pause", "3"]);
    assert!(!f.run(&["queue"]).contains("skip"));
    assert!(
        !f.cli()
            .args(["add", &url, "saved"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let mut worker = f.cli().args(["run", "--jobs", "1"]).spawn().unwrap();
    let (mut conn, request) = accept(&listener);
    assert!(request.starts_with("GET /missing "));
    conn.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
        .unwrap();
    drop(conn);
    let (mut conn, request) = accept(&listener);
    assert!(request.starts_with("GET /ok "));
    conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
        .unwrap();
    assert!(!worker.wait().unwrap().success());
    assert_eq!(fs::read(f.0.join("saved")).unwrap(), b"ok");
    assert!(f.run(&["errors", "2"]).contains("404"));
    f.run(&["cancel", "3"]);
    assert!(
        !f.cli()
            .args(["resume", "3"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let history = f.run(&["history"]);
    for status in ["Failed", "Cancelled", "Completed"] {
        assert!(history.contains(status));
    }
    let jobs = f.manager().jobs().unwrap();
    assert_eq!(jobs[1].bytes, 2);
    assert_eq!(jobs[1].size, Some(2));
    assert!(jobs[1].finished_at.is_some());
}

#[test]
fn two_jobs_can_be_controlled_independently_across_processes() {
    let f = Fixture::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    for name in ["one", "two"] {
        f.run(&["add", &format!("{url}/{name}")]);
    }
    let mut worker = f.cli().args(["run", "--jobs", "2"]).spawn().unwrap();
    let mut sockets = Vec::new();
    for _ in 0..2 {
        let (mut stream, _) = accept(&listener);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nETag: \"v1\"\r\n\r\nhe")
            .unwrap();
        sockets.push(stream);
    }
    let db = f.manager();
    let start = Instant::now();
    while !db
        .jobs()
        .unwrap()
        .iter()
        .all(|j| j.status == Status::Running && j.bytes == 2)
    {
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(25));
    }
    f.run(&["pause", "1"]);
    f.run(&["cancel", "2"]);
    assert!(worker.wait().unwrap().success());
    let jobs = db.jobs().unwrap();
    assert_eq!(jobs[0].status, Status::Paused);
    assert_eq!(jobs[1].status, Status::Cancelled);
    assert_eq!(fs::read(f.0.join("one.part")).unwrap(), b"he");
    let mut resumed = f.cli().args(["resume", "1"]).spawn().unwrap();
    let (mut conn, request) = accept(&listener);
    assert!(request.to_lowercase().contains("range: bytes=2-"));
    conn.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 2-4/5\r\nContent-Length: 3\r\nETag: \"v1\"\r\n\r\nllo").unwrap();
    assert!(resumed.wait().unwrap().success());
    assert_eq!(fs::read(f.0.join("one")).unwrap(), b"hello");
    assert_eq!(db.jobs().unwrap()[0].status, Status::Completed);
}

#[test]
fn a_crashed_worker_is_recovered_without_stealing_live_jobs() {
    let f = Fixture::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    f.run(&[
        "add",
        &format!("http://{}/crash", listener.local_addr().unwrap()),
    ]);
    let mut child = f.cli().arg("run").spawn().unwrap();
    let (_socket, _) = accept(&listener);
    assert!(f.run(&["list"]).contains("Running"));
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(f.run(&["list"]).contains("Paused"));
    let mut retry = f.cli().args(["resume", "1"]).spawn().unwrap();
    let (mut stream, _) = accept(&listener);
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
        .unwrap();
    assert!(retry.wait().unwrap().success());
    assert_eq!(fs::read(f.0.join("crash")).unwrap(), b"ok");
}

#[test]
fn direct_retry_keeps_id_and_errors_but_drops_finished_url_secrets() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/data?signature=secret",
        listener.local_addr().unwrap()
    );
    for status in ["404 Not Found", "200 OK"] {
        let mut child = f.cli().arg(&url).spawn().unwrap();
        let (mut socket, _) = accept(&listener);
        write!(socket, "HTTP/1.1 {status}\r\nContent-Length: 2\r\n\r\nok").unwrap();
        assert_eq!(child.wait().unwrap().success(), status == "200 OK");
    }
    let manager = f.manager();
    let jobs = manager.jobs().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].status, Status::Completed);
    assert!(!jobs[0].source.contains("secret"));
    assert_eq!(manager.errors(jobs[0].id).unwrap().len(), 1);
    let path = f.0.join("linuxidm/downloads.sqlite3");
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
    let db = rusqlite::Connection::open(path).unwrap();
    let url: Option<String> = db
        .query_row("SELECT url FROM jobs", [], |r| r.get(0))
        .unwrap();
    assert!(url.is_none());
}

fn seed_refresh(f: &Fixture, segmented: bool) {
    use ring::digest::{SHA256, digest};
    use std::os::unix::fs::MetadataExt;
    let hash = |bytes: &[u8]| digest(&SHA256, bytes).as_ref().to_vec();
    let old = "https://example.org/expired";
    let id = f
        .manager()
        .enqueue(old, &f.0.join("file"), if segmented { 2 } else { 1 }, 0)
        .unwrap();
    f.manager().pause(id).unwrap();
    let part = f.0.join("file.part");
    let mut segments = vec![];
    if segmented {
        fs::write(&part, b"ab\0\0\0fgh").unwrap();
        for prefix in [b"ab".as_slice(), b"fgh".as_slice()] {
            segments.push(serde_json::json!({"written":prefix.len(),"hash":hash(prefix)}));
        }
    } else {
        fs::write(&part, b"ab").unwrap();
    }
    let meta = serde_json::json!({
        "source":hash(old.as_bytes()),"target":hash(old.as_bytes()),"etag":"\"old\"",
        "size":10,"inode":part.metadata().unwrap().ino(),"segments":segments
    });
    fs::write(f.0.join("file.part.json"), meta.to_string()).unwrap();
}

fn reply_range(listener: &TcpListener, requested: &str, span: &str, body: &str, checking: bool) {
    let (mut stream, headers) = accept(listener);
    let headers = headers.to_lowercase();
    assert!(
        headers.contains(&format!("range: bytes={requested}")),
        "{headers}"
    );
    if checking {
        assert!(headers.contains("if-match: \"new\""));
    }
    write!(stream,"HTTP/1.1 206 Partial Content\r\nETag: \"new\"\r\nContent-Range: bytes {span}/10\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
}

#[test]
fn refresh_verifies_all_saved_ranges_then_resumes_same_job() {
    for (segmented, split) in [(false, false), (true, false), (true, true)] {
        let f = Fixture::new();
        seed_refresh(&f, segmented);
        if split {
            // The middle piece is unwritten. Refresh must still locate the
            // last saved prefix at byte 5 instead of using equal thirds.
            let path = f.0.join("file.part.json");
            let mut meta: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            let map = meta["segments"].as_array_mut().unwrap();
            map[0]["end"] = 2.into();
            map[1]["end"] = 10.into();
            map.insert(1, serde_json::json!({"end":5,"written":0,"hash":[]}));
            fs::write(path, meta.to_string()).unwrap();
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/fresh?token=private",
            listener.local_addr().unwrap()
        );
        let mut child = f.cli().args(["refresh", "1", &url]).spawn().unwrap();
        reply_range(&listener, "0-0", "0-0", "a", false);
        reply_range(&listener, "0-1", "0-1", "ab", true);
        if segmented {
            reply_range(&listener, "5-7", "5-7", "fgh", true);
            reply_range(&listener, "0-0", "0-0", "a", false);
            let mut requests = Vec::new();
            for _ in 0..2 {
                let (mut socket, headers) = accept(&listener);
                let headers = headers.to_lowercase();
                assert!(headers.contains("if-range: \"new\""));
                let (range, body) = if headers.contains("range: bytes=2-4") {
                    ("2-4", "cde")
                } else {
                    assert!(headers.contains("range: bytes=8-9"));
                    ("8-9", "ij")
                };
                requests.push(range);
                write!(socket,"HTTP/1.1 206 Partial Content\r\nETag: \"new\"\r\nContent-Range: bytes {range}/10\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
            }
            assert_ne!(requests[0], requests[1]);
        } else {
            reply_range(&listener, "2-", "2-9", "cdefghij", false);
        }
        assert!(child.wait().unwrap().success());
        assert_eq!(fs::read(f.0.join("file")).unwrap(), b"abcdefghij");
        let jobs = f.manager().jobs().unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].status, Status::Completed);
        assert_eq!(jobs[0].bytes, 10);
        assert!(jobs[0].source.ends_with("/fresh"));
        assert!(!f.0.join("file.part.json").exists());
    }
}

#[test]
fn rejected_replacement_preserves_old_job_and_partial_files() {
    let f = Fixture::new();
    seed_refresh(&f, true);
    let part = f.0.join("file.part");
    let sidecar = f.0.join("file.part.json");
    let original = fs::read(&sidecar).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/bad", listener.local_addr().unwrap());
    for reason in ["forbidden", "no-range", "wrong-length", "wrong-bytes"] {
        let mut child = f.cli().args(["refresh", "1", &url]).spawn().unwrap();
        if reason == "wrong-bytes" {
            reply_range(&listener, "0-0", "0-0", "a", false);
            reply_range(&listener, "0-1", "0-1", "ab", true);
            reply_range(&listener, "5-7", "5-7", "fgX", true);
        } else {
            let (mut socket, _) = accept(&listener);
            let response = match reason {
                "forbidden" => "403 Forbidden",
                "no-range" => "200 OK",
                _ => "206 Partial Content\r\nETag: \"new\"\r\nContent-Range: bytes 0-0/11",
            };
            write!(socket, "HTTP/1.1 {response}\r\nContent-Length: 1\r\n\r\na").unwrap();
        }
        assert!(!child.wait().unwrap().success());
        assert_eq!(fs::read(&part).unwrap(), b"ab\0\0\0fgh");
        assert_eq!(fs::read(&sidecar).unwrap(), original);
        let job = &f.manager().jobs().unwrap()[0];
        assert_eq!(job.source, "https://example.org/expired");
        assert_eq!(job.status, Status::Paused);
    }
}

#[test]
fn full_response_after_verification_cannot_truncate_saved_data() {
    let f = Fixture::new();
    seed_refresh(&f, false);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/changed", listener.local_addr().unwrap());
    let mut child = f.cli().args(["refresh", "1", &url]).spawn().unwrap();
    reply_range(&listener, "0-0", "0-0", "a", false);
    reply_range(&listener, "0-1", "0-1", "ab", true);
    let (mut stream, _) = accept(&listener);
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nbad")
        .unwrap();
    assert!(!child.wait().unwrap().success());
    assert!(!f.0.join("file").exists());
    assert_eq!(fs::read(f.0.join("file.part")).unwrap(), b"ab");
    assert_eq!(f.manager().jobs().unwrap()[0].status, Status::Failed);
}

#[path = "manager/daemon.rs"]
mod daemon;
#[path = "manager/management.rs"]
mod management;

#[test]
fn video_preflight_can_pause_and_never_publishes_a_protected_manifest() {
    let f = Fixture::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/demo.m3u8?secret=123",
        listener.local_addr().unwrap()
    );
    let db = f.manager();
    let id = db
        .enqueue_video(&f.0, &url, "demo.mkv", 360, 0, false)
        .unwrap();
    let mut worker = f.cli().arg("run").spawn().unwrap();
    let (stalled, _) = accept(&listener);
    db.pause(id).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while worker.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "pause blocked on the server");
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(stalled);
    let job = &db.jobs().unwrap()[0];
    assert_eq!(job.status, Status::Paused);
    assert_eq!(job.bytes, 0);
    db.requeue(id).unwrap();
    let mut worker = f.cli().arg("run").spawn().unwrap();
    let (mut socket, request) = accept(&listener);
    assert!(request.contains("/demo.m3u8?secret=123"));
    let body = "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128\n#EXT-X-ENDLIST\n";
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    worker.wait().unwrap();
    let job = &db.jobs().unwrap()[0];
    assert_eq!(job.status, Status::Failed);
    assert!(job.error.as_ref().unwrap().contains("unprotected"));
    assert!(!job.output.exists());
    assert!(!format!("{:?}", db.errors(id).unwrap()).contains("secret"));
}
