"""End-to-end video check using FFmpeg, localhost and a temporary LinuxIDM queue."""
from collections import Counter
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import json
import os
import shutil
import struct
import subprocess
import tempfile
import threading
import time

from video_demo import generate

BIN = Path(__file__).resolve().parents[1] / "engine/target/debug"
ORIGIN = "chrome-extension://njkgfhdgjgdkacnhmlpiookockbjnlia/"


def youtube_fixture(home, media, env, url):
    # No YouTube requests. Substitute the watch-page response and serve our
    # own tracks over localhost, using the real yt-dlp transfer when installed.
    for name, track in [("video.mp4", "0:v:0"), ("audio.m4a", "0:a:0")]:
        subprocess.run(["ffmpeg", "-v", "error", "-i", media / "pattern.mp4",
                        "-map", track, "-c", "copy", media / name], check=True)
    tool = Path.home() / ".local/lib/linuxidm/yt-dlp-env/bin/yt-dlp"
    env["REAL_YTDLP"] = str(tool) if tool.is_file() else shutil.which("yt-dlp") or ""
    env["PATH"] = str(home) + os.pathsep + env["PATH"]
    env["LOCAL_MEDIA"] = url
    helper = home / "yt-dlp"
    helper.write_text("""#!/usr/bin/env python3
import json, os, subprocess, sys
from pathlib import Path
media = Path.home() / "sample"
args = sys.argv[1:]
if "--dump-single-json" in args:
    assert args[-1] == "https://youtu.be/Test_123-45"
    formats = []
    for code, name in [("140","audio.m4a"), ("134","video.mp4")]:
        audio = code == "140"
        formats.append(dict(format_id=code, ext=name.split(".")[1], protocol="https",
                            url=os.environ["LOCAL_MEDIA"]+"/"+name, filesize=(media/name).stat().st_size,
                            height=None if audio else 360, acodec="aac" if audio else "none",
                            vcodec="none" if audio else "h264"))
    data = json.dumps(dict(id="Test_123-45", title="Pattern / 1.2 አማርኛ", extractor="generic", extractor_key="Generic",
                           availability="public", live_status="not_live", duration=4, formats=formats))
    real = os.environ["REAL_YTDLP"]
    if real:
        # Include the selected formats and derived fields that the real
        # extractor adds to a --dump-single-json response.
        subprocess.run([real, *args[:-2], "--load-info-json", "-"], input=data, text=True, check=True)
    else:
        print(data)
else:
    assert "--load-info-json" in args and args[-2:] == ["-o","-"]
    real = os.environ["REAL_YTDLP"]
    if real:
        os.execv(real, [real, *args])
    info = json.load(sys.stdin)
    code = args[args.index("-f")+1]
    track = next(t for t in info["formats"] if t["format_id"] == code)
    sys.stdout.buffer.write((media / track["url"].split("/")[-1]).read_bytes())
""")
    helper.chmod(0o700)


def run(home):
    downloads = home / "Downloads"
    downloads.mkdir()
    media = home / "sample"
    media.mkdir()
    generate(media)
    env = dict(os.environ, HOME=str(home), XDG_STATE_HOME=str(home),
               XDG_CONFIG_HOME=str(home), NO_PROXY="*", no_proxy="*")
    counts = Counter()
    blocked = threading.Event()
    release = threading.Event()

    class Server(SimpleHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            counts[self.path] += 1
            if self.path == "/variant01.ts" and not release.is_set():
                blocked.set()
                release.wait(10)
                return
            super().do_GET()

    def cli(*args):
        return subprocess.check_output([BIN / "linuxidm", *args], env=env, cwd=downloads, text=True, timeout=12)

    def host(**message):
        data = json.dumps(message).encode()
        result = subprocess.check_output(
            [BIN / "linuxidm-browser", ORIGIN], env=env, timeout=30,
            input=struct.pack("=I", len(data)) + data,
        )
        assert len(result) == struct.unpack("=I", result[:4])[0] + 4
        reply = json.loads(result[4:])
        assert reply["ok"], reply
        return reply

    def wait_for(status, count):
        for _ in range(100):
            if cli("list").count(status) == count:
                return
            time.sleep(0.1)
        raise AssertionError(cli("list"))

    with ThreadingHTTPServer(("127.0.0.1", 0), partial(Server, directory=media)) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        url = f"http://127.0.0.1:{server.server_port}"
        youtube_fixture(home, media, env, url)
        hls, dash = url + "/hls.m3u8", url + "/dash.mpd"
        try:
            options = host(cmd="probe", url=dash)["options"]
            assert [o["height"] for o in options] == [360, 180, 0]
            assert options[0]["bytes"] > options[1]["bytes"] > 0
            assert not host(cmd="status")["online"]
            job = host(cmd="video", url=hls, height=360)
            assert job["online"] and blocked.wait(6)
            cli("pause", str(job["id"]))
            wait_for("Paused", 1)
            assert not (downloads / "hls-360p.mkv").exists()
            release.set()
            cli("stop")
            cli("start")
            cli("resume", str(job["id"]))
            wait_for("Completed", 1)
            assert counts["/variant00.ts"] == 1, counts
            assert counts["/variant01.ts"] == 2, counts
            host(cmd="audio", url=hls)
            host(cmd="audio", url=dash)
            host(cmd="video", url=dash, height=180)
            host(cmd="audio", url=url + "/pattern.mp4")
            wait_for("Completed", 5)
            watch = "https://www.youtube.com/watch?v=Test_123-45&list=ignore"
            details = host(cmd="probe", url=watch)
            assert details["title"] == "Pattern - 1.2 አማርኛ", details
            options = details["options"]
            assert [o["height"] for o in options] == [360, 0]
            host(cmd="video", url=watch, height=360, title=details["title"])
            assert cli("qualities", watch).splitlines()[0].startswith("360p")
            assert "Queued" in cli("add-video", watch, "audio")
            wait_for("Completed", 7)
            if env["REAL_YTDLP"]:
                assert counts["/video.mp4"] and counts["/audio.m4a"], counts
            for name, height in [("hls-360p.mkv", 360), ("dash-180p.mkv", 180),
                                 ("Pattern - 1.2 አማርኛ.mkv", 360), ("Pattern - 1.2 አማርኛ.mka", None),
                                 ("hls.mka", None), ("dash.mka", None), ("pattern.mka", None)]:
                data = subprocess.check_output([
                    "ffprobe", "-v", "error", "-show_entries", "stream=codec_type,height",
                    "-of", "json", downloads / name,
                ])
                tracks = json.loads(data)["streams"]
                assert any(t["codec_type"] == "audio" for t in tracks)
                assert [t["height"] for t in tracks if t["codec_type"] == "video"] == (
                    [height] if height else []
                )
            assert not list((home / "linuxidm").glob("stream-*"))
            print("Verified automatic startup, sizes, HLS resume across restart, DASH, audio and local YouTube fixture.")
        finally:
            release.set()
            if host(cmd="status")["online"]:
                cli("stop")
            server.shutdown()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        run(Path(directory))
