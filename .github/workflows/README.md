## Fast and daily CI

Two workflows separate required checks from delayed coverage:

- **`ci.yaml`:** runs on pull requests, merge groups, and pushes to `main`. It contains
  core/macros/membership tests, integration and feature tests, store tests,
  Tokio tests, Multi-Raft tests, simulated-runtime tests, both deterministic
  simulation suites, lint/documentation/security checks, and a type check of
  every example and benchmark (`make check-examples`). All jobs run
  unconditionally. `workflow_call` also lets the full workflow reuse these
  definitions.
- **`ci-full.yaml`:** runs daily at 01:40 UTC. It calls `ci.yaml` from the same
  commit and adds all examples on stable and nightly (including demo scripts),
  release and benchmark builds, Monoio/Compio runtimes, the integration tests on
  the simulated runtime under 32 random schedules, WASM, metrics integration,
  and the Jepsen app check. Only this workflow has the history-check plan.
- **Manual (`workflow_dispatch` on `ci-full.yaml`):** always run the full suite
  on the selected branch, even if that commit has already passed. Use the
  Actions UI or `gh workflow run ci-full.yaml --ref <branch>`.
- **Labeled pull request:** a pull request with the `full-ci` label runs the
  jobs of `ci-full.yaml` on each push, except the `fast` job, because `ci.yaml`
  already runs on the pull request. If it changes a path that `jepsen.yml`
  watches, it also runs the Jepsen matrix. Add the label to a change of storage,
  recovery or the public API, so that the example and benchmark tests run
  before it lands. Without the label, the plan job is skipped before it takes a
  runner, and every other job of the workflow shows as skipped.

The daily run uses the latest default-branch commit (`main`), not every commit
merged that day. It skips expensive jobs if a scheduled or manual full run on
that exact branch and SHA has already succeeded. A successful fast run does not
count. Commits without a successful full run are retried the next day after a
failure or cancellation. Manual dispatch bypasses the history check. If the
history API fails, the plan fails visibly rather than silently skipping tests.
The workflows use distinct literal concurrency prefixes, because a reusable
workflow inherits the caller's `github.workflow` value. The fast workflow also
includes the event in its group, separating nested checks from main-push checks.
Thus full runs cannot deadlock on their own nested checks or have those checks
replaced by a pending main-push run. Detection is normally within one schedule
interval plus CI runtime; GitHub schedules may be delayed.

Routine CI runs 25 test/check jobs, with no planning job. Full runs run 83 jobs,
those 25 included, plus one small planning job. `jepsen.yml` runs its full
scenarios on pushes to `main`, daily at 02:30 UTC, and on a pull request with
the `full-ci` label, and checks Jepsen-specific PR changes before merging.
`fuzz.yml` runs the turmoil fuzzer over 1,000 new seeds per membership type
daily at 03:10 UTC; see `tests-turmoil/README.md`.

### Mutation testing

