use super::*;
use reqwest::ResponseBuilderExt;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

const URL: &str = "https://example.org/file?secret=value";
const TAG: &str = "\"v1\"";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static ID: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "linuxidm-unit-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn output(&self) -> PathBuf {
        self.0.join("file")
    }

    async fn seed(&self) -> Partial {
        let url = Url::parse(URL).unwrap();
        let mut part = Partial::open(&url, &self.output()).unwrap();
        part.restart(&url, Some(TAG), Some(5)).unwrap();
        let mut file = part.writer().unwrap();
        file.write_all(b"he").await.unwrap();
        file.flush().await.unwrap();
        assert!(Partial::open(&url, &self.output()).is_err());
        part
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn response(status: u16) -> http::response::Builder {
    http::Response::builder()
        .status(status)
        .url(Url::parse(URL).unwrap())
}

fn ignore(_: u64, _: Option<u64>, _: u64, _: bool) {}

// Protocol tests and the fixed-concurrency benchmark request exact fan-out.
async fn download_with(
    url: &str,
    output: &Path,
    connections: usize,
    progress: impl FnMut(u64, Option<u64>, u64, bool),
    send: impl AsyncFn(RequestBuilder) -> reqwest::Result<Response>,
) -> io::Result<u64> {
    download_with_policy(
        url,
        output,
        &Connections::new(connections, false),
        progress,
        send,
    )
    .await
}

#[tokio::test]
async fn resumes_after_reopening_and_publishes_exact_bytes() {
    let f = Fixture::new();
    f.seed().await;
    assert!(
        !fs::read_to_string(f.0.join("file.part.json"))
            .unwrap()
            .contains("secret")
    );
    let result = download_with(URL, &f.output(), 1, ignore, async |builder| {
        let req = builder.build().unwrap();
        assert_eq!(req.headers()[RANGE], "bytes=2-");
        assert_eq!(req.headers()[IF_RANGE], TAG);
        Ok(response(206)
            .header(CONTENT_RANGE, "bytes 2-4/5")
            .header(ETAG, TAG)
            .body("llo")
            .unwrap()
            .into())
    })
    .await
    .unwrap();
    assert_eq!(result, 5);
    assert_eq!(fs::read(f.output()).unwrap(), b"hello");
    assert_eq!(fs::read_dir(&f.0).unwrap().count(), 1);
}

#[tokio::test]
async fn interrupted_refresh_reopens_with_the_url_committed_in_sqlite() {
    let f = Fixture::new();
    let mut part = f.seed().await;
    let old = Url::parse(URL).unwrap();
    let new = Url::parse("https://example.org/file?secret=replacement").unwrap();
    let new_tag = "\"v2\"";
    part.stage_refresh(&new, &new, new_tag.into(), 5).unwrap();
    drop(part);

    // Simulate reopening before or after the database commit, without compaction.
    for (url, tag) in [(&old, TAG), (&new, new_tag)] {
        let reopened = Partial::existing(url, &f.output()).unwrap();
        assert_eq!(reopened.offset().unwrap(), 2);
        assert_eq!(reopened.saved.unwrap().etag, tag);
    }
    let unrelated = Url::parse("https://example.org/unrelated").unwrap();
    assert!(Partial::existing(&unrelated, &f.output()).is_err());
    let metadata = fs::read_to_string(f.0.join("file.part.json")).unwrap();
    assert!(!metadata.contains("secret"));
    assert_eq!(fs::read(f.0.join("file.part")).unwrap(), b"he");
}

#[tokio::test]
async fn never_appends_mismatched_data() {
    let f = Fixture::new();
    f.seed().await;
    let other = Url::parse("https://example.org/other").unwrap();
    assert!(Partial::open(&other, &f.output()).is_err());
    for (range, tag) in [
        ("bytes 1-4/5", TAG),
        ("bytes 2-4/6", TAG),
        ("bytes 2-4/5", "\"v2\""),
    ] {
        let result = download_with(URL, &f.output(), 1, ignore, async |_| {
            Ok(response(206)
                .header(CONTENT_RANGE, range)
                .header(ETAG, tag)
                .body("llo")
                .unwrap()
                .into())
        })
        .await;
        assert!(result.unwrap_err().to_string().contains("invalid resume"));
        assert!(!f.output().exists());
        assert_eq!(fs::read(f.0.join("file.part")).unwrap(), b"he");
    }
}

#[tokio::test]
async fn full_response_replaces_old_bytes_even_after_416() {
    for reject_range in [false, true] {
        let f = Fixture::new();
        f.seed().await;
        let calls = std::cell::Cell::new(0);
        download_with(URL, &f.output(), 1, ignore, async |builder| {
            let req = builder.build().unwrap();
            assert_eq!(req.headers().contains_key(RANGE), calls.get() == 0);
            calls.set(calls.get() + 1);
            if reject_range && calls.get() == 1 {
                return Ok(response(416).body("").unwrap().into());
            }
            Ok(response(200)
                .header(ETAG, "\"v2\"")
                .body("new")
                .unwrap()
                .into())
        })
        .await
        .unwrap();
        assert_eq!(fs::read(f.output()).unwrap(), b"new");
    }
}

#[tokio::test(start_paused = true)]
async fn retries_are_bounded_and_permanent_errors_stop_immediately() {
    for (status, expected) in [(403, 1), (503, 4)] {
        let f = Fixture::new();
        let start = tokio::time::Instant::now();
        let calls = std::cell::Cell::new(0);
        let result = download_with(URL, &f.output(), 1, ignore, async |_| {
            calls.set(calls.get() + 1);
            Ok(response(status).body("").unwrap().into())
        })
        .await;
        assert!(result.is_err());
        assert_eq!(calls.get(), expected);
        assert_eq!(start.elapsed().as_secs(), if status == 503 { 7 } else { 0 });
        assert_eq!(fs::read_dir(&f.0).unwrap().count(), 0);
    }
}

#[tokio::test]
async fn interrupt_flushes_buffered_bytes() {
    // Run the real SIGINT handler in isolation from the parallel test runner.
    if std::env::var_os("LINUXIDM_SIGNAL_CHILD").is_none() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "downloader::tests::interrupt_flushes_buffered_bytes",
            ])
            .env("LINUXIDM_SIGNAL_CHILD", "1")
            .output()
            .unwrap();
        assert!(child.status.success(), "{child:?}");
        return;
    }
    interrupt::install().unwrap();
    let f = Fixture::new();
    let result = download_with(
        URL,
        &f.output(),
        1,
        |bytes, _, _, _| {
            if bytes > 0 {
                // SAFETY: signal the current thread after installing the handler.
                unsafe {
                    libc::raise(libc::SIGINT);
                }
            }
        },
        async |_| {
            Ok(response(200)
                .header(ETAG, TAG)
                .body("prefix")
                .unwrap()
                .into())
        },
    )
    .await;
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
    assert_eq!(fs::read(f.0.join("file.part")).unwrap(), b"prefix");
    assert!(f.0.join("file.part.json").exists());
    assert!(!f.output().exists());
}

