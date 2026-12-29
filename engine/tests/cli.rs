use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::thread;
use std::time::Duration;

fn run(dir: &Path, url: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_linuxidm"))
        .current_dir(dir)
        .env("NO_PROXY", "*")
        .env("no_proxy", "*")
        .arg(url)
        .output()
        .unwrap()
}

fn serve(dir: &Path, response: Vec<u8>) -> Output {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/file.txt", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let server = thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(std::time::Instant::now() < deadline, "no HTTP request");
                    thread::sleep(Duration::from_millis(10));
                }
                Err(e) => panic!("{e}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        for line in BufReader::new(&socket).lines() {
            if line.unwrap().is_empty() {
                break;
            }
        }
        socket.write_all(&response).unwrap();
    });
    let output = run(dir, &url);
    server.join().unwrap();
    output
}

#[test]
fn refuses_existing_files_before_connecting() {
    let dir = std::env::temp_dir().join(format!("linuxidm-existing-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    for name in ["file.txt", "file.txt.part"] {
        let path = dir.join(name);
        fs::write(&path, "keep me").unwrap();
        let result = run(&dir, "http://127.0.0.1:1/file.txt");
        assert!(!result.status.success());
        assert!(
            String::from_utf8_lossy(&result.stderr)
                .to_lowercase()
                .contains("exists")
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "keep me");
        fs::remove_file(path).unwrap();
    }
    fs::remove_dir(dir).unwrap();
}

#[test]
fn publishes_only_complete_http_downloads() {
    let dir = std::env::temp_dir().join(format!("linuxidm-http-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let output = dir.join("file.txt");
    let part = dir.join("file.txt.part");
    for (status, size, message) in [
        ("403 Forbidden", 5, "HTTP 403 Forbidden"),
        ("206 Partial Content", 5, "unexpected partial"),
        ("200 OK", 8, "file.txt:"),
    ] {
        let response = format!("HTTP/1.1 {status}\r\nContent-Length: {size}\r\n\r\nhello");
        let result = serve(&dir, response.into_bytes());
        assert!(!result.status.success());
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains(message), "{stderr}");
        assert!(!output.exists());
        assert!(!part.exists());
    }

    let body = vec![42; 65539];
    let mut response =
        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
    response.extend_from_slice(&body);
    let result = serve(&dir, response);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(fs::read(&output).unwrap(), body);
    assert!(!part.exists());
    fs::remove_file(&output).unwrap();

    let response =
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhe\r\n3\r\nllo\r\n0\r\n\r\n";
    let result = serve(&dir, response.to_vec());
    assert!(result.status.success(), "{result:?}");
    assert_eq!(fs::read(&output).unwrap(), b"hello");
    fs::remove_dir_all(dir).unwrap();
}
