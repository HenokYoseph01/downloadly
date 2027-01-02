"""Compare verified file downloads locally, or repeat the original public URL test."""
import argparse
from contextlib import closing, nullcontext, suppress
import hashlib
import json
import os
from pathlib import Path
import random
import shutil
import signal
import sqlite3
import statistics
import subprocess
import tempfile
import time
from urllib.parse import urlsplit

from benchmark_server import MIB, serve

ROOT = Path(__file__).resolve().parent
TOOLS = ("linuxidm", "fixed", "curl", "wget", "aria2c")
SCENARIOS = ("parallel", "shared", "drop", "fast")


def options():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("url", nargs="?", help="Optional stable HTTP(S) file. Downloads it once per case.")
    parser.add_argument("--limits", nargs="+", type=int, metavar="N",
                        help="Ceilings from 1 to 16 (local 1/4/8/16, URL 1/2/4/8)")
    parser.add_argument("--tools", choices=TOOLS, nargs="+", help="linuxidm is adaptive, fixed disables scaling")
    parser.add_argument("--scenarios", nargs="+", choices=SCENARIOS,
                        help="Local tests only (default parallel and drop)")
    parser.add_argument("--size-mib", type=int, default=32, help="Local payload size (default 32)")
    parser.add_argument("--rate", type=int, default=4, help="Local MiB/s per stream or shared (default 4)")
    parser.add_argument("--repeat", type=int, default=1, help="Rounds per case, report medians")
    parser.add_argument("--timeout", type=int, default=180, help="Seconds per run")
    parser.add_argument("--json", type=Path, help="New file for individual results")
    parser.add_argument("--binary", type=Path, help="Existing LinuxIDM executable instead of building")
    args = parser.parse_args()
    if args.url:
        parsed = urlsplit(args.url)
        if parsed.scheme not in ("http", "https") or not parsed.hostname or args.scenarios:
            parser.error("Use a direct HTTP(S) URL without --scenarios")
    args.limits = args.limits or ([1, 2, 4, 8] if args.url else [1, 4, 8, 16])
    args.scenarios = ["remote"] if args.url else list(dict.fromkeys(args.scenarios or ["parallel", "drop"]))
    if not all(1 <= n <= 16 for n in args.limits):
        parser.error("Connection limits must be 1 to 16")
    if not (1 <= args.size_mib <= 512 and min(args.repeat, args.rate, args.timeout) > 0):
        parser.error("Use 1-512 MiB and positive rate, repeat and timeout values")
    if args.json and (args.json.exists() or not args.json.parent.is_dir()):
        parser.error("Choose a new results path")
    if not Path("/usr/bin/time").is_file():
        parser.error("Install GNU time to measure CPU and peak memory")
    requested = args.tools
    tools = requested or (["linuxidm"] if args.url else TOOLS)
    args.tools = []
    for tool in dict.fromkeys(tools):
        if tool in ("linuxidm", "fixed") or shutil.which(tool):
            args.tools.append(tool)
        elif requested:
            parser.error(f"Missing executable: {tool}")
        else:
            print(f"Skipping missing executable: {tool}")
    if not args.tools:
        parser.error("No requested tools available")
    return args


def cases(tools, limits):
    for tool in tools:
        if tool in ("curl", "wget"):
            yield tool, 1
            continue
        for n in dict.fromkeys(limits):
            if n == 1 and tool == "fixed" and "linuxidm" in tools:
                continue  # Identical single-stream path.
            yield tool, n


def command(tool, limit, url, path, binary):
    if tool == "curl":
        return ["curl", "-q", "-fsSL", "--retry", "3", "--retry-all-errors", "--retry-delay", "1",
                "-o", path, url]
    if tool == "wget":
        return ["wget", "--no-config", "--no-hsts", "-q", "--tries=4", "--waitretry=1", "-O", path, url]
    if tool == "aria2c":
        return ["aria2c", "--no-conf", "--quiet", "--file-allocation=none", "--min-split-size=1M",
                "--max-tries=4", "--retry-wait=1", "-x", str(limit), "-s", str(limit),
                "-d", path.parent, "-o", path.name, url]
    return [binary, url, path, "--connections", str(limit)]


def prepare(binary, folder, env, adaptive):
    # Initialize a fresh database using the release CLI before starting the clock.
    subprocess.run([binary, "list"], cwd=folder, env=env, stdout=subprocess.DEVNULL, check=True)
    with closing(sqlite3.connect(folder / "linuxidm" / "downloads.sqlite3")) as db, db:
        db.execute(
            "INSERT INTO preferences(id,settings) VALUES(1,?)",
            (json.dumps({"adaptive_connections": adaptive}),),
        )


