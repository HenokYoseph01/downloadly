use super::*;
use std::cell::{Cell, RefCell};
use std::time::Instant;

fn range(builder: RequestBuilder) -> (usize, usize) {
    let req = builder.build().unwrap();
    assert_eq!(req.headers()[ACCEPT_ENCODING], "identity");
    let (a, b) = req.headers()[RANGE]
        .to_str()
        .unwrap()
        .strip_prefix("bytes=")
        .unwrap()
        .split_once('-')
        .unwrap();
    if req.headers().contains_key(IF_RANGE) {
        assert_eq!(req.headers()[IF_RANGE], TAG);
    } else {
        assert_eq!((a, b), ("0", "0"));
    }
    (a.parse().unwrap(), b.parse().unwrap())
}

fn portion(data: &[u8], a: usize, b: usize) -> Response {
    response(206)
        .header(ETAG, TAG)
        .header(CONTENT_RANGE, format!("bytes {a}-{b}/{}", data.len()))
        .body(data[a..=b].to_vec())
        .unwrap()
        .into()
}

#[tokio::test(start_paused = true)]
async fn concurrently_writes_uneven_out_of_order_ranges() {
    let f = Fixture::new();
    let data = b"hello world";
    let active = Cell::new(0);
    let peak = Cell::new(0);
    let mut updates = Vec::new();
    download_with(
        URL,
        &f.output(),
        4,
        |n, size, _, _| {
            assert_eq!(size, Some(11));
            updates.push(n);
        },
        async |builder| {
            let (a, b) = range(builder);
            active.set(active.get() + 1);
            peak.set(peak.get().max(active.get()));
            tokio::time::sleep(Duration::from_millis(20 - a as u64)).await;
            active.set(active.get() - 1);
            Ok(portion(data, a, b))
        },
    )
    .await
    .unwrap();
    assert_eq!(peak.get(), 4);
    assert!(updates.is_sorted());
    assert_eq!(updates.last(), Some(&11));
    assert_eq!(fs::read(f.output()).unwrap(), data);
    assert_eq!(fs::read_dir(&f.0).unwrap().count(), 1);
}

#[tokio::test(start_paused = true)]
async fn retries_only_the_missing_suffix() {
    let f = Fixture::new();
    let seen = RefCell::new(Vec::new());
    let data = b"helloWORLD";
    download_with(URL, &f.output(), 2, ignore, async |builder| {
        let (a, b) = range(builder);
        seen.borrow_mut().push((a, b));
        if (a, b) == (0, 4) {
            return Ok(response(206)
                .header(CONTENT_RANGE, "bytes 0-4/10")
                .header(ETAG, TAG)
                .body(reqwest::Body::wrap(DroppedBody(false)))
                .unwrap()
                .into());
        }
        Ok(portion(data, a, b))
    })
    .await
    .unwrap();
    let mut ranges = seen.into_inner();
    ranges.sort();
    assert_eq!(ranges, [(0, 0), (0, 4), (2, 4), (5, 9)]);
    assert_eq!(fs::read(f.output()).unwrap(), data);
}

#[tokio::test]
async fn restores_sparse_file_with_different_concurrency_and_detects_tampering() {
    let data = b"helloWORLD";
    for corrupt in [false, true] {
        let f = Fixture::new();
        let err = download_with(URL, &f.output(), 2, ignore, async |builder| {
            let (a, b) = range(builder);
            if (a, b) == (0, 4) {
                tokio::time::sleep(Duration::from_millis(20)).await;
                return Ok(response(403).body("").unwrap().into());
            }
            Ok(portion(data, a, b))
        })
        .await
        .unwrap_err();
        assert!(err.to_string().contains("403"));
        assert!(!f.output().exists());
        let part = f.0.join("file.part");
        assert_eq!(fs::read(&part).unwrap(), b"\0\0\0\0\0WORLD");
        if corrupt {
            fs::write(&part, b"\0\0\0\0\0WRONG").unwrap();
        }
        let result = download_with(URL, &f.output(), 1, ignore, async |builder| {
            let (a, b) = range(builder);
            assert_eq!(a, 0);
            Ok(portion(data, a, b))
        })
        .await;
        if corrupt {
            assert!(result.unwrap_err().to_string().contains("checksum"));
            assert!(!f.output().exists());
        } else {
            assert_eq!(result.unwrap(), 10);
            assert_eq!(fs::read(f.output()).unwrap(), data);
        }
    }
}

#[tokio::test]
async fn full_response_or_missing_validator_falls_back_safely() {
    for unsupported in ["probe", "weak", "worker"] {
        let f = Fixture::new();
        download_with(URL, &f.output(), 2, ignore, async |builder| {
            let req = builder.build().unwrap();
            if req.headers().contains_key(RANGE) {
                if unsupported == "weak" {
                    return Ok(response(206)
                        .header(CONTENT_RANGE, "bytes 0-0/10")
                        .header(ETAG, "W/\"v1\"")
                        .body("h")
                        .unwrap()
                        .into());
                }
                if unsupported == "worker" && req.headers()[RANGE] == "bytes=0-0" {
                    return Ok(portion(b"helloWORLD", 0, 0));
                }
            }
            Ok(response(200).body("new contents").unwrap().into())
        })
        .await
        .unwrap();
        assert_eq!(fs::read(f.output()).unwrap(), b"new contents");
    }
}

