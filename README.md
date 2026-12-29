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

## Interrupt and resume

Press **Ctrl+C** to stop a transfer. LinuxIDM flushes pending writes and exits
with status 130. When it reports that a partial file was kept, run the **same
command** again with the same URL and output path. No extra flag is needed.

For example, if the output is `archive.zip`, keep both `archive.zip.part` and
`archive.zip.part.json` in place. The partial file length sets the next byte
offset. The JSON file records the server's strong ETag, expected size if known,
file identity and fingerprints of the original and final URLs. Leave both files
unchanged. LinuxIDM does not checksum local edits to the partial file.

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
