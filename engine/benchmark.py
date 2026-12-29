"""Compare LinuxIDM concurrency settings against one stable, public file."""
import argparse
import hashlib
from pathlib import Path
import subprocess
import tempfile
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("url", help="Direct HTTP(S) file URL, downloaded four times")
args = parser.parse_args()
root = Path(__file__).resolve().parent
subprocess.run(["cargo", "build", "--locked", "--release"], cwd=root, check=True)
binary = root / "target/release/linuxidm"
baseline = None
with tempfile.TemporaryDirectory(prefix="linuxidm-") as tmp:
    for limit in (1, 2, 4, 8):
        path = Path(tmp) / "download"
        start = time.monotonic()
        subprocess.run([binary, args.url, path, "--connections", str(limit)], check=True)
        elapsed = time.monotonic() - start
        with path.open("rb") as file:
            digest = hashlib.file_digest(file, "sha256").digest()
        if baseline is None:
            baseline = digest
        elif digest != baseline:
            raise SystemExit(f"Checksum differs from single download at {limit} connections")
        speed = path.stat().st_size / (1024**2 * elapsed)
        print(f"limit={limit} elapsed={elapsed:.3f}s throughput={speed:.2f} MiB/s", flush=True)
        path.unlink()
print("All four files have identical SHA-256 checksums.")