#[tokio::test]
async fn rejects_wrong_segment_version_or_position() {
    for (tag, span) in [("\"v2\"", "bytes 0-4/10"), (TAG, "bytes 1-5/10")] {
        let f = Fixture::new();
        let result = download_with(URL, &f.output(), 2, ignore, async |builder| {
            if range(builder) == (0, 0) {
                return Ok(portion(b"helloWORLD", 0, 0));
            }
            Ok(response(206)
                .header(CONTENT_RANGE, span)
                .header(ETAG, tag)
                .body("wrong")
                .unwrap()
                .into())
        })
        .await;
        assert!(result.unwrap_err().to_string().contains("mismatch"));
        assert!(!f.output().exists());
    }
}

// Same payload and disk path as normal downloads. Simulate a server with
// a fixed per-request transfer rate, without needing a network socket.
#[tokio::test]
#[ignore = "manual synthetic throughput benchmark"]
async fn benchmark_connections() {
    let data: Vec<_> = (0..8 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
    for n in [1, 2, 4, 8] {
        let f = Fixture::new();
        let start = Instant::now();
        download_with(URL, &f.output(), n, ignore, async |builder| {
            let (a, b) = if n == 1 {
                (0, data.len() - 1)
            } else {
                range(builder)
            };
            tokio::time::sleep(Duration::from_secs_f64((b - a + 1) as f64 / 8_388_608.0)).await;
            if n == 1 {
                Ok(response(200)
                    .header(ETAG, TAG)
                    .body(data.clone())
                    .unwrap()
                    .into())
            } else {
                Ok(portion(&data, a, b))
            }
        })
        .await
        .unwrap();
        let elapsed = start.elapsed().as_secs_f64();
        assert_eq!(fs::read(f.output()).unwrap(), data);
        println!(
            "connections={n} elapsed={elapsed:.3}s throughput={:.2} MiB/s",
            8.0 / elapsed
        );
    }
}

#[tokio::test]
async fn ctrl_c_checkpoints_and_reopens_parallel_download() {
    let data = b"helloWORLD";
    if let Some(dir) = std::env::var_os("LINUXIDM_SEGMENT_CHILD") {
        interrupt::install().unwrap();
        let path = PathBuf::from(dir).join("file");
        let result = download_with(
            URL,
            &path,
            2,
            |bytes, _, _, _| {
                if bytes == 5 {
                    // SAFETY: the isolated child installed its SIGINT handler above.
                    unsafe {
                        libc::raise(libc::SIGINT);
                    }
                }
            },
            async |builder| {
                let (a, b) = range(builder);
                if a == 0 && b == 4 {
                    std::future::pending::<()>().await;
                }
                Ok(portion(data, a, b))
            },
        )
        .await;
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        return;
    }
    let f = Fixture::new();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "downloader::tests::segments::ctrl_c_checkpoints_and_reopens_parallel_download",
        ])
        .env("LINUXIDM_SEGMENT_CHILD", &f.0)
        .output()
        .unwrap();
    assert!(child.status.success(), "{child:?}");
    assert_eq!(fs::read(f.0.join("file.part")).unwrap(), b"\0\0\0\0\0WORLD");
    download_with(URL, &f.output(), 2, ignore, async |builder| {
        let (a, b) = range(builder);
        assert_eq!(a, 0);
        Ok(portion(data, a, b))
    })
    .await
    .unwrap();
    assert_eq!(fs::read(f.output()).unwrap(), data);
}

#[tokio::test(start_paused = true)]
async fn overlapping_429s_share_longest_cooldown_and_drain_before_serial_retries() {
    let f = Fixture::new();
    let data = b"abcdefghijklmnop";
    let start = tokio::time::Instant::now();
    let calls = Cell::new(0);
    let active = Cell::new(0);
    let retried = RefCell::new(Vec::new());
    download_with(URL, &f.output(), 8, ignore, async |builder| {
        let (a, b) = range(builder);
        if a == b {
            return Ok(portion(data, a, b));
        }
        calls.set(calls.get() + 1);
        active.set(active.get() + 1);
        if calls.get() <= 8 {
            // All eight range requests are sent before the first 429 arrives.
            tokio::time::sleep(Duration::from_millis(10)).await;
            if a < 10 {
                active.set(active.get() - 1);
                return Ok(response(429)
                    .header(RETRY_AFTER, if a == 8 { "10" } else { "3" })
                    .body("")
                    .unwrap()
                    .into());
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        } else {
            assert!(start.elapsed() >= Duration::from_secs(10));
            assert_eq!(active.get(), 1);
            retried.borrow_mut().push(a);
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        active.set(active.get() - 1);
        Ok(portion(data, a, b))
    })
    .await
    .unwrap();
    let mut retried = retried.into_inner();
    retried.sort();
    assert_eq!(retried, [0, 2, 4, 6, 8]);
    assert_eq!(fs::read(f.output()).unwrap(), data);
}

#[tokio::test(start_paused = true)]
async fn persistent_throttling_stops_after_three_shared_retries() {
    let f = Fixture::new();
    let count = Cell::new(0);
    let start = tokio::time::Instant::now();
    let result = download_with(URL, &f.output(), 8, ignore, async |builder| {
        if range(builder) == (0, 0) {
            return Ok(portion(b"abcdefghijklmnop", 0, 0));
        }
        count.set(count.get() + 1);
        Ok(response(429)
            .header(RETRY_AFTER, "10")
            .body("")
            .unwrap()
            .into())
    })
    .await;
    assert!(result.unwrap_err().to_string().contains("429"));
    assert_eq!(count.get(), 4);
    assert_eq!(start.elapsed().as_secs(), 30);
    assert!(!f.output().exists());
}
