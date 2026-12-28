# LinuxIDM

A Linux download manager built one feature at a time. The first milestone is a
single HTTP or HTTPS transfer. Rust manages the file and byte stream. The
installed curl executable handles HTTP, redirects and TLS.

## Run on Ubuntu 24.04

Install `build-essential` and `curl` with apt, then follow the
[official Rustup installer](https://rust-lang.org/tools/install/).
Use stable Rust (1.85 or newer for the 2024 edition). From the repository root run

```sh
cd engine
cargo fmt --check
cargo clippy --offline --all-targets -- -D warnings
cargo test --offline
cargo run --offline -- https://example.com/ example.html
```

The second argument is optional. The default filename comes from the last URL
path component or falls back to `download`. Pick a directory you control on a
filesystem that supports hard links. Use public URLs since curl receives the
URL as a command-line argument.

## Follow one transfer

Read `engine/src/main.rs` starting with `copy_stream`.

1. Rust borrows a 64 KiB array mutably so the reader can fill it.
2. The reader reports how many bytes it supplied. Only that slice goes to
   `write_all`. The same array is reused even for a multi-gigabyte download.
3. When the pipe closes, `fetch` checks curl's exit status. A broken connection
   can close the pipe just like a successful download.
4. After syncing the file, `download` creates a hard link under the final name
   and removes the temporary name. Both names refer to the same data, so this
   step needs no second copy. Existing output and partial files are preserved.

Ordinary transfer failures discard the new partial file. Killing the program
can leave a `.part` file. Check it before moving it aside for a retry.
Resume and parallel transfers are future milestones.

## Progress and speed

After each successful write, `copy_stream` calls `on_progress(total)`. The
terminal displays at most four live updates per second and a final summary.
Average speed is bytes written divided by elapsed seconds and by 1,048,576
to convert to MiB/s. Redirecting stderr disables progress output.

## First experiment

In `copy_stream`, temporarily replace `&buffer[..count]` with `&buffer`.
Predict the number of bytes written for a 65,539-byte input, then run
`cargo test --offline copies_a_short_final_chunk` from `engine/`.
Restore the slice and run the test again. What was left in the buffer after
the final three bytes arrived?
