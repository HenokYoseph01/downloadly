# LinuxIDM

A Linux command-line download manager for a single HTTP or HTTPS file.
The Rust engine uses Tokio and reqwest with rustls and system trust roots.

## Run on Ubuntu

Install `build-essential` and `ca-certificates` with apt and use a stable
[Rustup toolchain](https://rust-lang.org/tools/install/). From the repository root run

```sh
cd engine
cargo fetch
cargo run -- 'https://example.com/' example.html
```

The optional second argument selects the output file. Otherwise LinuxIDM uses
the last URL path component or `download`. Quote URLs that contain shell
characters. Use a destination directory you control on a filesystem that
supports hard links. URLs provided on the command line may appear in shell
history and process listings.

## Parallel downloads

From `engine/`, pass a connection limit from 1 to 16. The default is 1.

```sh
cargo run -- 'https://proof.ovh.net/files/100Mb.dat' parallel.bin --connections 8
```

For a new download with multiple connections, LinuxIDM requests one byte to
check range support, total size and a strong ETag. If the server ignores the
range or cannot provide a usable validator and size, the engine falls back
to a single transfer. A server may throttle parallel requests. Higher limits
can increase overhead and do not guarantee higher speeds.

Workers write directly to non-overlapping positions in the same partial file.
Each retries its own missing suffix. Progress, speed and ETA combine all workers.
After HTTP 429, workers share one cooldown. Active transfers can finish while
new requests wait for the longest applicable Retry-After delay. The remaining
ranges run one at a time. If the download stops, rerun the original command
with `--connections 1` to resume conservatively from the saved ranges.
LinuxIDM checks each response's bounds and file version, then verifies coverage,
length and each segment's SHA-256 against the bytes read back from disk.
These local checks do not authenticate the publisher's original file.

### Compare speeds

To compare 1, 2, 4 and 8 connections on your own network, use Python 3.11+
from `engine/`. This downloads the same file **four times** (about 400 MB
for this example), checks that all four SHA-256 digests match and removes
temporary files. Watch for fallback messages when interpreting results.

```sh
python3 benchmark.py 'https://proof.ovh.net/files/100Mb.dat'
```

For a synthetic test with a simulated 8 MiB/s limit per request, run

```sh
cargo test --offline --bin linuxidm benchmark_connections -- --ignored --nocapture
```

## Interrupt and resume

Press **Ctrl+C** to stop a transfer. LinuxIDM flushes pending writes and exits
with status 130. When it reports that a partial file was kept, run the **same
command** again with the same URL and output path. No extra flag is needed.

For example, if the output is `archive.zip`, keep both `archive.zip.part` and
`archive.zip.part.json` in place. The JSON file records the server's strong ETag, expected size if known,
file identity and fingerprints of the original and final URLs. Leave both files
unchanged.

Single-stream transfers resume at the file length and stay single-stream.
Segmented transfers can leave gaps in the partial file, so the apparent file
size is **not** the downloaded byte count. The JSON file also records each
range's progress and SHA-256. LinuxIDM saves this map every 16 MiB, on a
handled interruption and at completion. After an abrupt exit it may fetch
uncheckpointed bytes again. On restart, the saved layout stays fixed and
`--connections` limits how many unfinished ranges can run at once.

- Resume needs a strong ETag and HTTP range support. Without a strong ETag,
  LinuxIDM warns that it will restart from zero and discards incomplete data
  when it exits normally or handles Ctrl+C.
- LinuxIDM sends `Range` and `If-Range` together. A matching HTTP 206 response
  lets the engine append the remainder. It checks the byte boundaries, total,
  redirect target and any returned ETag before writing. A full 200 response
  restarts the file. HTTP 416 triggers a fresh full request.
- A mismatched or missing sidecar, an unrelated partial file, or a concurrent
  writer stops the download. Choose another output name to start separately.
- Network failures and HTTP 408, 429, 500, 502, 503 and 504 trigger up to three
  retries after 1, 2 and 4 seconds. Numeric Retry-After values up to 60 seconds
  can extend the wait. Longer or unrecognized values stop automatic retries.
- Terminal progress includes saved bytes in the percentage. Speed and ETA use
  only the current attempt. Unknown sizes show bytes and speed.
- After a complete transfer, LinuxIDM syncs the data, creates the destination
  using a hard link without overwriting an existing file, then removes the
  temporary files. An abrupt shutdown may leave files to inspect manually.

## Verify

From `engine/` after fetching dependencies, run

```sh
cargo fmt --check
cargo clippy --offline --all-targets -- -D warnings
cargo test --offline
```

The CLI HTTP tests use a temporary server on 127.0.0.1. They exercise error
responses, truncated bodies, binary and chunked downloads and retrying a
dropped connection. In an environment that blocks local sockets, run
`cargo test --offline --bin linuxidm` for in-memory HTTP tests, including
resume after reopening, a simulated connection reset and SIGINT handling.
