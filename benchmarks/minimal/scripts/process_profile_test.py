import argparse
import contextlib
import gc
import http.server
import io
import json
import os
import queue
import shutil
import subprocess
import sys
import tempfile
import types
from pathlib import Path
from unittest import mock
import socket
import threading
import time
import unittest

import process_profile as profile


class ProcessProfileTest(unittest.TestCase):
    def test_histogram_returns_bounded_upper_estimates(self):
        for value in list(range(256)) + [1000, 1_000_000, 1_000_000_000, 10**15]:
            histogram = profile.Histogram()
            histogram.record(value)
            estimate = histogram.percentile(99)
            self.assertGreaterEqual(estimate, value)
            self.assertLessEqual(estimate, value + max(1, value // 16))
            self.assertEqual(1, histogram.report()["samples"])

    def test_histories_and_acknowledgements_have_independent_bounds(self):
        args = argparse.Namespace(warmup=0, seconds=1, drain=1, history_capacity=2,
                                  history_every=1, seed=1)
        recorder = profile.Recorder(args)
        for operation in range(4):
            recorder.event({"kind": "write", "operation": operation})
        recorder.acknowledge("key", 5, "new", 1)
        recorder.acknowledge("key", 3, "old", 2)
        _, required = recorder.begin("key", "read")
        self.assertEqual((5, "new", 1), required)
        self.assertEqual([2, 3], [json.loads(line)["operation"] for line in recorder.events])
        self.assertEqual(2, recorder.dropped)

    def test_a_kept_event_is_its_final_line_out_of_the_collector_s_reach(self):
        args = argparse.Namespace(warmup=0, seconds=1, drain=1, history_capacity=4, history_every=1, seed=1,
                                  request_timeout=0.05)
        recorder = profile.Recorder(args)
        cluster = types.SimpleNamespace(recorder=recorder, args=args, key=lambda number: f"key-{number}",
                                        leading=mock.Mock(side_effect=profile.AvailabilityError("no leader")))
        operation = profile.Operation(cluster, "write", 1, time.monotonic())
        operation.retry(profile.AvailabilityError("refused"), {"kind": "write", "operation": 1, "log_id": {"index": 3}})

        line = recorder.events[0]
        self.assertFalse(gc.is_tracked(line), "the collector skips a kept event")
        event = json.loads(line)
        self.assertEqual(("uncertain", "refused"), (event["outcome"], event["error"]))
        self.assertEqual("no leader", event["leader_discovery_error"], "recorded after the leader lookup")

    def test_floor_and_payload_violations_fail_the_oracle(self):
        args = argparse.Namespace(keys=1, hot_key_percent=0, seed=1, payload_bytes=3)
        cluster = object.__new__(profile.Cluster)
        cluster.args = args
        cluster.run_id = "test"
        key = cluster.key(1)
        value = {"version": 5, "value": cluster.value(1)}
        cluster.check_value(key, value, (5, cluster.value(1), 1))
        with self.assertRaises(profile.OracleViolation):
            cluster.check_value(key, value, (6, cluster.value(2), 2))
        corrupt = {"version": 5, "value": "test:1:wrong"}
        with self.assertRaises(profile.OracleViolation):
            cluster.check_value(key, corrupt, None)


class HttpDeadlineTest(unittest.TestCase):
    def test_progressing_headers_and_body_still_obey_absolute_deadline(self):
        for headers_sent in (False, True):
            with self.subTest(headers_sent=headers_sent):
                listener = socket.socket()
                listener.bind(("127.0.0.1", 0))
                listener.listen()
                address = "%s:%s" % listener.getsockname()

                def serve():
                    with listener:
                        connection, _ = listener.accept()
                        with connection:
                            connection.recv(65536)
                            header = b"HTTP/1.1 200 OK\r\nContent-Length: 40\r\n\r\n"
                            if headers_sent:
                                connection.sendall(header)
                            data = b"x" * 40 if headers_sent else header
                            for byte in data:
                                try:
                                    connection.sendall(bytes([byte]))
                                except (BrokenPipeError, ConnectionResetError):
                                    return
                                time.sleep(0.015)

                thread = threading.Thread(target=serve, daemon=True)
                thread.start()
                client = profile.Http()
                started = time.monotonic()
                with self.assertRaises(TimeoutError):
                    client.request(address, "/slow", None, started + 0.05)
                elapsed = time.monotonic() - started
                self.assertLess(elapsed, 0.2)
                client.close_all()
                thread.join(1)
                self.assertFalse(thread.is_alive())


class LifecycleTest(unittest.TestCase):
    def test_recovery_waits_for_an_acknowledgement_after_leader_discovery(self):
        cluster = object.__new__(profile.Cluster)
        cluster.args = argparse.Namespace(request_timeout=0.1)
        cluster.recorder = types.SimpleNamespace(deadline=time.monotonic()+1, origin=time.monotonic_ns())
        cluster.run_id = "test"
        cluster.shutdown = threading.Event()
        cluster.leading = mock.Mock(return_value=2)
        cluster.api = mock.Mock(side_effect=[profile.AvailabilityError("lease warming"), {"log_id": {"index": 11}}])
        event = {"target": 1, "started_ns": 0}
        cluster.recovery_probe(event)
        self.assertEqual(2, cluster.api.call_count)
        self.assertEqual(2, event["replacement_leader"])
        self.assertEqual({"index": 11}, event["recovery_probe_log_id"])
        self.assertEqual(["lease warming"], event["recovery_probe_errors"])
        self.assertGreaterEqual(event["outage_upper_bound_ns"], 0)

    def test_named_endpoints_fail_before_any_dns_work(self):
        client = profile.Http()
        with mock.patch.object(socket, "getaddrinfo", side_effect=AssertionError("blocking DNS")) as resolver:
            with self.assertRaises(ValueError):
                client.request("localhost:80", "/", None, time.monotonic() + 1)
        resolver.assert_not_called()

    def test_reused_connection_is_tracked_after_each_close(self):
        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def do_GET(self):
                self.send_response(200)
                self.send_header("Content-Length", "2")
                self.end_headers()
                self.wfile.write(b"{}")

            def log_message(self, *args):
                return

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        address = "%s:%s" % server.server_address
        client = profile.Http()
        first = client.request(address, "/", None, time.monotonic() + 1)
        self.assertEqual({}, first)
        original = next(iter(client.connections))
        client.close_all()
        second = client.request(address, "/", None, time.monotonic() + 1)
        self.assertEqual({}, second)
        self.assertEqual({original}, client.connections)
        client.close_all()
        self.assertIsNone(original.sock)
        server.shutdown()
        server.server_close()
        thread.join(1)
        self.assertFalse(thread.is_alive())

    def test_a_pooled_connection_serves_requests_back_to_back(self):
        connections = []

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def setup(self):
                super().setup()
                connections.append(self.client_address)

            def do_GET(self):
                self.send_response(200)
                self.send_header("Content-Length", "2")
                self.end_headers()
                self.wfile.write(b"{}")

            def log_message(self, *args):
                return

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        address = "%s:%s" % server.server_address
        client = profile.Http()
        for _ in range(3):
            self.assertEqual({}, client.request(address, "/", None, time.monotonic() + 1))
        self.assertEqual(1, len(connections), "every request reuses the first connection")
        client.close_all()
        server.shutdown()
        server.server_close()
        thread.join(1)

    def test_incomplete_generator_fails_the_run(self):
        release = threading.Event()
        original = profile.Recorder

        class GatedRecorder(original):
            def outcome(self, *args):
                release.wait(1)
                return super().outcome(*args)

        args = argparse.Namespace(warmup=0, seconds=0.005, drain=0.005, history_capacity=2,
            history_every=1, seed=1, write_rate=1_000_000, read_rate=0, clients=1,
            read_clients=0, queue_capacity=1, request_timeout=0.05, scenario="normal")
        cluster = types.SimpleNamespace(args=args, http=types.SimpleNamespace(close_all=lambda: None), shutdown=threading.Event())
        cluster.operation = lambda kind, operation, scheduled: cluster.recorder.outcome(
            kind, scheduled, time.monotonic(), "completed")
        timer = threading.Timer(0.05, release.set)
        timer.start()
        with mock.patch.object(profile, "Recorder", GatedRecorder):
            with self.assertRaisesRegex(TimeoutError, "generator"):
                profile.workload(cluster)
        timer.join(1)

    def test_metadata_retries_a_stale_pooled_connection(self):
        args = argparse.Namespace(attach=None, port_base=41000)
        cluster = profile.Cluster(args, Path("unused"))
        cluster.nodes = {1: {}}
        cluster.api = mock.Mock(side_effect=[http.client.RemoteDisconnected("old process"), {"count": 2}])
        reports = cluster.read_reports("/benchmark/stats")
        self.assertEqual({1: {"count": 2}}, reports)
        self.assertEqual(2, cluster.api.call_count)
        self.assertEqual(1, cluster.control_error_count)

    def test_healing_attempts_every_peer_even_after_one_endpoint_fails(self):
        cluster = object.__new__(profile.Cluster)
        cluster.nodes = {node: {"control_addr": str(node)} for node in (1, 2, 3)}
        request = mock.Mock(side_effect=[ConnectionRefusedError("down"), [], []])
        cluster.http = types.SimpleNamespace(request=request)
        cluster.shutdown = threading.Event()
        cluster.shutdown.set()
        with self.assertRaisesRegex(profile.AvailabilityError, "node 1"):
            cluster.partition(None)
        self.assertEqual(["1", "2", "3"], [call.args[0] for call in request.call_args_list])
        self.assertEqual([[], [], []], [call.args[2] for call in request.call_args_list])

    def test_shutdown_prevents_a_gated_controller_from_spawning_after_cleanup(self):
        directory = tempfile.mkdtemp(prefix="openraft-process-lifecycle-")
        args = argparse.Namespace(attach=None, port_base=41000, backend="wal", binary=Path(sys.executable),
            snapshot_logs=None, request_timeout=0.05, warmup=0, seconds=0.1, drain=0.1,
            history_capacity=2, history_every=1, seed=1, scenario="restart")
        cluster = profile.Cluster(args, Path(directory))
        child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(5)"])
        cluster.processes[1] = child
        runner = profile.Runner(cluster)
        cluster.fault = lambda: cluster.start(2)
        entered = threading.Event()
        release = threading.Event()
        spawn = cluster.spawn
        errors = []

        def gated_spawn(*args):
            entered.set()
            release.wait(1)
            spawn(*args)

        def close():
            try:
                cluster.close()
            except Exception as error:
                errors.append(error)

        cluster.spawn = gated_spawn
        runner.control = threading.Thread(target=runner.fault)
        with mock.patch.object(profile.subprocess, "Popen", side_effect=AssertionError("spawn after shutdown")) as creating:
            runner.control.start()
            self.assertTrue(entered.wait(1))
            closing = threading.Thread(target=close)
            closing.start()
            self.assertTrue(cluster.shutdown.wait(1))
            release.set()
            closing.join(1)
            runner.control.join(1)
            creating.assert_not_called()
        self.assertFalse(closing.is_alive())
        self.assertFalse(runner.control.is_alive())
        self.assertEqual([], errors)
        self.assertIsNotNone(child.poll())
        shutil.rmtree(directory)

    def test_report_write_failure_still_stops_owned_processes(self):
        children = []

        class FailingCluster(profile.Cluster):
            def initialize(self):
                child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
                self.processes[1] = child
                children.append(child)
                raise RuntimeError("injected startup failure")

        directory = tempfile.mkdtemp(prefix="openraft-process-profile-")
        args = argparse.Namespace(output=Path(directory) / "run", backend="wal", attach=None, port_base=41000)
        with mock.patch.object(profile, "parse_args", return_value=args):
            with mock.patch.object(profile, "Cluster", FailingCluster):
                with mock.patch.object(Path, "write_text", side_effect=OSError("injected full disk")):
                    with self.assertRaisesRegex(OSError, "full disk"):
                        profile.main()
        self.assertEqual(1, len(children))
        self.assertIsNotNone(children[0].poll())
        shutil.rmtree(directory)


class NodeDataDirTest(unittest.TestCase):
    def parse(self, root, *options, owned=True):
        """Parse `options` into the driver's arguments, or raise `SystemExit` with the parser's
        message as `self.error`."""
        argv = ["process_profile.py", "--output", str(root / "run"), *options]
        if owned:
            argv += ["--binary", "/bin/true"]
        stderr = io.StringIO()
        try:
            with mock.patch.object(sys, "argv", argv), contextlib.redirect_stderr(stderr):
                return profile.parse_args()
        finally:
            self.error = stderr.getvalue()

    def test_a_chosen_directory_reaches_only_its_node(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            args = self.parse(root, "--node-data-dir", f"2={root}/shm/../shm/node-2")
            self.assertEqual({2: str(root / "shm/node-2")}, args.node_data_dir)
            args.output.mkdir()
            cluster = profile.Cluster(args, args.output)
            commands = {}
            with mock.patch.object(cluster, "spawn", lambda node, command, log: commands.update({node: command})), \
                    mock.patch.object(cluster, "wait"):
                for node in profile.LOCAL_NODES:
                    cluster.start(node)
            data = {node: command[command.index("--data-dir") + 1] for node, command in commands.items()}
            want = {1: str(args.output / "node-1/data"), 2: str(root / "shm/node-2"),
                    3: str(args.output / "node-3/data")}
            self.assertEqual(want, data)
            created = (root / "shm").is_dir()
            self.assertTrue(created, "the parent of a chosen directory is created")

    def test_unusable_directories_are_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "used").mkdir()
            cases = {
                "no separator": (["2"], "takes ID=PATH"),
                "no path": (["2="], "takes ID=PATH"),
                "unknown node": ([f"4={root}/a"], "takes ID=PATH"),
                "node twice": ([f"2={root}/a", f"2={root}/b"], "names node 2 twice"),
                "existing directory": ([f"2={root}/used"], "exists"),
                "shared directory": ([f"1={root}/a", f"2={root}/a"], "overlapping"),
                "nested directory": ([f"1={root}/a", f"2={root}/a/b"], "overlapping"),
                "another node's default": ([f"1={root}/run/node-2/data/log"], "overlapping"),
            }
            for name, (items, message) in cases.items():
                options = [option for item in items for option in ("--node-data-dir", item)]
                with self.subTest(name):
                    with self.assertRaises(SystemExit):
                        self.parse(root, *options)
                    self.assertIn(message, self.error)

            with self.assertRaises(SystemExit):
                self.parse(root, "--attach", str(root / "nodes.json"), "--node-data-dir", f"2={root}/a", owned=False)
            self.assertIn("requires owned local processes", self.error)

    def test_a_data_dir_report_names_its_mount_point(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "not-yet-created"
            report = profile.data_dir_report(path)
            self.assertEqual(str(path), report["path"])
            self.assertIn("target", report["filesystem"])


class WriteTraceCapacityTest(unittest.TestCase):
    parse = NodeDataDirTest.parse

    def node_command(self, root, *options):
        args = self.parse(root, *options)
        args.output.mkdir()
        cluster = profile.Cluster(args, args.output)
        commands = []
        with mock.patch.object(cluster, "spawn", lambda node, command, log: commands.append(command)), \
                mock.patch.object(cluster, "wait"):
            cluster.start(1)
        return commands[0]

    def test_a_traced_node_gets_the_capacity(self):
        with tempfile.TemporaryDirectory() as directory:
            command = self.node_command(Path(directory), "--write-trace", "--write-trace-capacity", "200000")
            at = command.index("--write-trace")
            self.assertEqual(["--write-trace", "--write-trace-capacity", "200000"], command[at:at + 3])

        with tempfile.TemporaryDirectory() as directory:
            command = self.node_command(Path(directory), "--write-trace")
            self.assertEqual("16384", command[command.index("--write-trace-capacity") + 1], "the node's default")

        with tempfile.TemporaryDirectory() as directory:
            command = self.node_command(Path(directory), "--write-trace-capacity", "200000")
            self.assertNotIn("--write-trace-capacity", command, "an untraced node gets no capacity")

    def test_a_capacity_below_one_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaises(SystemExit):
                self.parse(Path(directory), "--write-trace", "--write-trace-capacity", "0")
            self.assertIn("capacities and keys must be positive", self.error)

    def test_a_trace_read_has_a_deadline_for_its_capacity(self):
        def read(capacity, request_timeout=5):
            with tempfile.TemporaryDirectory() as directory:
                args = types.SimpleNamespace(write_trace=True, write_trace_capacity=capacity,
                                             request_timeout=request_timeout)
                deadlines = []

                def api(node, path, deadline=None):
                    deadlines.append(deadline - time.monotonic())
                    return {"steps": [], "dropped": 0}

                cluster = types.SimpleNamespace(args=args, nodes={1: {}}, api=api, output=Path(directory),
                                                wait=lambda check, label: check())
                report = {}
                profile.write_traces(cluster, report)
                self.assertAlmostEqual(report["write_trace"]["read_timeout_seconds"], deadlines[0], delta=1)
                return deadlines[0]

        self.assertAlmostEqual(600_472 * 16 * 10e-6, read(600_472), delta=1,
                               msg="a 16-client run of run-lone.sh holds 600,472 writes")
        self.assertAlmostEqual(5, read(16_384), delta=1, msg="a small trace keeps --request-timeout")
        self.assertAlmostEqual(30, read(16_384, request_timeout=30), delta=1)


class AppendMaxInFlightTest(unittest.TestCase):
    parse = NodeDataDirTest.parse
    node_command = WriteTraceCapacityTest.node_command

    def test_the_cap_reaches_each_owned_wal_node(self):
        with tempfile.TemporaryDirectory() as directory:
            command = self.node_command(Path(directory), "--append-max-in-flight", "2")
            self.assertEqual("2", command[command.index("--append-max-in-flight") + 1])

        with tempfile.TemporaryDirectory() as directory:
            command = self.node_command(Path(directory))
            self.assertNotIn("--append-max-in-flight", command, "unset, the node keeps its default")

    def test_a_cap_out_of_range_or_off_wal_is_rejected(self):
        message = "append-max-in-flight requires owned WAL nodes and a value from 1 to 64"
        for options in (["0"], ["65"], ["2", "--backend", "rocks"]):
            with self.subTest(options), tempfile.TemporaryDirectory() as directory:
                with self.assertRaises(SystemExit):
                    self.parse(Path(directory), "--append-max-in-flight", *options)
                self.assertIn(message, self.error)


class RocksTailCacheTest(unittest.TestCase):
    parse = NodeDataDirTest.parse
    node_command = WriteTraceCapacityTest.node_command

    def test_baseline_and_cached_nodes_receive_explicit_capacities(self):
        for capacity in ("0", "256"):
            with self.subTest(capacity), tempfile.TemporaryDirectory() as directory:
                command = self.node_command(Path(directory), "--backend", "rocks", "--rocks-tail-cache-entries", capacity)
                at = command.index("--rocks-tail-cache-entries")
                self.assertEqual(capacity, command[at + 1])

    def test_negative_and_non_rocks_capacities_are_rejected(self):
        for backend, capacity in (("rocks", "-1"), ("wal", "0")):
            with self.subTest(backend, capacity=capacity), tempfile.TemporaryDirectory() as directory:
                with self.assertRaises(SystemExit):
                    self.parse(Path(directory), "--backend", backend, "--rocks-tail-cache-entries", capacity)
                self.assertIn("requires owned RocksDB nodes and a nonnegative value", self.error)


class RustLoadGeneratorTest(unittest.TestCase):
    parse = NodeDataDirTest.parse

    @staticmethod
    def stats(completed, rejected, latency_ns, last_success_ns):
        """`bench-durable-load`'s stats of one kind: `completed` operations of `latency_ns` each and
        `rejected` arrivals."""
        bucket = [0] * 100 + [completed] + [0] * 924
        return {"outcomes": {"completed": completed, "rejected": rejected, "offered": completed + rejected,
                             "admitted": completed, "completed_in_window": completed},
                "attempts": {"submitted": completed},
                "latency": {"buckets": bucket, "count": completed, "total": latency_ns * completed},
                "client_delay": {"buckets": [completed] + [0] * 1024, "count": completed, "total": 0},
                "service": {"buckets": bucket, "count": completed, "total": latency_ns * completed},
                "oracle_errors": [], "oracle_error_count": 0, "last_success_ns": last_success_ns}

    # What `bench-durable-load` writes for one completed write, two completed reads and a rejected
    # arrival of each kind.
    OUTPUT = {"clock": "CLOCK_MONOTONIC", "peak_queue": {"write": 3, "read": 4}, "started_ns": 0,
              "generator_late": False, "leader": 3, "events_dropped": 1, "threads": 4,
              "cpu": {"user_s": 0.5, "system_s": 0.25},
              "events": [{"kind": "write", "operation": 0, "outcome": "completed"},
                         {"kind": "read", "operation": 0, "outcome": "completed", "required_version": 1}],
              "acknowledged": {"bench/r/2": [1, "r:0:x", 0]},
              "stats": {"write": stats(1, 1, 100, 2_000_000_000), "read": stats(2, 1, 50, 3_000_000_000)}}

    def run_binary(self, root, *options, env=None, fault=None):
        """Run a `Runner` whose `bench-durable-load` writes `OUTPUT` after `LOAD_SLEEP` seconds,
        with `fault` as the cluster's fault; return the report, the runner and the binary's
        arguments."""
        binary = root / "bench-durable-load"
        binary.write_text("#!/usr/bin/env python3\nimport json, os, sys, time\n"
                          "time.sleep(float(os.environ.get('LOAD_SLEEP', 0)))\n"
                          "output = json.loads(os.environ['LOAD_OUTPUT'])\n"
                          "output['argv'] = sys.argv[1:]\n"
                          "json.dump(output, open(sys.argv[sys.argv.index('--output') + 1], 'w'))\n")
        binary.chmod(0o755)
        args = self.parse(root, "--load-generator", "rust", "--load-binary", str(binary),
                          "--warmup", "0.001", "--seconds", "0.01", "--drain", "0.01", *options)
        args.output.mkdir()
        cluster = profile.Cluster(args, args.output)
        cluster.leader_id = 2
        cluster.nodes = {2: {"api_addr": "127.0.0.1:9"}, 3: {"api_addr": "127.0.0.1:10"}}
        if fault is not None:
            cluster.fault = fault
        runner = profile.Runner(cluster)
        with mock.patch.dict(os.environ, {"LOAD_OUTPUT": json.dumps(self.OUTPUT), **(env or {})}):
            report = runner.run()
        argv = json.loads((args.output / "load.json").read_text())["argv"]
        return report, runner, argv

    def test_it_takes_reads_and_fault_scenarios(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary = root / "bench-durable-load"
            binary.touch()
            args = self.parse(root, "--load-generator", "rust", "--read-rate", "10", "--scenario", "crash",
                              "--load-binary", str(binary), "--load-threads", "2")
            self.assertEqual(binary, profile.load_binary(args))
            with self.assertRaises(SystemExit):
                self.parse(root, "--load-generator", "rust", "--load-binary", str(root / "none"))
            self.assertIn("does not exist; build it with cargo build", self.error)
            with self.assertRaises(SystemExit):
                self.parse(root, "--load-threads", "2")
            self.assertIn("require load-generator rust", self.error)

    def test_a_run_takes_the_writes_and_reads_of_the_load_binary(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            report, runner, argv = self.run_binary(root, "--read-rate", "20", "--read-clients", "3",
                                                   "--read-on-follower", "3")

            self.assertEqual(1, report["write"]["outcomes"]["completed"])
            self.assertEqual(3, report["write"]["observed_peak_waiting_requests"])
            self.assertEqual(100, report["write"]["latency"]["mean_ns"])
            self.assertEqual(2, report["read"]["outcomes"]["completed"])
            self.assertEqual(4, report["read"]["observed_peak_waiting_requests"])
            self.assertEqual(50, report["read"]["latency"]["mean_ns"])
            self.assertEqual({"started_ns": 0, "binary": str(root / "bench-durable-load"), "threads": 4,
                              "cpu": {"user_s": 0.5, "system_s": 0.25}}, report["load_generator"])
            self.assertEqual({"bench/r/2": (1, "r:0:x", 0)}, runner.recorder.acknowledged)
            self.assertEqual(self.OUTPUT["events"], [json.loads(line) for line in runner.recorder.events])
            self.assertEqual(1, runner.recorder.dropped)
            self.assertEqual((runner.recorder.origin + 3_000_000_000) / 1e9, runner.recorder.last_success)
            self.assertEqual(["--node", "2=127.0.0.1:9", "--node", "3=127.0.0.1:10", "--leader-id", "2"], argv[:6])
            self.assertEqual(3, runner.cluster.leader_id, "the leader the binary found last")
            self.assertEqual(str(runner.recorder.origin), argv[argv.index("--origin-ns") + 1])
            for option, value in (("--read-rate", "20"), ("--read-clients", "3"), ("--read-on-follower", "3")):
                self.assertEqual(value, argv[argv.index(option) + 1])

    def test_the_driver_injects_the_fault_while_the_load_binary_runs(self):
        faults = ["--scenario", "transfer", "--fault-after", "0", "--fault-seconds", "0"]
        with tempfile.TemporaryDirectory() as directory:
            started = []
            report, _, _ = self.run_binary(Path(directory), *faults, fault=lambda: started.append(time.monotonic()))
            self.assertEqual(1, len(started))
            self.assertEqual(1, report["write"]["outcomes"]["completed"])

        with tempfile.TemporaryDirectory() as directory:
            def fail():
                raise profile.AvailabilityError("transfer refused")

            began = time.monotonic()
            with self.assertRaises(profile.AvailabilityError):
                self.run_binary(Path(directory), *faults, env={"LOAD_SLEEP": "30"}, fault=fail)
            self.assertLess(time.monotonic() - began, 10, "the failed fault stopped the load binary")

    def test_an_oracle_error_of_the_load_binary_fails_the_run(self):
        runner = object.__new__(profile.Runner)
        runner.failures = queue.Queue()
        output = json.loads(json.dumps(self.OUTPUT))
        output["stats"]["write"].update(oracle_errors=["write response does not match its logical operation"],
                                        oracle_error_count=1)
        output["stats"]["read"].update(oracle_errors=["bench/r/2: read 0 behind acknowledged 1"], oracle_error_count=2)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "load").touch()
            args = self.parse(root, "--load-generator", "rust", "--load-binary", str(root / "load"))
            runner.recorder = profile.Recorder(args)
            runner.recorder.load(output)
        self.assertEqual(["write response does not match its logical operation",
                          "bench/r/2: read 0 behind acknowledged 1"], list(runner.recorder.oracle_errors))
        self.assertEqual(3, runner.recorder.oracle_error_count)


class CpuTimeTest(unittest.TestCase):
    def test_proc_stat_and_ps_times_are_parsed(self):
        stat = "4242 (bench node) 2) S 1 4242 4242 0 -1 4194304 100 0 0 0 250 75 0 0 20 0 17 0 123 456 789"
        self.assertEqual((2.5, 0.75), profile.parse_proc_stat(stat, 100))
        self.assertEqual(62.5, profile.parse_ps_time(" 1:02.50 "))
        self.assertEqual(3602.5, profile.parse_ps_time("1:00:02.50"))

    def test_a_busy_process_reports_its_cpu_time(self):
        child = subprocess.Popen([sys.executable, "-c", "import time\nend = time.process_time() + 0.3\n"
                                  "while time.process_time() < end: pass\ntime.sleep(30)"])
        try:
            deadline = time.monotonic() + 10
            user, system = profile.process_cpu_seconds(child.pid)
            while user + system < 0.3 and time.monotonic() < deadline:
                time.sleep(0.05)
                user, system = profile.process_cpu_seconds(child.pid)
            self.assertGreaterEqual(user + system, 0.29)
        finally:
            child.kill()
            child.wait()

    def test_window_usage_is_per_write_and_unknown_for_a_restarted_node(self):
        sampler = profile.CpuSampler(None, None, threading.Event())
        sampler.samples = {
            "start": {"monotonic": 10.0, "client": (1.0, 0.5), "nodes": {1: (100, 2.0, 1.0), 2: (200, 2.0, 1.0)}},
            "end": {"monotonic": 40.0, "client": (2.0, 0.5), "nodes": {1: (100, 5.0, 2.0), 2: (200, 3.0, 1.0)}},
        }
        report = sampler.report(1000)
        self.assertEqual(30.0, report["window_s"])
        self.assertEqual({"user_s": 3.0, "system_s": 1.0, "total_s": 4.0, "ns_per_write": 4_000_000},
                         report["nodes"][1])
        self.assertEqual(1_000_000, report["client"]["ns_per_write"])
        self.assertEqual(6_000_000, report["total_ns_per_write"])

        sampler.samples["end"]["nodes"][2] = (201, 0.1, 0.1)
        report = sampler.report(1000)
        self.assertIsNone(report["nodes"][2], "node 2 restarted inside the window")
        self.assertIsNone(report["total_ns_per_write"])

        report = sampler.report(1000, {"user_s": 3.0, "system_s": 1.0})
        self.assertEqual({"user_s": 4.0, "system_s": 1.0, "total_s": 5.0, "ns_per_write": 5_000_000},
                         report["client"], "the load generator's own reading counts as the driver's")

        sampler.samples.pop("end")
        self.assertIn("error", sampler.report(1000))


if __name__ == "__main__":
    unittest.main()
