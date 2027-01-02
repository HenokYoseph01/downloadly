# HTTP download benchmarks

On a 32 MiB transfer limited to 8 MiB/s **per request**, LinuxIDM's
adaptive mode at a limit of eight reduced median completion time by 37%
in both tests below. The baseline is commit `1162d09`. Each cell is the
median of three release CLI runs on the same machine.

| Test | Previous time | Updated time | Previous MiB/s | Updated MiB/s |
| --- | ---: | ---: | ---: | ---: |
| Clean | 2.055 s | 1.297 s | 15.57 | 24.68 |
| One dropped response | 4.060 s | 2.554 s | 7.88 | 12.53 |

Previously, the controller often ran out of data before it could try a
third request. On fast transfers it now samples earlier and tests a new
slot for half a second. When one of two requests is waiting to retry,
the healthy worker can continue taking new ranges. Repeated errors and
server cooldowns still limit concurrency. The engine also skips a
redundant checkpoint when the final write lands on the checkpoint boundary.

## Comparison

The first three numeric speed columns are MiB/s. CPU seconds and peak
resident memory refer to the clean, per-request test. All 117 downloads
passed SHA-256 verification. The LinuxIDM single-stream path is shared by
both modes. A limit is a ceiling, so adaptive runs can use fewer requests.

| Client | Limit | Clean | One drop | Unpaced | CPU s | Peak MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| LinuxIDM single | 1 | 7.95 | 6.36 | 778.83 | 0.08 | 8.6 |
| LinuxIDM adaptive | 4 | 22.40 | 12.57 | 405.06 | 0.10 | 9.2 |
| LinuxIDM adaptive | 8 | 24.68 | 12.53 | 415.20 | 0.10 | 8.9 |
| LinuxIDM adaptive | 16 | 24.43 | 12.49 | 381.88 | 0.10 | 9.0 |
| LinuxIDM fixed | 4 | 30.65 | 15.66 | 395.60 | 0.09 | 9.2 |
| LinuxIDM fixed | 8 | 58.60 | 20.71 | 405.94 | 0.09 | 9.8 |
| LinuxIDM fixed | 16 | 108.25 | 24.67 | 386.83 | 0.07 | 11.4 |
| curl | 1 | 7.98 | 6.29 | 1164.22 | 0.06 | 10.4 |
| wget | 1 | 7.99 | 6.39 | 1366.20 | 0.05 | 4.6 |
| aria2c | 1 | 7.94 | 7.94 | 505.66 | 0.06 | 17.7 |
| aria2c | 4 | 31.10 | 30.94 | 555.06 | 0.08 | 20.0 |
| aria2c | 8 | 59.68 | 60.02 | 634.22 | 0.05 | 24.1 |
| aria2c | 16 | 103.17 | 109.68 | 526.14 | 0.05 | 31.5 |

- With a per-request cap, fixed mode can start all workers immediately.
  At eight it was close to aria2c on clean transfers. After a drop,
  aria2c finished sooner. LinuxIDM waits a second before its first retry.
  The reported times include each client's recovery behavior.
- With **8 MiB/s shared across the whole file**, 15 additional runs
  passed. Single-stream reached 7.81 MiB/s. Adaptive at limits of eight
  and sixteen reached 7.85 and 7.88 MiB/s, with a median peak of three
  server handlers in both cases. Fixed reached 7.92 MiB/s at both limits.
  The extra requests bought little on this link.
- Unpaced runs took less than a tenth of a second. Process startup, disk
  writes, range setup and the Python server affect these results heavily.
  Single-stream was fastest for LinuxIDM here. This local HTTP test does
  not predict performance over the internet, TLS or video extraction.

## Reproduce

Run from the repository root with Python 3.11+, GNU time and Cargo.
The comparison used curl 8.5.0, GNU Wget 1.21.4 and aria2c 1.37.0 on
Ubuntu 24.04. Missing comparison tools are skipped unless explicitly
requested with `--tools`. The desktop app does not need these benchmark tools.

```sh
python3 engine/benchmark.py --rate 8 --scenarios parallel drop fast --repeat 3
python3 engine/benchmark.py --rate 8 --scenarios shared --tools linuxidm fixed --limits 1 8 16 --repeat 3
python3 engine/test_benchmark.py
```

Use `--json results.json` for individual measurements in a new file.
Use `--binary PATH` to compare a previously built LinuxIDM CLI with
the same harness. For the before and after comparison, use
`--tools linuxidm --limits 8 --rate 8 --repeat 3` with each binary.

The script runs clients sequentially in shuffled order each local round,
using a new loopback server, temporary directory and isolated LinuxIDM
queue per trial. The server supports byte ranges and a strong ETag.
The default file is 32 MiB. In `drop`, the server cuts off the first
data response after 512 KiB or halfway through, whichever comes first.
It leaves one-byte probes alone. A trial fails if the drop never happens.

Wall time includes launching the client through GNU time and waiting for
it to exit. Throughput uses the final file size. CPU is user plus system
time with 0.01 s precision per component. RSS is peak resident memory.
These measurements exclude queue setup, the server's CPU and memory,
and the harness's final hash check. Each column reports its own median
over successful trials. A failed trial causes a nonzero script exit.

GETs include probes, retries and range redistribution. Peak counts
concurrent server handlers. A handler may still be closing an abandoned
response when its replacement starts, so peak can exceed the client limit.
