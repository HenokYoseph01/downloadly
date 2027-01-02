"""Watch LinuxIDM adapt to a local server that limits simultaneous requests."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import time

BINARY = Path(__file__).resolve().parent / "target/debug/linuxidm"
CHUNK = 64 * 1024
SIZE = 32 * 1024 * 1024
DATA = (bytes(range(251)) * (SIZE // 251 + 1))[:SIZE]


def main():
    if not BINARY.is_file():
        raise SystemExit("Build LinuxIDM first with cargo build --locked in engine/")
    lock = threading.Lock()
    active = peak = 0
    cooldown = None
    resumed = False
    violations = []

    class Server(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            nonlocal active, peak, cooldown, resumed
            first, last = map(int, self.headers["Range"].removeprefix("bytes=").split("-"))
            if first == last == 0:
                self.serve_range(first, last, 0)
                return
            with lock:
                if cooldown is not None:
                    if time.monotonic() < cooldown or active:
                        violations.append((first, last))
                    if not resumed:
                        print("Cooldown over. Serving one request at a time.", flush=True)
                        resumed = True
                active += 1
                if active > peak:
                    peak = active
                    print(f"Server saw {peak} concurrent requests.", flush=True)
                throttle = active > 3 and cooldown is None
                if throttle:
                    cooldown = time.monotonic() + 2
            try:
                if throttle:
                    self.send_response(429)
                    self.send_header("Retry-After", "2")
                    self.end_headers()
                else:
                    # Simulate independent 1 MiB/s streams, then finish quickly.
                    self.serve_range(first, last, 0.003 if resumed else 0.0625)
            finally:
                with lock:
                    active -= 1

        def serve_range(self, first, last, delay):
            self.send_response(206)
            self.send_header("ETag", '"adaptive-demo"')
            self.send_header("Content-Range", f"bytes {first}-{last}/{SIZE}")
            self.send_header("Content-Length", str(last - first + 1))
            self.end_headers()
            for offset in range(first, last + 1, CHUNK):
                time.sleep(delay)
                self.wfile.write(DATA[offset:min(last + 1, offset + CHUNK)])

    with tempfile.TemporaryDirectory(prefix="linuxidm-adaptive-") as tmp:
        output = Path(tmp) / "sample.bin"
        with ThreadingHTTPServer(("127.0.0.1", 0), Server) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                subprocess.run(
                    [BINARY, f"http://127.0.0.1:{server.server_port}/sample.bin", output],
                    env=dict(os.environ, XDG_STATE_HOME=tmp, NO_PROXY="*", no_proxy="*"),
                    timeout=30, check=True,
                )
            finally:
                server.shutdown()
        if peak != 4 or not resumed or violations or output.read_bytes() != DATA:
            raise SystemExit("Unexpected request pattern or incorrect output.")
        print("Verified all 32 MiB and the server's two-second cooldown.")


if __name__ == "__main__":
    main()
