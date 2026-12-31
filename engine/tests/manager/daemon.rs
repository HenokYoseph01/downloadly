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
    f.run(&["cancel", "1"]);
    wait_until(|| f.run(&["history"]).contains("Cancelled"));
}
