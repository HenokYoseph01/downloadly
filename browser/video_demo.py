#!/usr/bin/env python3
"""Serve a synthetic four-second video in three formats on localhost."""
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import shutil
import subprocess
import tempfile


def generate(folder):
    def ffmpeg(*args):
        subprocess.run(
            ["ffmpeg", "-nostdin", "-v", "error", *args], cwd=folder, check=True
        )

    # One test pattern, two resolutions and a silent stereo track.
    ffmpeg(
        "-f", "lavfi", "-i", "testsrc2=s=640x360:r=15",
        "-f", "lavfi", "-i", "anullsrc=r=44100:cl=stereo",
        "-t", "4", "-map", "0:v", "-map", "0:v", "-map", "1:a",
        "-s:v:1", "320x180", "-c:v", "libx264", "-threads", "2",
        "-g", "15", "-preset", "ultrafast", "-b:v:0", "400k",
        "-b:v:1", "160k", "-c:a", "aac", "pattern.mp4",
    )
    ffmpeg(
        "-i", "pattern.mp4", "-map", "0", "-c", "copy", "-seg_duration", "1",
        "-adaptation_sets", "id=0,streams=v id=1,streams=a", "-f", "dash", "dash.mpd",
    )
    ffmpeg(
        "-i", "pattern.mp4", "-map", "0:v:0", "-map", "0:a",
        "-map", "0:v:1", "-map", "0:a", "-c", "copy", "-hls_time", "1",
        "-hls_playlist_type", "vod", "-var_stream_map", "v:0,a:0 v:1,a:1",
        "-master_pl_name", "hls.m3u8", "-f", "hls", "variant%v.m3u8",
    )
    (folder / "index.html").write_text("""<!doctype html>
<meta charset="utf-8"><title>LinuxIDM video test</title>
<link rel="icon" href="data:,">
<style>body{font:16px/1.6 system-ui;margin:4em auto;max-width:640px}video{width:100%}</style>
<h1>LinuxIDM video test</h1>
<video muted controls loop src="pattern.mp4"></video>
<p>Hover over the test pattern and choose <b>Download video</b>.
The floating button is on by default.</p>
<p>For HLS or DASH, click <b>Check quality</b>. Choose 360p, 180p or audio only,
then click <b>Download</b>. The audio track is silent.</p>
<p>Downloading starts all queued jobs by default. You can turn this off in preferences.</p>
<p>For desktop testing, right-click to copy a link.</p>
<a href="hls.m3u8">HLS stream</a> · <a href="dash.mpd">DASH stream</a> ·
<a href="pattern.mp4">Direct MP4</a>
""", encoding="utf-8")


def main():
    if not all(shutil.which(tool) for tool in ("ffmpeg", "ffprobe")):
        raise SystemExit("Install FFmpeg first. On Ubuntu run sudo apt install ffmpeg")
    with tempfile.TemporaryDirectory() as folder:
        generate(Path(folder))
        handler = partial(SimpleHTTPRequestHandler, directory=folder)
        with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
            url = f"http://127.0.0.1:{server.server_port}"
            print(f"Open {url}/ in your browser or paste {url}/hls.m3u8 into LinuxIDM.")
            print("If jobs stay queued, click Start service in the LinuxIDM desktop app.")
            print("Keep this terminal open until the download finishes. Press Ctrl+C to stop.", flush=True)
            try:
                server.serve_forever()
            except KeyboardInterrupt:
                pass


if __name__ == "__main__":
    main()
