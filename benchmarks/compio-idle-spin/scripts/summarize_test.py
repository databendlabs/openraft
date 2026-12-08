import json
import os
import tempfile
import unittest

import summarize


def handoff(window_us, gap_us, p50, control="none", sqpoll_idle_ms=0):
    return {
        "bench": "handoff", "control": control, "window_us": window_us, "gap_us": gap_us,
        "sqpoll_idle_ms": sqpoll_idle_ms,
        "latency": {"p50_us": p50, "p99_us": p50 * 2},
        "send_cost": {"p50_us": 1.0},
        "recv_cpu_pct": 50.0, "recv_blocks_per_msg": 1.0, "sqpoll_cpu_pct": 30.0,
    }


def cluster(window_us, clients, writes_per_s, control="none", net_delay_us=0, sqpoll_idle_ms=0):
    return {
        "bench": "cluster", "control": control, "window_us": window_us, "clients": clients,
        "net_delay_us": net_delay_us, "sqpoll_idle_ms": sqpoll_idle_ms, "sqpoll_cores": 0.25,
        "writes_per_s": writes_per_s, "rejected": 0,
        "latency": {"p50_us": 20.0, "p99_us": 50.0, "p999_us": 70.0},
        "node_cores": {"1": 1.0, "2": 0.4, "3": 0.6},
        "node_blocks_per_write": {"1": 0.0, "2": 2.0, "3": 1.0},
        "cpu_us_per_write": 100.0,
    }


class SummarizeTest(unittest.TestCase):
    def test_label_names_the_window_and_the_control(self):
        self.assertEqual(summarize.label(handoff(0, 5, 1.0)), "no spin")
        self.assertEqual(summarize.label(handoff(50, 5, 1.0)), "spin 50 µs")
        self.assertEqual(summarize.label(handoff(0, 5, 1.0, control="busy")), "busy vCPUs, no spin")
        self.assertEqual(summarize.label(handoff(50, 5, 1.0, sqpoll_idle_ms=10)), "spin 50 µs, SQPOLL")
        # Rows of runs from before the option had no `sqpoll_idle_ms`.
        row = handoff(0, 5, 1.0)
        del row["sqpoll_idle_ms"]
        self.assertEqual(summarize.label(row), "no spin")

    def test_fmt_uses_separators_from_100_and_a_dash_for_missing(self):
        self.assertEqual(summarize.fmt(12.345), "12.3")
        self.assertEqual(summarize.fmt(45816.0), "45,816")
        self.assertEqual(summarize.fmt(float("nan")), "–")

    def test_handoff_cells_are_the_median_of_the_runs(self):
        rows = [handoff(50, 5, p50) for p50 in (3.0, 1.0, 2.0)]
        p50_table = summarize.handoff_tables(rows)[0]
        self.assertIn("| spin 50 µs | – | 2.0 | – |", p50_table)
        self.assertNotIn("no spin", p50_table)

    def test_cluster_rows_give_the_median_and_range_and_follower_means(self):
        rows = [cluster(50, 1, w) for w in (40000.0, 46000.0, 45000.0)]
        table = summarize.cluster_tables(rows)[0]
        self.assertIn("**1 client**", table)
        self.assertIn("| spin 50 µs | 45,000 (40,000–46,000) | 20.0 | 50.0 | 70.0 | 1.00 | 0.50 | 100 | 0.00 | 1.50 | 0 |",
                      table)

    def test_net_delay_rows_are_ordered_by_delay_then_window(self):
        rows = [cluster(w, 1, 1000.0 + d, net_delay_us=d) for d in (100, 0) for w in (50, 0)]
        table = summarize.net_delay_tables(rows)[0]
        data_rows = [line for line in table.splitlines() if line.startswith("| ") and "writes/s" not in line]
        rows_in_order = [line.split(" | ")[:2] for line in data_rows]
        self.assertEqual(rows_in_order, [["| 0 µs", "no spin"], ["| 0 µs", "spin 50 µs"],
                                         ["| 100 µs", "no spin"], ["| 100 µs", "spin 50 µs"]])
        self.assertIn("| 100 µs | spin 50 µs | 1,100 (1,100–1,100) |", table)

    def test_a_run_of_only_the_net_delay_part_has_only_its_tables(self):
        with tempfile.TemporaryDirectory() as out:
            with open(os.path.join(out, "net_delay.jsonl"), "w") as f:
                f.write(json.dumps(cluster(0, 16, 1000.0, net_delay_us=20)) + "\n")
            text = summarize.summarize(out)
        self.assertTrue(text.startswith("## Cluster with network delay"))
        self.assertIn("**16 clients**", text)
        self.assertNotIn("## Hand-off", text)

    def test_sqpoll_tables_pair_each_runtime_with_and_without_sqpoll(self):
        rows = [handoff(0, 20, 12.0), handoff(0, 20, 5.0, sqpoll_idle_ms=10),
                cluster(0, 1, 1000.0), cluster(0, 1, 2000.0, sqpoll_idle_ms=10)]
        tables = summarize.sqpoll_tables(rows)
        self.assertIn("| no spin | – | 12.0 | – | – |", tables[0])
        self.assertIn("| no spin, SQPOLL | – | 5.0 | – | – |", tables[0])
        self.assertIn("| 0 µs | no spin, SQPOLL | 2,000 (2,000–2,000) |", tables[-1])
        self.assertTrue(tables[-1].splitlines()[-1].endswith("| 0.25 |"))

    def test_summarize_reads_the_files_of_a_run(self):
        with tempfile.TemporaryDirectory() as out:
            with open(os.path.join(out, "results.jsonl"), "w") as f:
                for row in (handoff(0, 5, 12.0), cluster(0, 16, 1000.0)):
                    f.write(json.dumps(row) + "\n")
            with open(os.path.join(out, "long_gaps.jsonl"), "w") as f:
                for p50 in (30.0, 160.0):
                    f.write(json.dumps(handoff(100, 1000, p50)) + "\n")
            text = summarize.summarize(out)
        self.assertIn("## Hand-off", text)
        self.assertIn("**16 clients**", text)
        self.assertNotIn("## Idle cluster", text)
        self.assertIn("| 1 ms | 30, 160 | 95 |", text)


if __name__ == "__main__":
    unittest.main()
