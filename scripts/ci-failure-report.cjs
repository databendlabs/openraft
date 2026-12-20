// Report each failed job of a completed workflow run as a GitHub issue; see
// .github/workflows/ci-failure-report.yml. Each job has one open issue, so a flaky job collects
// its failures there as comments. A person closes the issue.

const LABEL = 'ci-failure';

// A line of a job log that names an error: a panic, a failed test, a compiler or apt error, a
// step that GitHub marks as failed, or the failed seed, the violations and the reproduce command
// of a fuzzer run.
const ERROR_LINE = /panicked at|^error(\[E\d+\])?: |^test .* FAILED$|##\[error\]|assertion .*failed|`Err` value|^E: |timed out|^=== FAILED at iteration |^  - Step \d+: |^  cargo run --bin fuzz.* --reproduce /;

// The most error lines that a report quotes, and the most characters of each.
const MAX_LINES = 20;
const MAX_LINE_LEN = 300;

// The title of the issue that collects the failures of `job` in `workflow`.
function issueTitle(workflow, job) {
  return `CI failure: ${workflow} / ${job}`;
}

// The first lines of `log` that name an error, without their timestamps and colors.
function errorLines(log) {
  const lines = [];
  for (const raw of log.split('\n')) {
    const line = raw.replace(/^\S+Z /, '').replace(/\x1b\[[0-9;]*m/g, '').trimEnd();
    if (ERROR_LINE.test(line) && !lines.includes(line)) {
      lines.push(line.slice(0, MAX_LINE_LEN));
      if (lines.length === MAX_LINES) break;
    }
  }
  return lines;
}

// The text that reports the failure of `job` in `run`, with the error lines of its log.
async function failureText(github, core, repo, run, job) {
  const steps = (job.steps ?? []).filter(step => step.conclusion === 'failure').map(step => step.name);
  let lines = [];
  try {
    const { data } = await github.rest.actions.downloadJobLogsForWorkflowRun({ ...repo, job_id: job.id });
    lines = errorLines(typeof data === 'string' ? data : Buffer.from(data).toString('utf8'));
  } catch (error) {
    core.warning(`Could not read the log of ${job.name}: ${error.message}`);
  }
  const trigger = run.event === 'schedule' ? 'a scheduled run' : `a run triggered by \`${run.event}\``;
  return [
    `[${job.name}](${job.html_url}) failed in [run ${run.run_number}](${run.html_url}) of `
      + `\`${run.name}\`, ${trigger} on \`${run.head_sha.slice(0, 9)}\`.`,
    steps.length > 0 ? `Failed steps: ${steps.map(step => `\`${step}\``).join(', ')}.` : '',
    lines.length > 0 ? `\`\`\`text\n${lines.join('\n')}\n\`\`\`` : 'No error line was found in the log.',
  ].filter(Boolean).join('\n\n');
}

// Open an issue for each failed job of the run that triggered this workflow, or of the run that
// a manual dispatch names, or comment on the job's open issue.
async function report({ github, context, core }) {
  const repo = { owner: context.repo.owner, repo: context.repo.repo };
  const run = context.eventName === 'workflow_dispatch'
    ? (await github.rest.actions.getWorkflowRun({ ...repo, run_id: Number(context.payload.inputs.run_id) })).data
    : context.payload.workflow_run;

  const jobs = await github.paginate(github.rest.actions.listJobsForWorkflowRun, {
    ...repo, run_id: run.id, filter: 'latest', per_page: 100,
  });
  const failed = jobs.filter(job => job.conclusion === 'failure' || job.conclusion === 'timed_out');
  if (failed.length === 0) {
    core.notice(`No job failed in run ${run.id}.`);
    return;
  }

  const open = await github.paginate(github.rest.issues.listForRepo, {
    ...repo, labels: LABEL, state: 'open', per_page: 100,
  });
  for (const job of failed) {
    const title = issueTitle(run.name, job.name);
    const body = await failureText(github, core, repo, run, job);
    const issue = open.find(candidate => candidate.title === title && !candidate.pull_request);
    if (issue) {
      await github.rest.issues.createComment({ ...repo, issue_number: issue.number, body });
      core.notice(`Added the failure to #${issue.number}: ${title}`);
    } else {
      const { data } = await github.rest.issues.create({ ...repo, title, body, labels: [LABEL] });
      core.notice(`Opened #${data.number}: ${title}`);
    }
  }
}

module.exports = report;
module.exports.errorLines = errorLines;
module.exports.issueTitle = issueTitle;