// A real reqwest response body that fails after the first two bytes, even
// when the environment cannot bind a loopback socket.
struct DroppedBody(bool);

impl http_body::Body for DroppedBody {
    type Data = bytes::Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        let frame = if self.0 {
            Err(io::ErrorKind::ConnectionReset.into())
        } else {
            self.0 = true;
            Ok(http_body::Frame::data(bytes::Bytes::from_static(b"he")))
        };
        std::task::Poll::Ready(Some(frame))
    }
}

#[tokio::test(start_paused = true)]
async fn dropped_body_resumes_only_with_strong_validator() {
    for tag in [TAG, "W/\"v1\""] {
        let f = Fixture::new();
        let calls = std::cell::Cell::new(0);
        download_with(URL, &f.output(), 1, ignore, async |builder| {
            calls.set(calls.get() + 1);
            let req = builder.build().unwrap();
            if calls.get() == 1 {
                let body = reqwest::Body::wrap(DroppedBody(false));
                return Ok(response(200).header(ETAG, tag).body(body).unwrap().into());
            }
            if tag == TAG {
                assert_eq!(req.headers()[RANGE], "bytes=2-");
                assert_eq!(req.headers()[IF_RANGE], tag);
                Ok(response(206)
                    .header(CONTENT_RANGE, "bytes 2-4/5")
                    .header(ETAG, tag)
                    .body("llo")
                    .unwrap()
                    .into())
            } else {
                assert!(!req.headers().contains_key(RANGE));
                Ok(response(200).body("hello").unwrap().into())
            }
        })
        .await
        .unwrap();
        assert_eq!(calls.get(), 2);
        assert_eq!(fs::read(f.output()).unwrap(), b"hello");
    }
}

mod segments;

