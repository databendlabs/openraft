const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');

const report = require('../ci-failure-report.cjs');

const workflow = fs.readFileSync(
  path.join(__dirname, '../../.github/workflows/ci-failure-report.yml'), 'utf8');

const run = {
  id: 7, run_number: 42, name: 'full-ci', event: 'schedule', head_sha: '0123456789abcdef',
  html_url: 'https://github.com/o/r/actions/runs/7',
};

function job(id, name, conclusion) {
  return {
    id, name, conclusion, html_url: `https://github.com/o/r/actions/runs/7/job/${id}`,
    steps: [{ name: 'Setup', conclusion: 'success' }, { name: 'Test', conclusion }],
  };
}

// A fake GitHub client that serves `jobs`, `logs` by job ID and the `open` issues, and records
// what the report writes.
function fakeGithub({ jobs, logs = {}, open = [] }) {
  const written = { created: [], comments: [] };
  const listJobsForWorkflowRun = Symbol('jobs');
  const listForRepo = Symbol('issues');
  const github = {
    async paginate(method, query) {
      if (method === listJobsForWorkflowRun) {
        assert.equal(query.run_id, run.id);
        return jobs;
      }
      assert.equal(method, listForRepo);
      assert.equal(query.labels, 'ci-failure');
      assert.equal(query.state, 'open');
      return open;
    },
    rest: {
      actions: {
        listJobsForWorkflowRun,
        async downloadJobLogsForWorkflowRun({ job_id }) {
          if (!(job_id in logs)) throw new Error('log expired');
          return { data: logs[job_id] };
        },
        async getWorkflowRun({ run_id }) {
          assert.equal(run_id, run.id);
          return { data: run };
        },
      },
      issues: {
        listForRepo,
        async create(issue) {
          written.created.push(issue);
          return { data: { number: 100 + written.created.length } };
        },
        async createComment(comment) {
          written.comments.push(comment);
        },
      },
    },
  };
  return { github, written };
}

const core = { notice() {}, warning() {} };
const context = { eventName: 'workflow_run', repo: { owner: 'o', repo: 'r' }, payload: { workflow_run: run } };

test('a log yields its error lines, without timestamps, colors or repeats', () => {
  const log = [
    '2026-12-18T07:13:59.5943218Z Compiling openraft v0.10.2',
    '2026-12-18T07:14:00.1Z test read_guarantees_test::consecutive_reads ... FAILED',
    "2026-12-18T07:14:00.2Z thread 'consecutive_reads' panicked at src/read_guarantees_test.rs:535:76:",
    '2026-12-18T07:14:00.3Z \x1b[91merror\x1b[0m: test failed, to rerun pass `--lib`',
    '2026-12-18T07:14:00.4Z ##[error]Process completed with exit code 101.',
    '2026-12-18T07:14:00.5Z ##[error]Process completed with exit code 101.',
  ].join('\n');
  assert.deepEqual(report.errorLines(log), [
    'test read_guarantees_test::consecutive_reads ... FAILED',
    "thread 'consecutive_reads' panicked at src/read_guarantees_test.rs:535:76:",
    'error: test failed, to rerun pass `--lib`',
    '##[error]Process completed with exit code 101.',
  ]);
});

test('a fuzzer log yields the failed seed, its violations and the reproduce command', () => {
  const log = [
    '2026-12-20T03:30:00.1Z --- Iteration 96 (seed: 5095, nodes: 5, fail_rate: 0.10%, chaos: true) ---',
    '2026-12-20T03:30:00.2Z === FAILED at iteration 96 (seed: 5095) ===',
    '2026-12-20T03:30:00.3Z   reads: Mixed',
    '2026-12-20T03:30:00.4Z Violations:',
    '2026-12-20T03:30:00.5Z   - Step 9238: StaleRead: key=key-15 acked at T2-N5.71, later read observed None',
    '2026-12-20T03:30:00.6Z REPRODUCE WITH:',
    '2026-12-20T03:30:00.7Z   cargo run --bin fuzz -- --reproduce 5095 --max-steps 10000 --storage lossy --reads mixed',
  ].join('\n');
  assert.deepEqual(report.errorLines(log), [
    '=== FAILED at iteration 96 (seed: 5095) ===',
    '  - Step 9238: StaleRead: key=key-15 acked at T2-N5.71, later read observed None',
    '  cargo run --bin fuzz -- --reproduce 5095 --max-steps 10000 --storage lossy --reads mixed',
  ]);
});

test('a report quotes at most 20 error lines', () => {
  const log = Array.from({ length: 30 }, (_, i) => `E: failure ${i}`).join('\n');
  assert.equal(report.errorLines(log).length, 20);
});

test('each failed job gets a new issue when it has none open', async () => {
  const { github, written } = fakeGithub({
    jobs: [job(1, 'examples (stable, log-rocks)', 'failure'), job(2, 'wasm', 'success'),
      job(3, 'bench-minimal', 'timed_out')],
    logs: { 1: 'thread x panicked at src/test.rs:376:80:' },
  });
  await report({ github, context, core });
  assert.deepEqual(written.created.map(issue => issue.title), [
    'CI failure: full-ci / examples (stable, log-rocks)', 'CI failure: full-ci / bench-minimal',
  ]);
  assert.deepEqual(written.created[0].labels, ['ci-failure']);
  assert.match(written.created[0].body, /panicked at src\/test.rs:376:80:/);
  assert.match(written.created[0].body, /Failed steps: `Test`\./);
  assert.match(written.created[0].body, /run 42.* a scheduled run on `012345678`/);
  assert.match(written.created[1].body, /No error line was found in the log\./);
  assert.equal(written.comments.length, 0);
});

test('a failure of a job with an open issue becomes a comment on it', async () => {
  const { github, written } = fakeGithub({
    jobs: [job(1, 'wasm', 'failure')],
    open: [
      { number: 5, title: 'CI failure: full-ci / wasm', pull_request: { url: 'x' } },
      { number: 6, title: 'CI failure: full-ci / wasm' },
    ],
  });
  await report({ github, context, core });
  assert.equal(written.created.length, 0);
  assert.deepEqual(written.comments.map(comment => comment.issue_number), [6]);
});

test('a run without a failed job reports nothing', async () => {
  const { github, written } = fakeGithub({ jobs: [job(1, 'wasm', 'success'), job(2, 'plan', 'skipped')] });
  await report({ github, context, core });
  assert.deepEqual(written, { created: [], comments: [] });
});

test('a manual dispatch reports the run that it names', async () => {
  const { github, written } = fakeGithub({ jobs: [job(1, 'wasm', 'failure')] });
  const dispatch = { eventName: 'workflow_dispatch', repo: context.repo, payload: { inputs: { run_id: '7' } } };
  await report({ github, context: dispatch, core });
  assert.equal(written.created.length, 1);
});

test('only failed runs of full-ci, jepsen, fuzz and mutants on main are reported', () => {
  assert.match(workflow, /^    workflows: \[full-ci, jepsen, fuzz, mutants\]\n    types: \[completed\]$/m);
  assert.match(workflow, /github.event.workflow_run.conclusion == 'failure'/);
  assert.match(workflow, /github.event.workflow_run.head_branch == 'main'/);
  assert.match(workflow, /^  issues: write$/m);
});
