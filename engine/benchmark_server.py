"""Range-capable loopback fixture for benchmark.py. One server per trial."""
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import re
import threading
import time

MIB = 1024 * 1024
CHUNK = 64 * 1024


class Server(ThreadingHTTPServer):
    # A burst of 16 connections shouldn't be throttled by the accept backlog.
    request_queue_size = 64

    def __init__(self, data, scenario, rate):
        super().__init__(("127.0.0.1", 0), Handler)
        self.data = memoryview(data)
        self.scenario = scenario
        self.rate = rate * MIB
        self.lock = threading.Lock()
        self.next_slot = 0
        self.requests = self.active = self.peak = self.drops = 0
        self.url = f"http://127.0.0.1:{self.server_port}/payload.bin"

    def pace(self, deadline, count):
        if self.scenario == "fast":
            return deadline
        if self.scenario == "shared":
            with self.lock:
                self.next_slot = max(time.monotonic(), self.next_slot) + count / self.rate
                deadline = self.next_slot
        else:
            deadline += count / self.rate
        pause = deadline - time.monotonic()
        if pause > 0:
            time.sleep(pause)
        return deadline


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        server = self.server
        size = len(server.data)
        first, end = 0, size
        partial = "Range" in self.headers
        if partial:
            match = re.fullmatch(r"bytes=(\d+)-(\d*)", self.headers["Range"])
            if not match:
                self.send_error(400)
                return
            first = int(match[1])
            if match[2]:
                end = min(size, int(match[2]) + 1)
            if end <= first:
                self.send_error(416)
                return

        with server.lock:
            server.requests += 1
            server.active += 1
            server.peak = max(server.peak, server.active)
            # Drop exactly one data response, never the one-byte range probe.
            drop = server.scenario == "drop" and not server.drops and end - first > 1
            if drop:
                server.drops += 1
        try:
            self.send_response(206 if partial else 200)
            self.send_header("Content-Length", str(end - first))
            self.send_header("ETag", '"linuxidm-benchmark"')
            self.send_header("Accept-Ranges", "bytes")
            if partial:
                self.send_header("Content-Range", f"bytes {first}-{end - 1}/{size}")
            self.end_headers()
            if drop:
                end = first + min(512 * 1024, (end - first) // 2)
            deadline = time.monotonic()
            while first < end:
                piece = server.data[first:min(first + CHUNK, end)]
                deadline = server.pace(deadline, len(piece))
                self.wfile.write(piece)
                first += len(piece)
        except (BrokenPipeError, ConnectionResetError):
            # Clients can abandon a response when splitting a range.
            pass
        finally:
            with server.lock:
                server.active -= 1


@contextmanager
def serve(data, scenario, rate):
    with Server(data, scenario, rate) as server:
        thread = threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()
