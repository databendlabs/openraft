const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');

const fastWorkflow = fs.readFileSync(path.join(__dirname, '../../.github/workflows/ci.yaml'), 'utf8');
const workflow = fs.readFileSync(path.join(__dirname, '../../.github/workflows/ci-full.yaml'), 'utf8');
const jepsenWorkflow = fs.readFileSync(path.join(__dirname, '../../.github/workflows/jepsen.yml'), 'utf8');
// Exercise the actual github-script body, not a separate copy of the policy.
const script = workflow.match(/          script: \|\n((?: {12}.*\n|\n)+)/)[1];
const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
const plan = new AsyncFunction('github', 'context', 'core', script);

async function select(eventName, runs = [], payload = {}) {
  const outputs = {};
  const queries = [];
  const context = {
    eventName,
    payload,
    repo: { owner: 'owner', repo: 'openraft' },
    ref: 'refs/heads/main',
    sha: 'current-sha',
  };
  const github = {
    rest: {
      actions: {
        async listWorkflowRuns(query) {
          queries.push(query);
          assert.deepEqual(query, {
            ...context.repo,
            workflow_id: 'ci-full.yaml',
            branch: 'main',
            head_sha: context.sha,
            event: query.event,
            status: 'success',
            per_page: 1,
          });
          assert.ok(['schedule', 'workflow_dispatch'].includes(query.event));
          const matching = runs.filter(run => run.event === query.event
            && run.conclusion === query.status && run.head_sha === query.head_sha
            && run.head_branch === query.branch);
          return { data: { workflow_runs: matching.slice(0, query.per_page) } };
        },
      },
    },
  };
  const core = {
    setOutput: (key, value) => { outputs[key] = value; },
    notice: () => {},
  };
  await plan(github, context, core);
  return { outputs, queries };
}

const passed = {
  event: 'schedule', conclusion: 'success', head_sha: 'current-sha', head_branch: 'main',
};

test('a new main commit runs the full daily suite', async () => {
  const { outputs, queries } = await select('schedule');
  assert.deepEqual(outputs, { run: 'true', fast: 'true' });
  assert.equal(queries.length, 2);
});

for (const event of ['schedule', 'workflow_dispatch']) {
  test(`a successful ${event} full run satisfies the daily check`, async () => {
    const { outputs } = await select('schedule', [{ ...passed, event }]);
    assert.deepEqual(outputs, { run: 'false', fast: 'false' });
  });
}

for (const [reason, changes] of [
  ['fast push', { event: 'push' }],
  ['pull request', { event: 'pull_request' }],
  ['another commit', { head_sha: 'older-sha' }],
  ['another branch', { head_branch: 'feature' }],
  ['failed full run', { conclusion: 'failure' }],
  ['cancelled full run', { conclusion: 'cancelled' }],
]) {
  test(`${reason} cannot satisfy the daily check`, async () => {
    const { outputs } = await select('schedule', [{ ...passed, ...changes }]);
    assert.deepEqual(outputs, { run: 'true', fast: 'true' });
  });
}

test('manual dispatch always runs the full suite, even after success', async () => {
  const { outputs, queries } = await select('workflow_dispatch', [passed]);
  assert.deepEqual(outputs, { run: 'true', fast: 'true' });
  assert.equal(queries.length, 0);
});

// The payload of a pull request event with `labels`, for `action` and the `added` label.
function pullRequest(labels, action = 'synchronize', added = undefined) {
  const payload = { action, pull_request: { labels: labels.map(name => ({ name })) } };
  if (added !== undefined) payload.label = { name: added };
  return payload;
}

for (const [reason, payload, run] of [
  ['a push to a labeled pull request', pullRequest(['full-ci']), true],
  ['adding the full-ci label', pullRequest(['bug', 'full-ci'], 'labeled', 'full-ci'), true],
  ['reopening a labeled pull request', pullRequest(['full-ci'], 'reopened'), true],
  ['adding another label to a labeled pull request', pullRequest(['full-ci', 'bug'], 'labeled', 'bug'), false],
  ['a push to a pull request without the label', pullRequest(['bug']), false],
]) {
  test(`${reason} ${run ? 'runs' : 'skips'} the full suite, and never the fast suite again`, async () => {
    const { outputs, queries } = await select('pull_request', [passed], payload);
    assert.deepEqual(outputs, { run: String(run), fast: 'false' });
    assert.equal(queries.length, 0);
  });
}

