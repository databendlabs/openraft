import json
import tempfile
import unittest
from pathlib import Path

import write_trace

ORIGIN = 1_000_000


def step(name, index, start, end=None, peer=None):
    item = {"step": name, "first": index, "last": index, "start_ns": start, "end_ns": start if end is None else end}
    if peer is not None:
        item["peer"] = peer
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

        self.assertEqual(0, missing)
        self.assertEqual(1, len(rows))
        row = rows[0]
        self.assertEqual("3", row["quorum_follower"])
        want = {"client_to_leader": 10, "leader_intake": 40, "replication_start": 60, "rpc_to_follower": 240,
                "follower_to_reply": 150, "reply_to_apply": 200, "apply_to_response": 100, "leader_to_client": 100}
        self.assertEqual(want, {hop: row[hop] for hop in write_trace.HOPS})
        self.assertEqual(900, row["total"])
        self.assertEqual(row["total"], sum(row[hop] for hop in write_trace.HOPS))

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
        self.assertEqual(1, missing, "write 6 is outside the window; write 5 lacks the follower's append")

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
