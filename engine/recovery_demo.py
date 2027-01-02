"""Exercise automatic recovery with an isolated queue and a loopback server."""
from http.server import BaseHTTPRequestHandler, HTTPServer
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import time

BINARY = Path(__file__).resolve().parent / "target/debug/linuxidm"
DATA = bytes(range(256)) * 8192
PREFIX = len(DATA) // 2
ETAG = '"recovery-demo"'


def main():
    if not BINARY.is_file():
        raise SystemExit("Build LinuxIDM first with cargo build --locked in engine/")
    times = []

    class Server(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            times.append(time.monotonic())
            if len(times) == 1:
                print("Dropping the connection halfway through 2 MiB.", flush=True)
                self.send_response(200)
                self.send_header("Content-Length", str(len(DATA)))
                self.send_header("ETag", ETAG)
                self.end_headers()
                self.wfile.write(DATA[:PREFIX])
                return
            if (self.headers.get("Range") != f"bytes={PREFIX}-"
                    or self.headers.get("If-Range") != ETAG):
                self.send_error(400, "Expected a resume request for the missing bytes")
                return
            if len(times) == 2:
                print("Returning HTTP 503 with a three-second cooldown.", flush=True)
                now = time.time()
                self.send_response_only(503)
                self.send_header("Date", self.date_time_string(now))
                self.send_header("Retry-After", self.date_time_string(now + 3))
                self.end_headers()
                return
            print("Serving only the missing 1 MiB.", flush=True)
            self.send_response(206)
            self.send_header("Content-Range", f"bytes {PREFIX}-{len(DATA)-1}/{len(DATA)}")
            self.send_header("Content-Length", str(len(DATA) - PREFIX))
            self.send_header("ETag", ETAG)
            self.end_headers()
            self.wfile.write(DATA[PREFIX:])

    with tempfile.TemporaryDirectory(prefix="linuxidm-recovery-") as tmp:
        output = Path(tmp) / "recovered.bin"
        with HTTPServer(("127.0.0.1", 0), Server) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                url = f"http://127.0.0.1:{server.server_port}/sample"
                subprocess.run(
                    [BINARY, url, output, "--connections", "1"],
                    env=dict(os.environ, XDG_STATE_HOME=tmp, NO_PROXY="*", no_proxy="*"),
                    check=True, timeout=15,
                )
            finally:
                server.shutdown()
        if (len(times) != 3 or times[1] - times[0] < 1 or times[2] - times[1] < 3
                or output.read_bytes() != DATA):
            raise SystemExit("Incorrect request timing, request count or output.")
        print("Verified both retry delays and all 2 MiB. No saved bytes were requested again.")


if __name__ == "__main__":
    main()
