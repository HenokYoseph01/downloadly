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

## Transfer behavior

- The terminal shows received bytes and average MiB/s. When the server
  supplies a positive body length it also shows percentage and estimated
  time remaining in minutes and seconds. Redirect stderr to hide progress.
- The engine follows redirects, requires a final HTTP 200, and streams the
  response into a buffered `.part` file. It checks known lengths, flushes
  and syncs the file, then creates the final name using a hard link.
- Existing files and partials are preserved. A failed transfer removes its
  own partial file. A killed process can leave a partial behind. Inspect it
  before moving it aside to retry. Resume and parallel transfers are pending.

## Verify

From `engine/` after fetching dependencies, run

```sh
cargo fmt --check
cargo clippy --offline --all-targets -- -D warnings
cargo test --offline
```

The HTTP integration test runs a temporary server on 127.0.0.1. It requires
permission to bind a loopback socket. It exercises a rejected request, an
unexpected partial response, a truncated body, a binary file and a chunked
response without contacting a public download service.
