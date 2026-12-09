import json
import tempfile
import unittest
from pathlib import Path

import write_trace

ORIGIN = 1_000_000


def step(name, index, start, end=None, peer=None, task=None):
    item = {"step": name, "first": index, "last": index, "start_ns": start, "end_ns": start if end is None else end}
    if peer is not None:
        item["peer"] = peer
    if task is not None:
        item["task"] = task
    return item


class WriteTraceTest(unittest.TestCase):
    def run_dir(self, steps, history):
        directory = Path(tempfile.mkdtemp())
        window = {"client_origin_monotonic_ns": ORIGIN, "measurement_start_ns": 0, "measurement_end_ns": 10_000}
        (directory / "report.json").write_text(json.dumps({"window": window}))
        (directory / "history.jsonl").write_text("".join(json.dumps(event) + "\n" for event in history))
        traces = {node: {"clock": "CLOCK_UPTIME_RAW", "steps": items, "dropped": 0} for node, items in steps.items()}
        (directory / "write-trace.json").write_text(json.dumps(traces))
        return directory

    def write(self, index, invoked, completed):
        return {"kind": "write", "outcome": "completed", "log_id": {"index": index},
                "attempt_invoked_ns": invoked, "completed_ns": completed}

    def test_hops_follow_the_follower_that_answered_first_and_sum_to_the_latency(self):
        o = ORIGIN
        steps = {
            "1": [step("write", 5, o + 110, o + 900), step("append", 5, o + 150), step("apply", 5, o + 800),
                  step("replicate", 5, o + 200, o + 700, peer="2"), step("replicate", 5, o + 210, o + 600, peer="3")],
            "2": [step("append", 5, o + 400)],
            "3": [step("append", 5, o + 450)],
        }
        run = self.run_dir(steps, [self.write(5, 100, 1000)])

        rows, missing = write_trace.split(run)

        self.assertEqual({}, missing)
        self.assertEqual(1, len(rows))
        row = rows[0]
        self.assertEqual("3", row["quorum_follower"])
        want = {"client_to_leader": 10, "leader_intake": 40, "replication_start": 60, "rpc_to_follower": 240,
                "follower_to_reply": 150, "reply_to_apply": 200, "apply_to_response": 100, "leader_to_client": 100}
        self.assertEqual(want, {hop: row[hop] for hop in write_trace.HOPS})
        self.assertEqual(900, row["total"])
        self.assertEqual(row["total"], sum(row[hop] for hop in write_trace.HOPS))
        self.assertNotIn("parts", row, "a run without the part steps has no parts")

    def part_steps(self):
        """The steps of one write with every part stamped; follower 3 answers first, through
        replication task 8, while task 7 replicates to follower 2."""
        o = ORIGIN
        return {
            "1": [step("write", 5, o + 110, o + 900), step("append", 5, o + 150), step("apply", 5, o + 800),
                  step("responded", 5, o + 850),
                  step("replicate", 5, o + 200, o + 700, peer="2", task=7),
                  step("replicate", 5, o + 210, o + 600, peer="3", task=8),
                  step("replication_read", 5, o + 160, o + 170, task=8),
                  step("replication_read", 5, o + 165, o + 195, task=7),
                  step("request_encode", 5, o + 202, o + 205, peer="2", task=7),
                  step("request_encode", 5, o + 212, o + 220, peer="3", task=8),
                  step("response_decode", 5, o + 590, o + 595, peer="3", task=8)],
            "2": [step("append", 5, o + 400)],
            "3": [step("request_decode", 5, o + 300, o + 310), step("append", 5, o + 450),
                  step("persisted", 5, o + 500), step("response_encode", 5, o + 540, o + 545)],
        }

    def test_parts_follow_the_quorum_rpc_and_sum_to_their_hops(self):
        run = self.run_dir(self.part_steps(), [self.write(5, 100, 1000)])

        rows, missing = write_trace.split(run)

        self.assertEqual({}, missing)
        row = rows[0]
        want = {"replication_wakeup": 10, "replication_read": 10, "request_build": 40,
                "request_encode": 10, "request_transport": 80, "request_decode": 10, "follower_intake": 140,
                "follower_flush": 50, "follower_answer": 40, "response_encode": 5, "response_transport": 45,
                "response_decode": 10, "state_machine": 50, "response_wakeup": 50}
        self.assertEqual(want, row["parts"], "the read of task 7, though later, belongs to follower 2's RPC")
        for hop, parts in write_trace.PARTS.items():
            self.assertEqual(row[hop], sum(row["parts"][part] for part in parts), hop)
        summary = write_trace.summarize_parts(rows)
        self.assertIn("| `rpc_to_follower` | `request_encode` | 0.0 |",
                      write_trace.parts_markdown(summary, 1, 0))

    def test_a_write_missing_a_part_step_has_no_parts(self):
        for node, name in (("1", "replication_read"), ("3", "response_encode"), ("1", "responded"),
                           ("3", "persisted")):
            with self.subTest(name):
                steps = self.part_steps()
                steps[node] = [item for item in steps[node] if item["step"] != name]
                run = self.run_dir(steps, [self.write(5, 100, 1000)])

                rows, missing = write_trace.split(run)

                self.assertEqual({}, missing, "the hops are still split")
                self.assertIsNone(rows[0]["parts"])

    def test_a_write_outside_the_window_or_without_every_step_is_not_split(self):
        o = ORIGIN
        steps = {
            "1": [step("write", 5, o + 110, o + 900), step("append", 5, o + 150), step("apply", 5, o + 800),
                  step("replicate", 5, o + 200, o + 700, peer="2")],
            "2": [],
        }
        history = [self.write(5, 100, 1000), self.write(6, 20_000, 21_000)]
        run = self.run_dir(steps, history)

        rows, missing = write_trace.split(run)

        self.assertEqual([], rows)
        self.assertEqual({"the follower's `append`": 1}, missing,
                         "write 6 is outside the window; write 5 lacks the follower's append")
        self.assertIn("1 lack the follower's `append`", write_trace.markdown(write_trace.summarize(
            [{"total": 1, **{hop: 0 for hop in write_trace.HOPS}}]), 0, missing))

    def test_flush_split_measures_each_nodes_append_from_submission_to_persisted(self):
        o = ORIGIN
        flush = {"batch_count": 1, "sync_batch_count": 1, "write_request_count": 1, "callback_count": 1,
                 "sum_us": {"group_wait": 0, "queued_wait": 0, "write": 0, "sync": 0, "batch": 0},
                 "percentiles": {name: {"p50_us": 0, "p90_us": 0, "p99_us": 0}
                                 for name in ("group_wait", "queued_wait", "write", "sync", "batch")}}
        steps = {
            "1": [step("write", 5, o + 110, o + 900), step("append", 5, o + 150, o + 160),
                  step("persisted", 5, o + 400)],
            "2": [step("append", 5, o + 300, o + 320), step("persisted", 5, o + 500)],
        }
        run = self.run_dir(steps, [self.write(5, 100, 1000)])
        traces = json.loads((run / "write-trace.json").read_text())
        for trace in traces.values():
            trace["wal_flush"] = flush
        (run / "write-trace.json").write_text(json.dumps(traces))

        rows, missing, metrics = write_trace.flush_split(run)

        self.assertEqual(0, missing)
        by_node = {row["node"]: row for row in rows}
        self.assertEqual("leader", by_node["1"]["role"])
        self.assertEqual((10, 240, 250), tuple(by_node["1"][s] for s in write_trace.UNSTAMPED_FLUSH_STAGES))
        self.assertEqual("follower", by_node["2"]["role"])
        self.assertEqual((20, 180, 200), tuple(by_node["2"][s] for s in write_trace.UNSTAMPED_FLUSH_STAGES))
        self.assertEqual(flush, metrics["2"])
        self.assertIn("callback and RaftCore", write_trace.flush_markdown(rows, missing, metrics))

    def test_flushed_steps_split_the_append_at_its_callback(self):
        o = ORIGIN
        flush = {"batch_count": 1, "sync_batch_count": 1, "write_request_count": 1, "callback_count": 1,
                 "sum_us": {"group_wait": 0, "queued_wait": 0, "write": 0, "sync": 0, "batch": 0},
                 "percentiles": {name: {"p50_us": 0, "p90_us": 0, "p99_us": 0}
                                 for name in ("group_wait", "queued_wait", "write", "sync", "batch")}}
        steps = {
            "1": [step("write", 5, o + 110, o + 900), step("append", 5, o + 150, o + 160),
                  step("flushed", 5, o + 300), step("persisted", 5, o + 400)],
            "2": [step("append", 5, o + 300, o + 320), step("flushed", 5, o + 315), step("persisted", 5, o + 500)],
        }
        run = self.run_dir(steps, [self.write(5, 100, 1000)])
        traces = json.loads((run / "write-trace.json").read_text())
        for trace in traces.values():
            trace["wal_flush"] = flush
        (run / "write-trace.json").write_text(json.dumps(traces))

        rows, missing, metrics = write_trace.flush_split(run)

        self.assertEqual(0, missing)
        by_node = {row["node"]: row for row in rows}
        self.assertEqual((10, 140, 100, 250), tuple(by_node["1"][s] for s in write_trace.FLUSH_STAGES))
        self.assertEqual((20, -5, 185, 200), tuple(by_node["2"][s] for s in write_trace.FLUSH_STAGES),
                         "a flush that finishes before append() returns is kept, with a negative stage")
        text = write_trace.flush_markdown(rows, missing, metrics)
        self.assertIn("`flushed_to_persisted`", text)
        self.assertNotIn("callback and RaftCore", text)

    def test_flush_split_is_skipped_without_persisted_steps(self):
        o = ORIGIN
        run = self.run_dir({"1": [step("append", 5, o + 150)]}, [self.write(5, 100, 1000)])

        self.assertIsNone(write_trace.flush_split(run))

    def test_batched_appends_and_rpcs_give_each_write_the_stamps_of_its_own_batch(self):
        o = ORIGIN
        writes = [step("write", index, o + 100 + index, o + 900 + index) for index in (5, 6, 7)]
        batch = lambda name, first, last, start, end=None, peer=None: {
            **step(name, first, start, end, peer), "last": last}
        steps = {
            "1": writes + [batch("append", 5, 7, o + 150, o + 160), batch("persisted", 5, 7, o + 300)]
                 + [step("apply", index, o + 800) for index in (5, 6, 7)]
                 + [batch("replicate", 5, 6, o + 200, o + 600, peer="2"),
                    step("replicate", 7, o + 210, o + 650, peer="2"),
                    batch("replicate", 5, 7, o + 205, o + 700, peer="3")],
            "2": [batch("append", 5, 6, o + 400, o + 410), step("append", 7, o + 420, o + 430),
                  batch("persisted", 5, 6, o + 500), step("persisted", 7, o + 520)],
            "3": [batch("append", 5, 7, o + 450, o + 460), batch("persisted", 5, 7, o + 550)],
        }
        run = self.run_dir(steps, [self.write(index, 90, 1000) for index in (5, 6, 7)])

        rows, missing = write_trace.split(run)

        self.assertEqual({}, missing)
        by_index = {row["index"]: row for row in rows}
        self.assertEqual({5: "2", 6: "2", 7: "2"}, {i: r["quorum_follower"] for i, r in by_index.items()})
        self.assertEqual((50, 200), (by_index[5]["replication_start"], by_index[5]["rpc_to_follower"]))
        self.assertEqual((60, 210), (by_index[7]["replication_start"], by_index[7]["rpc_to_follower"]),
                         "write 7 went in a later RPC and a later follower append")
        for row in rows:
            self.assertEqual(row["total"], sum(row[hop] for hop in write_trace.HOPS))

        rows, unmatched, _ = write_trace.flush_split(run)
        self.assertEqual(0, unmatched)
        on_node_2 = {row["index"]: row["submit_to_persisted"] for row in rows if row["node"] == "2"}
        self.assertEqual({5: 100, 6: 100, 7: 100}, on_node_2)

    def test_a_trace_that_dropped_or_evicted_steps_is_refused(self):
        o = ORIGIN
        complete = {"1": [step("persisted", 5, o + 300)], "2": [step("persisted", 5, o + 400)]}
        run = self.run_dir(complete, [self.write(5, 100, 1000)])
        self.assertEqual([], write_trace.trace_problems(run))

        traces = json.loads((run / "write-trace.json").read_text())
        traces["2"]["dropped"] = 3
        traces["1"]["steps"] = [step("persisted", 9, o + 300)]
        (run / "write-trace.json").write_text(json.dumps(traces))

        problems = write_trace.trace_problems(run)
        self.assertEqual(2, len(problems))
        self.assertIn("node 2 kept 1 steps and dropped 3 more", problems[0])
        self.assertIn("node 1 kept persisted ranges from index 9 on, after the first measured write, 5", problems[1])

    def test_summary_reports_percentiles_and_shares(self):
        rows = [{"total": 100, **{hop: 0 for hop in write_trace.HOPS}} for _ in range(4)]
        for row, value in zip(rows, (10, 20, 30, 40)):
            row["leader_intake"] = value
            row["leader_to_client"] = 100 - value

        summary = write_trace.summarize(rows)

        self.assertEqual(0.02, summary["leader_intake"]["p50_us"])
        self.assertEqual(0.04, summary["leader_intake"]["p99_us"])
        self.assertAlmostEqual(0.25, summary["leader_intake"]["share_of_mean"])
        self.assertAlmostEqual(1.0, summary["total"]["share_of_mean"])


if __name__ == "__main__":
    unittest.main()