def trial(args, tool, n, scenario, data, expected):
    with tempfile.TemporaryDirectory(prefix="linuxidm-bench-") as tmp:
        folder = Path(tmp).resolve()
        env = dict(os.environ, XDG_STATE_HOME=str(folder), LC_ALL="C")
        if not args.url:
            env.update(NO_PROXY="*", no_proxy="*")
        if tool in ("linuxidm", "fixed"):
            prepare(args.binary, folder, env, tool == "linuxidm")
        path = folder / "payload.bin"
        metrics = folder / "metrics"
        result = dict(scenario=scenario, tool=tool, limit=n)
        with (nullcontext() if args.url else serve(data, scenario, args.rate)) as server:
            cmd = command(tool, n, args.url or server.url, path, args.binary)
            # Keep range fallback and retry messages visible for public URLs.
            stderr = None if args.url and tool in ("linuxidm", "fixed") else subprocess.PIPE
            start = time.monotonic()
            proc = subprocess.Popen(
                ["/usr/bin/time", "-o", metrics, "-f", "%U %S %M", *cmd],
                cwd=folder, env=env, stdout=subprocess.PIPE, stderr=stderr,
                start_new_session=True,
            )
            try:
                # Wait on pipe EOF, avoiding the polling delay of wait(timeout).
                proc.communicate(timeout=args.timeout)
                code = proc.returncode
            except BaseException as exc:
                # Kill the timer and its downloader before removing the temporary queue.
                with suppress(ProcessLookupError):
                    os.killpg(proc.pid, signal.SIGKILL)
                proc.communicate()
                if isinstance(exc, subprocess.TimeoutExpired):
                    return dict(result, error="timeout")
                raise
            seconds = time.monotonic() - start
            if server:
                result.update(requests=server.requests, peak=server.peak, drops=server.drops)
        if code or not path.is_file():
            return dict(result, error=f"exit {code}" if code else "missing output")
        if scenario == "drop" and not result["drops"]:
            return dict(result, error="no drop injected")
        with path.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        if expected is not None and digest != expected:
            return dict(result, error="SHA-256 mismatch")
        user, system, rss = metrics.read_text().strip().split()
        size = path.stat().st_size
        return dict(result, seconds=seconds, mib_s=size / MIB / seconds,
                    cpu_s=float(user) + float(system), rss_mib=int(rss) / 1024,
                    bytes=size, sha256=digest)


def report(rows):
    print("\nScenario   Client      Cap  OK/runs    Sec    MiB/s   CPU s  RSS MiB  GETs  Peak")
    for key in dict.fromkeys((r["scenario"], r["tool"], r["limit"]) for r in rows):
        group = [r for r in rows if (r["scenario"], r["tool"], r["limit"]) == key]
        valid = [r for r in group if "error" not in r]
        scenario, tool, n = key
        label = f"{scenario:10} {tool:10} {n:4}  {len(valid):2}/{len(group):<3}"
        if not valid:
            print(label, "    failed")
            continue

        def median(field):
            return statistics.median(r[field] for r in valid)

        counters = f"{median('requests'):5g} {median('peak'):5g}" if "peak" in valid[0] else "    -     -"
        print(f"{label} {median('seconds'):6.3f} {median('mib_s'):8.2f} "
              f"{median('cpu_s'):7.2f} {median('rss_mib'):8.1f} {counters}")


def main():
    args = options()
    if "linuxidm" in args.tools or "fixed" in args.tools:
        if not args.binary:
            subprocess.run(["cargo", "build", "--locked", "--release", "--bin", "linuxidm"],
                           cwd=ROOT, check=True)
            args.binary = ROOT / "target/release/linuxidm"
        args.binary = args.binary.resolve(strict=True)
    data = None if args.url else random.Random(64).randbytes(args.size_mib * MIB)
    expected = None if args.url else hashlib.sha256(data).hexdigest()
    jobs = [(s, t, n) for s in args.scenarios for t, n in cases(args.tools, args.limits)]
    rows = []
    print(f"{len(jobs) * args.repeat} downloads, {'external URL' if args.url else 'local server'}", flush=True)
    for index in range(args.repeat):
        order = jobs.copy()
        # Keep the original URL mode anchored to the first requested limit.
        if not args.url or index:
            random.Random(index).shuffle(order)
        for scenario, tool, n in order:
            row = trial(args, tool, n, scenario, data, expected)
            row["round"] = index + 1
            rows.append(row)
            if "error" in row:
                status = row["error"]
            else:
                expected = row["sha256"]
                status = f"{row['mib_s']:.2f} MiB/s"
            print(f"[{len(rows)}/{len(jobs)*args.repeat}] {scenario} {tool} x{n}: {status}", flush=True)
    rows.sort(key=lambda row: jobs.index((row["scenario"], row["tool"], row["limit"])))
    report(rows)
    if args.json:
        with args.json.open("x") as file:
            json.dump(dict(rate=None if args.url else args.rate, results=rows), file, indent=2)
    if any("error" in r for r in rows):
        raise SystemExit("Some downloads failed. Only verified runs are included in medians.")
    if args.url:
        print("All outputs match the first download's SHA-256." if len(rows) > 1
              else "One remote file downloaded. No reference for a comparison.")
    else:
        print("All downloads verified with SHA-256.")


if __name__ == "__main__":
    main()