#[test]
fn shows_non_io_causes_without_nested_urls() {
    #[derive(Debug)]
    struct Wrapped(&'static str, Option<Box<Wrapped>>);
    impl std::fmt::Display for Wrapped {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.0)
        }
    }
    impl std::error::Error for Wrapped {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.1.as_deref().map(|e| e as &dyn std::error::Error)
        }
    }
    let cause = Wrapped("connection closed before message completed", None);
    let nested = Wrapped(URL, Some(Box::new(cause)));
    let outer = Wrapped("error sending request", Some(Box::new(nested)));
    assert_eq!(
        error_chain(&outer),
        "error sending request: connection closed before message completed"
    );
}

#[test]
fn retry_after_accepts_dates_and_rejects_unreasonable_delays() {
    for (header, expected) in [
        ("60", Some(60)),
        ("Fri, 01 Jan 2027 00:00:12 GMT", Some(12)),
        ("Thu, 31 Dec 2026 23:59:55 GMT", Some(0)),
        ("Fri, 01 Jan 2027 00:01:01 GMT", None),
        ("61", None),
        ("-1", None),
        ("invalid", None),
    ] {
        let reply = response(503)
            .header(reqwest::header::DATE, "Fri, 01 Jan 2027 00:00:00 GMT")
            .header(RETRY_AFTER, header)
            .body("")
            .unwrap()
            .into();
        match status_error(&reply) {
            Failure::Retry(_, Cause::Http { status: 503, after }) => {
                assert_eq!(Some(after), expected)
            }
            Failure::Stop(e) => {
                assert_eq!(expected, None);
                assert!(e.to_string().contains("Retry-After"));
            }
            other => panic!("unexpected failure: {other:?}"),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn network_retries_recover_after_progress_but_repeated_prefixes_stop() {
    let plan = Connections::new(1, true);
    let mut budget = Budget::new(500);
    let dropped = || Failure::Retry(io::Error::other("dropped"), Cause::Network);
    for offset in [500, 500 + 1024 * 1024] {
        let start = tokio::time::Instant::now();
        for _ in 0..6 {
            budget.backoff(dropped(), offset, &plan).await.unwrap();
        }
        assert_eq!(start.elapsed().as_secs(), 63);
        assert!(plan.retry_info().is_none());
        assert!(budget.backoff(dropped(), offset, &plan).await.is_err());
        // The network came back but the server still needs a short cooldown.
        let busy = || status_error(&response(503).body("").unwrap().into());
        for _ in 0..3 {
            budget.backoff(busy(), offset, &plan).await.unwrap();
        }
        assert!(budget.backoff(busy(), offset, &plan).await.is_err());
        assert!(budget.backoff(dropped(), 0, &plan).await.is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn a_long_outage_resumes_from_the_saved_prefix() {
    let f = Fixture::new();
    let calls = std::cell::Cell::new(0);
    download_with(URL, &f.output(), 1, ignore, async |builder| {
        let req = builder.build().unwrap();
        calls.set(calls.get() + 1);
        if calls.get() == 1 {
            return Ok(response(200)
                .header(ETAG, TAG)
                .body(reqwest::Body::wrap(DroppedBody(false)))
                .unwrap()
                .into());
        }
        assert_eq!(req.headers()[RANGE], "bytes=2-");
        assert_eq!(req.headers()[IF_RANGE], TAG);
        if calls.get() <= 5 {
            let error = reqwest::Body::wrap(DroppedBody(true));
            return Ok(response(206)
                .header(CONTENT_RANGE, "bytes 2-4/5")
                .body(error)
                .unwrap()
                .into());
        }
        Ok(response(206)
            .header(CONTENT_RANGE, "bytes 2-4/5")
            .body("llo")
            .unwrap()
            .into())
    })
    .await
    .unwrap();
    assert_eq!(calls.get(), 6);
    assert_eq!(fs::read(f.output()).unwrap(), b"hello");
}

#[tokio::test(start_paused = true)]
async fn ignored_probe_and_full_download_share_the_network_budget() {
    let f = Fixture::new();
    let calls = std::cell::Cell::new(0);
    let result = download_with(URL, &f.output(), 8, ignore, async |builder| {
        assert_eq!(
            builder.build().unwrap().headers().contains_key(RANGE),
            calls.get() == 0
        );
        calls.set(calls.get() + 1);
        Ok(response(200)
            .body(reqwest::Body::wrap(DroppedBody(false)))
            .unwrap()
            .into())
    })
    .await;
    assert!(result.unwrap_err().to_string().contains("6 retries"));
    assert_eq!(calls.get(), 7);
    assert_eq!(fs::read_dir(&f.0).unwrap().count(), 0);
}
