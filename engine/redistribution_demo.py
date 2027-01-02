"""Show two LinuxIDM connections sharing the unwritten tail of a stalled range."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os
from pathlib import Path
import subprocess
import tempfile
import threading

MIB = 1024 * 1024
HALF = 3 * MIB
PREFIX = MIB // 2
DATA = (bytes(range(251)) * (2 * HALF // 251 + 1))[:2 * HALF]
BINARY = Path(__file__).resolve().parent / "target/debug/linuxidm"


def main():
    if not BINARY.is_file():
        raise SystemExit("Build LinuxIDM first with cargo build --locked in engine/")
    with tempfile.TemporaryDirectory(prefix="linuxidm-demo-") as tmp:
        output = Path(tmp) / "demo.bin"
        stalled = threading.Event()
        helpers = []

        class Server(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_GET(self):
                start, last = map(int, self.headers["Range"].removeprefix("bytes=").split("-"))
                end = last + 1
                self.send_response(206)
                self.send_header("ETag", '"demo"')
                self.send_header("Content-Range", f"bytes {start}-{last}/{len(DATA)}")
                self.send_header("Content-Length", str(end - start))
                self.end_headers()
                if (start, end) == (0, HALF):
                    self.wfile.write(DATA[:PREFIX])
                    print("First range stalled after 512 KiB.", flush=True)
                    stalled.set()
                    # Keep the response open until the client replaces it.
                    self.connection.settimeout(10)
                    self.connection.recv(1)
                    return
                if start == HALF:
                    stalled.wait(5)
                    print("Second connection finishing its original range.", flush=True)
                elif end != 1:
                    helpers.append((start, end))
                    print(f"New request for bytes {start} through {last}.", flush=True)
                self.wfile.write(DATA[start:end])

        with ThreadingHTTPServer(("127.0.0.1", 0), Server) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                subprocess.run(
                    [BINARY, f"http://127.0.0.1:{server.server_port}/demo.bin", output,
                     "--connections", "2"],
                    env=dict(os.environ, XDG_STATE_HOME=tmp, NO_PROXY="*", no_proxy="*"),
                    timeout=10, check=True,
                )
            finally:
                server.shutdown()
        middle = PREFIX + (HALF - PREFIX) // 2
        if sorted(helpers) != [(PREFIX, middle), (middle, HALF)] or output.read_bytes() != DATA:
            raise SystemExit("Unexpected range requests or incorrect output.")
        print("Verified all 6 MiB. Both connections shared the remaining 2.5 MiB.")


if __name__ == "__main__":
    main()