test('a history API failure fails the plan rather than silently skipping coverage', async () => {
  const failure = new Error('API unavailable');
  await assert.rejects(plan({
    rest: { actions: { listWorkflowRuns: async () => { throw failure; } } },
  }, {
    eventName: 'schedule', repo: {}, ref: 'refs/heads/main', sha: 'current-sha',
  }, {}), failure);
});

test('fast checks run on PRs, merge groups, main pushes, and calls from full CI', () => {
  const header = fastWorkflow.split('\njobs:\n')[0];
  assert.match(header, /^  pull_request:$/m);
  assert.match(header, /^  push:\n    branches:\n      - main$/m);
  assert.match(header, /^  workflow_call:$/m);
  assert.match(header, /^  merge_group:\n    types: \[checks_requested\]$/m);
  assert.doesNotMatch(header, /^  (schedule|workflow_dispatch):/m);
});

test('full CI runs daily, manually, or on a labeled pull request', () => {
  const header = workflow.split('\njobs:\n')[0];
  assert.match(header, /^  schedule: \[cron: '40 1 \* \* \*'\]$/m);
  assert.match(header, /^  workflow_dispatch:$/m);
  assert.match(header, /^  pull_request:\n    types: \[labeled, synchronize, reopened\]$/m);
  assert.doesNotMatch(header, /^  (push|workflow_call):/m);
});

test('nested fast CI cannot share a concurrency group with its caller or main pushes', () => {
  // github.workflow is inherited from the caller. Literal prefixes avoid
  // self-deadlock; including the event separates nested checks from push CI.
  assert.match(fastWorkflow, /group: ci-fast-\$\{\{ github.ref \}\}-\$\{\{ github.event_name \}\}/);
  assert.match(workflow, /group: ci-full-\$\{\{ github.ref \}\}/);
});

function jobBlocks(source) {
  const jobs = source.split('\njobs:\n')[1];
  const starts = [...jobs.matchAll(/^  ([\w-]+):\n/gm)];
  return new Map(starts.map((match, i) => [match[1],
    jobs.slice(match.index, starts[i + 1]?.index ?? jobs.length)]));
}

const fastJobs = jobBlocks(fastWorkflow);
const fullJobs = jobBlocks(workflow);
test('required checks and deferred coverage stay in their respective workflows', () => {
  assert.deepEqual([...fastJobs.keys()].sort(), [
    'test-openraft-core-crates', 'test-crate-tests', 'stores', 'rt-tokio', 'multiraft',
    'openraft-feature-test', 'tests-feature-test', 'rt-sim', 'tests-rt-sim',
    'detsim', 'detsim-threshold', 'lint', 'examples-check',
  ].sort());
  assert.deepEqual([...fullJobs.keys()].sort(), [
    'plan', 'fast', 'test-release-build', 'openraft-test-bench', 'bench-minimal',
    'bench-durable-rocks', 'rt-monoio', 'rt-compio', 'tests-rt-sim-random', 'wasm',
    'metrics-otel', 'examples', 'jepsen-app',
  ].sort());
});

test('full CI reuses the fast workflow from the same commit', () => {
  assert.match(fullJobs.get('fast'), /^    uses: \.\/\.github\/workflows\/ci.yaml$/m);
});

for (const [name, body] of fastJobs) {
  test(`${name} runs unconditionally without the daily plan`, () => {
    assert.doesNotMatch(body, /^    (needs|if):/m);
    assert.ok(!fullJobs.has(name), 'fast job must not be duplicated in full CI');
  });
}

test('the plan skips a pull request without the full-ci label before it takes a runner', () => {
  assert.match(fullJobs.get('plan'), /^    if: github.event_name != 'pull_request' \|\| contains\(github.event.pull_request.labels.\*.name, 'full-ci'\)$/m);
});

test('a pull request runs the Jepsen matrix only with the full-ci label', () => {
  assert.match(jepsenWorkflow, /^  pull_request:\n(?:    #.*\n)*    types: \[opened, synchronize, reopened, labeled\]$/m);
  const jepsen = jobBlocks(jepsenWorkflow).get('jepsen');
  assert.match(jepsen, /^    if: github.event_name != 'pull_request' \|\| contains\(github.event.pull_request.labels.\*.name, 'full-ci'\)$/m);
});

for (const [name, body] of fullJobs) {
  if (name === 'plan') continue;
  const output = name === 'fast' ? 'fast' : 'run';
  test(`${name} is gated by the daily history check`, () => {
    assert.match(body, /^    needs: plan$/m);
    assert.match(body, new RegExp(`^    if: needs.plan.outputs.${output} == 'true'$`, 'm'));
  });
}
