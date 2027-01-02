"""Run with python3 -B engine/test_benchmark.py. Only uses loopback."""
import http.client
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

import benchmark
from benchmark_server import MIB, serve


class BenchmarkTests(unittest.TestCase):
    def options(self, *args):
        with patch.object(sys, "argv", ["benchmark.py", *args]):
            return benchmark.options()

    def test_one_single_stream_case_and_one_case_per_single_client(self):
        jobs = list(benchmark.cases(benchmark.TOOLS, [1, 4, 4, 8, 16]))
        self.assertEqual(len(jobs), 13)
        self.assertEqual([n for t, n in jobs if t == "fixed"], [4, 8, 16])
        for tool in ("curl", "wget"):
            self.assertEqual([n for t, n in jobs if t == tool], [1])

    def test_url_keeps_the_original_download_count(self):
        args = self.options("https://example.org/large.bin")
        self.assertEqual(args.scenarios, ["remote"])
        self.assertEqual(args.tools, ["linuxidm"])
        self.assertEqual(args.limits, [1, 2, 4, 8])

    def test_one_drop_skips_probe_then_serves_exact_suffix(self):
        data = bytes(range(256)) * 4096
        with serve(data, "drop", 100) as server:
            def request(span):
                client = http.client.HTTPConnection(*server.server_address, timeout=3)
                self.addCleanup(client.close)
                client.request("GET", "/payload.bin", headers={"Range": "bytes=" + span})
                return client.getresponse()

            self.assertEqual(request("0-0").read(), data[:1])
            with self.assertRaises(http.client.IncompleteRead) as dropped:
                request("0-").read()
            prefix = dropped.exception.partial
            self.assertEqual(len(prefix), MIB // 2)
            response = request(f"{len(prefix)}-")
            self.assertEqual(response.status, 206)
            self.assertEqual(response.getheader("Content-Range"), "bytes 524288-1048575/1048576")
            self.assertEqual(prefix + response.read(), data)
            self.assertEqual(server.drops, 1)

    def test_wrong_bytes_and_failed_clients_do_not_receive_speed_scores(self):
        args = self.options("https://example.org/file")
        with tempfile.TemporaryDirectory() as tmp:
            fake = Path(tmp) / "fake"
            for op, error in [('printf abc > payload.bin', "SHA-256 mismatch"), ("exit 7", "exit 7")]:
                fake.write_text("#!/bin/sh\n" + op + "\n")
                fake.chmod(0o700)
                with patch.object(benchmark, "command", return_value=[fake]):
                    row = benchmark.trial(args, "curl", 1, "remote", None, "wrong")
                self.assertEqual(row["error"], error)
                self.assertNotIn("mib_s", row)


if __name__ == "__main__":
    unittest.main()
