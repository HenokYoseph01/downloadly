"""End-to-end video check using FFmpeg, localhost and a temporary LinuxIDM queue."""
from collections import Counter
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import json
import os
import struct
import subprocess
import tempfile
import threading
import time

from video_demo import generate

BIN = Path(__file__).resolve().parents[1] / "engine/target/debug"
ORIGIN = "chrome-extension://njkgfhdgjgdkacnhmlpiookockbjnlia/"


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
        return subprocess.check_output([BIN / "linuxidm", *args], env=env, text=True, timeout=12)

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
            for name, height in [("hls-360p.mkv", 360), ("dash-180p.mkv", 180),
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
            print("Verified automatic startup, sizes, HLS resume across restart, DASH and audio.")
        finally:
            release.set()
            if host(cmd="status")["online"]:
                cli("stop")
            server.shutdown()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        run(Path(directory))
