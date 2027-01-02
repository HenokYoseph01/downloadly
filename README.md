# LinuxIDM

A Linux HTTP and HTTPS download manager with a Tauri desktop window, CLI and
background service. They share a persistent SQLite queue. The Rust engine
uses Tokio and reqwest with rustls and system trust roots.

## Desktop app

![LinuxIDM desktop preview with example downloads](desktop/preview.png)

The preview uses sample jobs. The app reads your actual queue and never
starts it just because you opened the window.

On Ubuntu 24.04, use stable Rust from [rustup](https://rustup.rs/) and run
these commands from the repository root.

```sh
sudo apt install build-essential pkg-config libgtk-3-dev libwebkit2gtk-4.1-dev ca-certificates xdg-utils libglib2.0-bin zenity libnotify-bin libayatana-appindicator3-1
cargo run --locked --manifest-path desktop/Cargo.toml
```

The window embeds its HTML, CSS, JavaScript, icons and Inter font. Rebuild
after editing `desktop/ui/`. No frontend server is required. For an existing
debug build, launch `./desktop/target/debug/linuxidm-desktop` directly.

- **New download** (Ctrl+N) accepts a direct link, HLS or DASH stream, or
  a [YouTube video](#youtube-setup). Confirm the
  suggested filename, destination, connection count and priority. The folder
  picker uses Zenity. You can also type an existing absolute folder path.
- **Start service** processes the queued jobs, including jobs added from the
  CLI. The default limit is two active files. Close the window to leave the
  service running, or use the service button at the bottom left to stop it.
- **Search** (Ctrl+K) filters filenames. The sidebar filters statuses or file
  types. The chart shows up to 60 seconds of speed measurements from this
  window. Speed and time remaining are estimates from recorded byte counts.
- Click a filename to see properties. Right-click a row or click its
  three dots to open the actions available for that download.

### Manage downloads

- **Batch** accepts up to 200 direct URLs, one per line. **Paste links**
  reads the clipboard only on request. Review the list before submitting.
  A batch uses one folder, priority and connection count. Either all entries
  join the queue or none do. **Rename duplicates automatically** adds a
  number before the file extension to avoid an existing file, partial file
  or reserved destination.
- Check rows to pause, resume or remove a selection. The header checkbox
  and Ctrl+A select visible rows. With no selection, **Pause all** applies
  to running and queued jobs across the library. **Resume all** queues
  paused jobs only. A stopped service stays stopped.
- **Edit download** changes priority and connections for queued, paused
  or failed jobs. **Restart download** asks before discarding partial data
  and resetting the timer. Use **Resume** or **Retry** to keep progress.
- **Refresh download URL** checks an updated direct URL for a paused or
  failed job. Verification [downloads saved ranges again](#replace-an-expired-url).
  Keep the app running until it finishes. A job with no saved data can
  start fresh. Success returns the job to the queue.
- **Copy download URL** can put a private signed link on the clipboard.
  Completed and cancelled jobs only keep the sanitized source URL.
- **Open file** uses the default desktop application. Open executables
  manually from their folder after reviewing them.
- **Remove from history** removes completed, cancelled or failed entries,
  their saved links and error records. Files and partial data stay on disk.
  **Move file to Trash** asks for confirmation, then moves one completed
  file to the desktop Trash and removes its history entry. If Trash is
  unavailable, the app leaves the file in place.

### Active download time

Completed rows show the duration next to the file size. Open a job's details
to see **Active time** and its finish date. The CLI also shows active time
in `list`, `watch` and `history`. The timer adds up the time spent running
each attempt, including retries and network waits. Time spent queued or
paused is excluded. The engine checkpoints the timer with progress and at
least once a second while running, so a crash may lose the last interval.

Existing history is preserved. Previously completed files have no timing
record, so their details show **Unavailable**. For older partial downloads,
timing starts with their first attempt after the upgrade.

### Background service updates

The desktop applies settings live when the running service supports them.
If it finds a service without adaptive connection support, it waits for all running
and queued downloads to finish or be paused, then replaces the service using
the updated desktop executable. This continues even if you close the window.
You can save preferences while waiting. Paused jobs stay paused and a stopped
service stays stopped.

If you use the optional systemd unit, install the updated CLI at the same
path first. The desktop asks systemd to restart the unit when idle once the
executable has been replaced. The app does not download or install updates.

### Preferences

Click the gear at the bottom left or press **Ctrl+,**. Save changes to apply
them across restarts. A new installation uses the dark theme, adaptive
connections with a maximum of eight per file, two simultaneous downloads
and unlimited speed. Existing connection limits are preserved.

- **Color theme** includes Mint, Garnet, Tropical & Sunset, Teal, Coral &
  Gray, Vintage Warmth, Ocean, Iris, Rose, Amber and Lime. Saved Crimson
  and Wine Red selections open as Garnet. Scroll over the cards or use the
  arrow buttons to browse. Select a card to preview it, or focus the
  selected card and use the arrow keys. **Light theme** switches between
  light and dark previews. The animations respect reduced motion.
  **Cancel** or Escape restores the saved look. After saving, the floating
  video button uses the same colors the next time you hover over a video.
- The default folder and connection limit prefill the new download form.
  The CLI uses the limit unless you pass `--connections`.
  **Adaptive connections** is enabled by default. A limit of 1 keeps a
  single connection. To allow scaling, try a limit of 8. The switch applies
  when a transfer starts or resumes. Existing jobs keep their own limits,
  which you can change in **Edit download**.
  Relative CLI paths still use your current working directory.
- **Simultaneous downloads** changes the service's job limit live. Lowering
  it allows current transfers to finish before more jobs start.
- **Speed limit** is in decimal KB/s (1,000 bytes per second). Enter 0 for
  unlimited. The daemon shares the cap across direct files and cached stream segments.
  Each independent foreground CLI process has its own budget.
- **Start service on download** is enabled by default. Adding a new download
  from the desktop or browser starts the background service if needed. This
  processes **all queued jobs**, including previously queued files. Paused
  jobs stay paused. Turn this off for manual queueing while the service is
  stopped. Opening the app, scanning a page and checking quality do not
  start the queue. CLI `add` still just queues a download.
- **Download notifications** uses `notify-send` on completion or failure.
  **Close to system tray** hides the window and provides a menu for showing
  or quitting it. The desktop environment must support AppIndicator.
- **Open at login** registers the current app executable in your XDG
  autostart folder. It opens the window without starting queued transfers.
  Use the [systemd user service](#optional-startup-at-login) to run downloads
  automatically. Login startup, notifications and tray mode are opt-in.

## Videos

Direct MP4, WebM and other video files use the regular downloader. For
on-demand HLS (`.m3u8`) and DASH (`.mpd`) links, install FFmpeg and ffprobe
on the machine running LinuxIDM. On Ubuntu both are in the same package.

```sh
sudo apt install ffmpeg
```

- **Desktop** — Paste a stream link into **New download → Single link**.
  Click **Check quality** and choose a resolution or **Audio only**. For
  direct MP4, M4V, MOV, WebM, MKV and OGV links, the form also offers
  **Save audio only**. The service downloads the full direct file temporarily
  to extract its audio. Add one stream at a time.
- **Browser** — [Install the host](#install-for-your-user), reload the
  extension and reopen the desktop app. Use **Find videos** for a one-time
  scan. The floating button is enabled by default. Reload any existing video
  tabs, hover over a video and click **Download video**. Turn off **Show on
  this site** to hide it for one hostname, or **Floating video button** to
  hide it everywhere. Both switches save immediately. The floating button and
  panel read your saved desktop accent and light or dark mode on hover.
  Use **Check quality** on a stream, choose the format, then click
  **Download**. Direct files offer the original or audio only. When manual
  queueing is enabled, **Add to queue** waits for **Start service**.
- **Try it locally** — From the repository root run
  `python3 browser/video_demo.py`. Open the printed address in Chrome or
  paste the printed HLS link into LinuxIDM. The four-second test pattern
  has silent audio. Choose 360p, 180p or audio only. Leave the terminal
  open until the download finishes, then press Ctrl+C.

The scan checks the current page's video elements, direct links and visible
stream resource URLs. It can miss embedded players, opaque blob URLs and
sites with custom playback systems. Use links you have permission to download.
Live, encrypted, DRM-protected and login-dependent streams are unsupported.
YouTube is the only supported watch-page provider.

Sizes marked with ≈ use track sizes or estimates from duration and advertised
bitrate. Unknown sizes are omitted. LinuxIDM uses
[FFmpeg stream selection](https://ffmpeg.org/ffmpeg.html#Stream-selection)
to save video and audio in MKV or just the audio in MKA, without re-encoding.

### YouTube setup

Use a public or unlisted upload that you own or have permission to save.
Install FFmpeg as above, Python 3 with pip and venv, and a current
[JavaScript runtime supported by yt-dlp](https://github.com/yt-dlp/yt-dlp/wiki/EJS)
such as Node.js or Deno. From the project root, run

```sh
python3 browser/install_youtube.py
```

This installs [yt-dlp](https://github.com/yt-dlp/yt-dlp) with its default
dependencies under `~/.local/lib/linuxidm/yt-dlp-env`. Run the same command
to update it if YouTube changes or you switch Node versions. LinuxIDM also
supports a current `yt-dlp` on PATH when the private environment is absent.
The desktop, browser and daemon must be able to find the tools.

1. Paste a watch, Shorts, embed or youtu.be link into **New download**.
   In the browser, open the video and choose **Find videos** or hover over
   the player and click **Download video**.
2. Click **Check quality**. Choose a resolution for MKV or **Audio only**
   for MKA. LinuxIDM suggests the video title as the filename and keeps
   any custom name you typed. The browser adds a number for duplicate
   titles. If the title is missing, the app and extension use the video ID.
3. Click **Start download** in the desktop app or **Download** in the
   extension. If automatic startup is off, use **Add to queue** and
   **Start service** when ready.

To see the same choices in a terminal, run these commands from `engine/`.
Paste your link at the prompt. Use a height printed by the first command
in place of `720p`, or use `audio`. Omit the output to use the YouTube
title in the current directory. To pick your own filename, append an
output ending in `.mkv` for video or `.mka` for audio.

```sh
read -r -p 'YouTube link> ' url
cargo run -- qualities "$url"
cargo run -- add-video "$url" 720p
cargo run -- queue
```

Like `add`, `add-video` queues the job. A running service picks it up.
If the service is stopped, `cargo run -- start` begins **all queued jobs**.

#### From watch page to file

A YouTube watch URL opens an HTML player. The extension recognizes the
page URL even when the player uses a browser-local `blob:` address.
[IDM describes its panel](https://internetdownloadmanager.com/register/new_faq/functions20.html)
as responding to a player request. Here is how LinuxIDM handles the same task.

1. [The extension](browser/extension/video-ui.js) keeps just the video ID
   and ignores playlist, timestamp and tracking parameters. Checking quality
   asks [the Rust engine](engine/src/video/youtube.rs) to run yt-dlp for
   metadata. No browser cookies are imported.
2. The engine groups direct, unprotected HTTPS formats by height. For
   [separate video and audio](https://github.com/yt-dlp/yt-dlp/wiki/FAQ),
   it pairs the preferred tracks and adds their sizes. The queue stores
   the stable short link and selected height. Each attempt resolves fresh
   temporary links and passes metadata to yt-dlp through a pipe.
3. Rust streams the selected tracks into a private temporary folder under
   the destination directory, applying the shared speed limit.
   [The video engine](engine/src/video.rs) uses FFmpeg to copy the tracks
   into one container, then checks duration, resolution and audio with
   ffprobe before publishing the file. Allow space for both tracks and output.

Only one video is handled per link. Playlists, live streams, DRM, signed-in
sessions and videos without compatible direct tracks are unsupported.
Pausing cancels the current YouTube transfer. Resuming starts it from zero.

### Resuming streams

For finite HLS playlists with TS or fragmented MP4 segments and single-period
MP4 DASH streams with a SegmentTimeline, LinuxIDM saves completed segments in
`stream-<job ID>` in the private state directory. Resume verifies the playlist,
segment addresses and saved data before continuing. An interrupted segment
is requested again. Use **Restart download** if the playlist changed.
Allow space for both cached media and the final file during processing.
Completion, cancellation, restart and history removal clear the cached data.

Other supported layouts, including HLS byte ranges or separate audio groups,
fall back to FFmpeg. They start over on resume and use FFmpeg's own connections
outside the shared speed cap. Expired links may require a new download.

## Browser integration

Right-click a direct HTTP or HTTPS link, image, audio or video and select
**Download with LinuxIDM**. The toolbar icon shows the most recent result and
whether the service is running. New downloads start the service by default.

### Install for your user

From the repository root, with Python 3 and Cargo on your PATH, run

```sh
python3 browser/install.py --browser chrome
```

Use `brave`, `chromium` or `firefox` in place of `chrome`, or omit
`--browser` to register all four. The script builds a release binary, copies
it to `~/.local/lib/linuxidm/linuxidm-browser` and registers it with the
selected browsers. Run it again after changing the native host. No sudo
or running desktop window is required.

1. In Chrome or Chromium, open `chrome://extensions`. In Brave, open
   `brave://extensions`. Turn on **Developer mode**, choose **Load unpacked**
   and select the **browser/extension** directory in this repository.
   In Firefox, use `about:debugging#/runtime/this-firefox` → **Load Temporary
   Add-on** and select `browser/extension/manifest.json` again after each
   browser restart.
2. Open the LinuxIDM toolbar popup. **Auto-start on** or **Service stopped** means the host is
   connected. If it says **Host unavailable**, check your installation and
   browser profile. The installer targets standard Linux user profiles.
   Sandboxed browser packages may need additional native messaging support.
3. To test without transferring a large file, right-click the
   [example page](https://example.org/) link and send it to LinuxIDM.
   Check the desktop queue or run `cargo run --manifest-path engine/Cargo.toml -- list`.

LinuxIDM uses your saved folder and connection count, falling back to your
system Downloads folder. The native host derives a file name from the link
and rejects unsafe names and existing files. Use **New download** in the
desktop app to choose a different name.

### Optional automatic capture

Open the extension popup, turn on **Automatic capture**, choose file
extensions and excluded hostnames, then click **Save changes**. Allow the
browser's download permission when prompted. Turning capture off and saving
removes that permission. Exclusions cover subdomains, the file host and the
referring site when supplied. The floating button also checks these exclusions before forwarding a link.

The extension skips private browsing, redirects reported by the browser,
downloads started by other extensions and files that finish before they
can be paused. When the service is running or auto-start is enabled, it pauses a matching browser
transfer and cancels that copy only after LinuxIDM confirms a queue entry.
If the handoff fails, it asks the browser to resume. A queue entry does
not guarantee the server will accept the new request.

**Use direct file links.** LinuxIDM sends no browser cookies, authorization
headers or form data. Exclude sites that require sign-in. A signed URL can
itself grant access and is kept in the [local queue](#storage-and-library)
until completion or cancellation. The extension stores settings, including
hostnames where you hid the button, and a result message. The button uses
[static content scripts](https://developer.chrome.com/docs/extensions/develop/concepts/content-scripts)
on top-level HTTP and HTTPS pages. Your browser controls site access and may
ask for approval on install or update. The switches control the button.
Hovering requests just the accent and light or dark setting from the
native host. No page or video URL is sent to LinuxIDM until you choose an action.
**Find videos** uses `activeTab` and `scripting` to
scan the active page on request. The scan results stay in the popup until
it closes. Checking quality sends the chosen link to the native host.
HLS and DASH links may appear in FFmpeg or ffprobe arguments. The short
YouTube link appears in yt-dlp arguments. Local users who can read process
arguments may see them.

The host uses [Chrome native messaging](https://developer.chrome.com/docs/extensions/develop/concepts/native-messaging)
and [Firefox native messaging](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/Native_messaging).
It accepts status, add, quality check, video and audio requests from the registered extension IDs.
It has no network listener. To remove it, remove the extension in the
browser and run `python3 browser/install.py --uninstall --browser chrome`
with the same browser selection you used for installation.

## Command line on Ubuntu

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

## Download in the background

From `engine/`, check the queue first. **Starting the daemon starts any
already queued jobs.** Paused and failed jobs wait for an explicit resume.

```sh
cargo run -- queue
cargo run -- start --jobs 2
cargo run -- status
cargo run -- add 'https://example.org/' background.html
cargo run -- watch
```

The daemon stays active when the terminal closes and picks up new work as
slots become available. `watch` refreshes every half second and estimates
speed and ETA from bytes received since you began watching. Ctrl+C exits the
viewer and leaves the daemon running.

Use the ID from `list` in place of 1. Wait for the status to reach
`Paused` before resuming.

```sh
cargo run -- pause 1
cargo run -- list
cargo run -- resume 1
cargo run -- stop
```

With the daemon running, `add` and `resume` return after queuing the job.
Relative outputs use the directory where you ran `add`. The daemon honors
priority and uses your saved job limit unless you pass `--jobs` (1–16).
`stop` waits for active jobs to pause and leaves waiting jobs queued.
Resuming a paused job after restarting requires `resume ID`. Files without a
strong validator may need to restart from zero. Direct URL downloads and
`refresh` still run in the calling terminal outside the daemon's job limit.

Use `cargo run -- daemon` to keep the service attached for diagnostics.
Only one CLI queue runner (`run` or `daemon`) can own a state directory.
SIGINT and SIGTERM both trigger graceful shutdown. After a crash, the next
startup recovers the stale socket and marks abandoned jobs paused.

### Optional startup at login

To let systemd manage LinuxIDM, first stop any manually started daemon.
From the repository root, build and install the user service with these
commands. Enabling the service starts queued downloads immediately.

```sh
cargo build --release --locked --manifest-path engine/Cargo.toml
install -Dm755 engine/target/release/linuxidm ~/.local/bin/linuxidm
install -Dm644 packaging/systemd/linuxidm.service ~/.config/systemd/user/linuxidm.service
systemctl --user daemon-reload
systemctl --user enable --now linuxidm.service
```

Use `systemctl --user status linuxidm.service` to inspect the service,
`journalctl --user -u linuxidm.service` for logs and
`systemctl --user disable --now linuxidm.service` to stop it and disable
automatic startup. The service and CLI must use the same state directory.

### Local control API

The CLI connects to `control.sock` in the LinuxIDM state directory. The
directory must be owned by the current user and private (mode 700). The
socket has mode 600. Both ends check the peer's user ID. No TCP port is
opened for control.

Send one newline-terminated JSON object per Unix stream connection
(up to 64 KiB). Read one newline-terminated JSON reply. For example,
`{"cmd":"status"}` returns a reply like
`{"result":"status","pid":1234,"jobs":2}`, where `jobs` is the concurrency
limit. Use `{"cmd":"list"}` for job snapshots. Other commands include
`stop`, `errors`, `pause`, `resume`, `cancel` and `add`. Job controls and
`errors` take an integer `id`. An add request looks like this.

```json
{"cmd":"add","url":"https://example.org/","output":"/home/me/page.html","connections":1,"priority":0}
```

Use an absolute output path. Linux filenames that cannot be represented as
UTF-8 use a JSON array of bytes. Errors return `{"result":"error","message":"…"}`.
The CLI falls back to the local manager when the daemon is absent. If a
connection fails after sending a request, check `list` before retrying.

## Manage downloads in the foreground

With the daemon stopped, the original URL command starts immediately and records its result in history.
Use `add` to queue work without starting it. These commands run from `engine/`.

```sh
cargo run -- add 'https://example.com/' first.html
cargo run -- add 'https://example.org/' second.html --priority 5
cargo run -- queue
cargo run -- run --jobs 2
cargo run -- history
```

The foreground runner takes the highest priority first, breaking ties by
oldest job ID. Priority defaults to 0. A runner handles up to two files at a
time by default. Set `--jobs` from 1 to 16 to change that limit. Each file
has its own `--connections` limit. A failed job frees its slot and the runner
continues until the queue is empty. It returns a failure code if any job failed.
Queued jobs persist while the runner is closed.

In a second terminal, use the numeric ID shown by `list` in place of 1.

```sh
cargo run -- list
cargo run -- pause 1
cargo run -- resume 1
cargo run -- cancel 1
cargo run -- errors 1
```

- `list` shows all jobs and their latest byte counts. `queue` shows waiting
  jobs. `history` shows completed, failed and cancelled jobs.
- `pause` stops a queued or running job. Wait for `Paused` before resuming.
  `resume` runs a queued, paused or failed job immediately in that terminal.
- `cancel` closes a job permanently. It leaves any resumable partial files in
  place. Cancelling never deletes completed files.
- Ctrl+C stops the foreground runner and pauses active transfers. After a
  worker crash, reopening the manager marks abandoned jobs paused. A file
  without a strong validator must restart at zero.
- `errors` lists past failed attempts with Unix timestamps. A later successful
  retry preserves those errors under the same ID.

### Replace an expired URL

For a paused or failed job with a partial file, obtain a fresh direct link to
the same file. Keep the original output name and both partial files in place.
From `engine/`, replace the example ID and URL below.

```sh
cargo run -- refresh 6 'https://example.org/new-download-link'
```

LinuxIDM checks the known total size and requires range support and a strong
ETag on the replacement. It downloads every saved byte range again to compare
with the local file, skipping gaps in segmented files. **This verification
uses bandwidth equal to the saved bytes.** Together with the remaining bytes,
expect roughly a full file transfer. Verification streams through a small
buffer and does not create a second copy.

If verification fails, the original URL and partial files remain intact.
On success LinuxIDM updates the same job and immediately resumes its missing
ranges. If the new link later stops serving that version, the engine keeps the
partial data instead of truncating it. Use `resume 6` to retry a temporary
failure or `refresh 6` with another fresh link if necessary.

### Storage and library

The database is `$XDG_STATE_HOME/linuxidm/downloads.sqlite3`, defaulting to
`~/.local/state/linuxidm/downloads.sqlite3`. Newly created state directories
and databases are private to the user. Paths are stored as absolute paths.
Unfinished and failed jobs keep the full URL in plaintext for retries, which
may include signed query parameters. Completing or cancelling clears the full
URL from the row. History retains the source without user credentials, query
parameters or fragments. Use a private state directory.

`engine/src/lib.rs` exports `DownloadManager`, `Job`, `Status` and the underlying
`download` function. Library users choose the state directory by passing it
to `DownloadManager::open`. The CLI installs SIGINT and SIGTERM handlers separately.

## Parallel downloads

From `engine/`, pass a connection limit from 1 to 16 to override the saved default.

```sh
cargo run -- 'https://proof.ovh.net/files/100Mb.dat' parallel.bin --connections 8
```

For a new download with multiple connections, LinuxIDM requests one byte to
check range support, total size and a strong ETag. If the server ignores the
range or cannot provide a usable validator and size, the engine falls back
to a single transfer. A server may throttle parallel requests. Higher limits
can increase overhead and do not guarantee higher speeds.

### Adaptive connections

For direct files that support byte ranges, LinuxIDM starts with up to two
requests. It avoids splitting small files into pieces smaller than 1 MiB.
The controller measures the total bytes written per second, excluding bytes
saved on earlier attempts. At 8 MiB/s or faster it can take its first sample
after 250 ms and test an extra request for 500 ms. Slower links get a full
second for the first sample and two seconds per trial. Trials require enough
remaining data. A gain of at least 10% keeps the extra slot. If
the gain is smaller, the target drops back and new trials wait eight seconds.

Slow response headers, transient errors or sustained loss of speed can
halve the target. With two slots, if one request retries while the other
makes progress, LinuxIDM can keep both slots and pause growth for eight
seconds. Another failure during that pause reduces the target to one.
Active requests may finish while the count drops. New
trials pause near the configured speed cap. A shared cooldown takes priority
over scaling and forces serial requests when it ends.

The desktop row and `linuxidm watch` show the service's live request count
and the job's limit, such as `3/8`. These are concurrent HTTP requests.
The transport may share a physical connection between requests. Each job
adapts independently. Video extraction and streaming use their own settings.

Turn off **Adaptive connections** to start with the full limit when
possible. Server rate limits and range checks still apply. From the project
root, try a local server that deliberately returns 429 on the fourth concurrent
request. This test uses an isolated queue with default settings and verifies
all 32 MiB before cleaning up.

```sh
cargo build --locked --manifest-path engine/Cargo.toml
python3 engine/adaptive_demo.py
```

### Dynamic range redistribution

Workers write to separate parts of the same partial file. When a connection
becomes idle, it takes a waiting range first. If none are waiting, LinuxIDM
finds the largest eligible unfinished range, closes its request and splits
the unwritten part in half. Both halves use the same file version. Bytes
already written stay in place and count toward progress once.

This happens automatically on range downloads with at least two connections.
Each new half must be at least 1 MiB. A file can have up to 96 pieces, with
at most the selected number of connections active. A worker that needed a
retry keeps ownership of its range for the rest of the attempt. Extra
requests can add overhead on high-latency links.

Try the local demo from the repository root. It starts a temporary server
and a separate queue, stalls one response after 512 KiB and checks the
replacement requests and every byte in the resulting 6 MiB file.

```sh
cargo build --locked --manifest-path engine/Cargo.toml
python3 engine/redistribution_demo.py
```

### Automatic recovery

Direct HTTP and HTTPS downloads retry automatically. When all requests for a
file are waiting, its desktop row and `linuxidm list` or `linuxidm watch`
show the reason, attempt and countdown. The job still occupies a download
slot. You can pause or cancel it during the wait. A foreground CLI download
prints the delay when it schedules each retry.

- Dropped connections, timeouts and incomplete responses get up to six
  retries after 1, 2, 4, 8, 16 and 32 seconds. These are waits between
  requests. Connection and read timeouts add to the elapsed time.
- Temporary HTTP errors (408, 429, 500, 502, 503 and 504) have a separate
  three-retry limit with waits of 1, 2 and 4 seconds. The server may extend
  a wait with a numeric or HTTP-date `Retry-After` header. An invalid delay
  or one over 60 seconds stops automatic retries.
- An individual transfer or range regains its retries after advancing at
  least 1 MiB past its previous reset point. Downloading the same prefix
  repeatedly cannot reset the count. Resume still requires a strong ETag
  and range support.
- HTTP 401, 403 and 404, disk errors and file version mismatches stop
  immediately. Check the error before retrying. An expired link may need
  **Refresh download URL**.

Run a four-second local demonstration from the repository root. It uses a
temporary queue, drops a transfer halfway through, returns HTTP 503 with a
dated retry deadline, then checks the resume requests and every output byte.

```sh
cargo build --locked --manifest-path engine/Cargo.toml
python3 engine/recovery_demo.py
```

### Rate limits and integrity

On HTTP 429, HTTP 503 or another retryable response with `Retry-After`,
ranges of the same file share a cooldown. Active requests can finish.
The remaining ranges wait for the longest applicable delay and then run
one at a time, with up to three consecutive shared retries. If the download
stops, rerun the original command with `--connections 1` to resume
conservatively from the saved ranges.

LinuxIDM checks each response's bounds and file version, then verifies coverage,
length and each segment's SHA-256 against the bytes read back from disk.
These local checks do not authenticate the publisher's original file.

### Compare speeds

From the project root, run a short comparison with Python 3.11+, GNU time
(`/usr/bin/time`) and Cargo. The script builds the release CLI and uses a
temporary local server and isolated queues. No public download is needed.

```sh
python3 engine/benchmark.py --size-mib 8 --rate 8
```

This compares adaptive and fixed limits with installed copies of curl, wget
and aria2c. It tests clean transfers and a dropped response, checks every
file against the original SHA-256 and reports speed, CPU time and peak memory.
See [benchmark results and options](engine/BENCHMARKS.md) for the full run.

To compare LinuxIDM limits of 1, 2, 4 and 8 on your own network, supply a
stable direct URL. This downloads the file **four times** (about 400 MB for
this example) and checks the copies against the first download. The server
may limit requests or force single-stream fallback.

```sh
python3 engine/benchmark.py 'https://proof.ovh.net/files/100Mb.dat'
```

For a synthetic test with a simulated 8 MiB/s limit per request, run

```sh
cargo test --manifest-path engine/Cargo.toml --offline --lib benchmark_connections -- --ignored --nocapture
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
range's exclusive end offset, progress and SHA-256. LinuxIDM saves this map
every 16 MiB, on a handled interruption and at completion. After an abrupt
exit it may fetch uncheckpointed bytes again. The engine still reads older
equal-sized layouts. On resume, it validates the saved ranges before sharing
remaining work across up to `--connections` workers.

- Resume needs a strong ETag and HTTP range support. Without a strong ETag,
  LinuxIDM warns that it will restart from zero and discards incomplete data
  when it exits normally or handles Ctrl+C.
- LinuxIDM sends `Range` and `If-Range` together. A matching HTTP 206 response
  lets the engine append the remainder. It checks the byte boundaries, total,
  redirect target and any returned ETag before writing. A full 200 response
  restarts the file. HTTP 416 triggers a fresh full request.
- A mismatched or missing sidecar, an unrelated partial file, or a concurrent
  writer stops the download. Choose another output name to start separately.
- See [Automatic recovery](#automatic-recovery) for retry limits and delays.
- Terminal progress includes saved bytes in the percentage. Speed and ETA use
  only the current attempt. Unknown sizes show bytes and speed.
- After a complete transfer, LinuxIDM syncs the data, creates the destination
  using a hard link without overwriting an existing file, then removes the
  temporary files. An abrupt shutdown may leave files to inspect manually.

## Verify

With FFmpeg installed, run `cargo build --locked --manifest-path engine/Cargo.toml`
and `python3 -B browser/test_video.py` from the repository root. This tests
automatic startup, size estimates, stream resume across service restart and
the saved audio and video tracks with an isolated temporary queue. The
YouTube case simulates the watch-page response and uses synthetic local
media. When yt-dlp is installed it handles the transfer from localhost.

Run `node --test browser/test.cjs` from the repository root for the extension
tests. The engine test suite also exercises the native host with an isolated
state directory, including malformed frames, URL restrictions and duplicates.

The desktop crate has its own lockfile. Run `cargo test --locked
--manifest-path desktop/Cargo.toml` from the repository root to check
offline job controls and the shared queue.

From `engine/` after fetching dependencies, run

```sh
cargo fmt --check
cargo clippy --offline --all-targets -- -D warnings
cargo test --offline
```

The CLI HTTP tests use a temporary server on 127.0.0.1. They exercise error
responses, truncated bodies, binary and chunked downloads and retrying a
dropped connection. The daemon tests use isolated temporary state directories
and exercise detached startup, socket recovery, live progress, independent
clients, scheduling and shutdown. In an environment that blocks local sockets, run
`cargo test --offline --lib` for in-memory HTTP tests, including
resume after reopening, a simulated connection reset and SIGINT handling.