`mutants.yml` runs [cargo-mutants](https://mutants.rs/) over the core modules
that `.cargo/mutants.toml` names: `engine`, `raft_state`, `progress`,
`replication`, `vote`, `membership` and `storage` of `openraft`, and the
`membership` crate. Each mutant runs the unit tests of its crate, with the
`serde` feature.

- **Pull request:** a pull request that changes those modules tests the
  mutants on its changed lines, and lists the ones that no test kills in its
  job summary. A survivor does not fail the pull request.
- **Weekly:** on Sundays at 04:00 UTC, and by hand, every mutant runs, in 16
  shards. The `Mutants report` job lists the survivors in its summary, and
  fails while any mutant survives, so that a failure report opens.

Kill a survivor with a test, or accept it, with its reason, in the
`exclude_re` list of `.cargo/mutants.toml`; an accepted mutant no longer runs.
`cargo mutants --file 'openraft/src/vote/**'` runs one module locally.

### Failure reports

No pull request waits for the runs of `full-ci`, `jepsen`, `fuzz` and `mutants` on `main`, so
`ci-failure-report.yml` reports their failures. For each job that fails in a
scheduled, pushed or dispatched run on `main`, it opens an issue titled
`CI failure: <workflow> / <job>` with the `ci-failure` label, which quotes the
job's error lines. A later failure of the same job, while that issue is open, is
added to it as a comment, so a flaky job collects its failures in one place.
A person closes the issue once the cause is fixed. Run it by hand with a
`run_id` to report a past run. `make ci-check` tests the script.

### Required checks

Keep only the fast suite's checks required for merging. The daily-only jobs
(`test-release-build` / `Build`, `openraft-test-bench`, `bench-minimal`,
`bench-durable-rocks`, `rt-monoio`, `rt-compio`, `tests-rt-sim-random`, `wasm`,
`metrics-otel`, `examples`, and `jepsen-app` / `jepsen app`, including matrix
variants) must not be required by branch protection or rulesets. They run on a
pull request only when it carries the `full-ci` label, so they are not pre-merge
coverage of every PR. The fast job `Examples and benchmarks build` runs on every
pull request, so it can be required.
Neither `Full CI plan` nor the former `CI plan` should be required: fast checks
no longer depend on a plan. The fast job names are unchanged for PRs; full-run
checks called through `fast` have a caller prefix and should not be required.
Repository settings are managed separately; this workflow change does not
update them.

Run `make ci-check` to test triggers, reuse, and daily history gating locally.
It uses Node.js's built-in test runner, with no package installation. The lint
job runs it too. GitHub's normal workflow failure notifications apply to daily
failures; configure Actions notifications for the maintainers responsible for
triage.

## Action and App used for CI

- **slash-commands**: Trigger some command when a slash-commond, e.g. `/help` presents in a issue comment:
  https://github.com/marketplace/actions/slash-commands

- **github-script**: Call github API in action:
  https://github.com/actions/github-script

- **peter-evans/create-or-update-comment**:
  https://github.com/marketplace/actions/create-or-update-comment

- **actions-ecosystem/action-add-assignees**: add assignee:
  https://github.com/marketplace/actions/actions-ecosystem-action-add-assignees

## Action hints

### Trigger command when `/xxx` is commented:

```yaml
    steps:
      - name: Check for Command
        id: command
        uses: xt0rted/slash-command-action@v1
        with:
          repo-token: ${{ secrets.GITHUB_TOKEN }}
          command: test
          reaction: "true"
          reaction-type: "eyes"
          allow-edits: "false"
          permission-level: admin
      - name: Act on the command
        run: echo "The command was '${{ steps.command.outputs.command-name }}' with arguments '${{ steps.command.outputs.command-arguments }}'"
```

### Assign an issue to an assignee:

With `github-script`:

```
- uses: actions/github-script@v5
  with:
    script: |
      github.rest.issues.addAssignees({
        issue_number: context.issue.number,
        owner: context.repo.owner,
        repo: context.repo.repo,
        assignees: [context.payload.sender.login]
      })
```

With

### Create Comment:

With `github-script`:

```yaml
- uses: actions/github-script@v5
  with:
    script: |
      github.rest.issues.createComment({
        issue_number: context.issue.number,
        owner: context.repo.owner,
        repo: context.repo.repo,
        body: [
                'Get help or engage by:',
                '',
                '- `/help` : to print help messages.',
                '- `/assignme` : to assign this issue to you.',
              ].join('\n')
      })
```

### Trigger command when PR/issue is created


```yaml
jobs:
  pr_commented:
    # This job only runs for pull request comments
    name: PR comment
    if: ${{ github.event.issue.pull_request }}
    runs-on: ubuntu-latest
    steps:
      - run: |
          echo "Comment on PR #${{ github.event.issue.number }}"

  issue_commented:
    # This job only runs for issue comments
    name: Issue comment
    if: ${{ !github.event.issue.pull_request }}
    runs-on: ubuntu-latest
    steps:
      - run: |
          echo "Comment on issue #${{ github.event.issue.number }}"
```
