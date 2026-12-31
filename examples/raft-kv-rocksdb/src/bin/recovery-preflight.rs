use std::error::Error;
use std::fs;
use std::path::PathBuf;

use clap::Parser;
use openraft::RaftLogReader;
use openraft::alias::LogIdOf;
use openraft::storage::RaftLogStorage;
use raft_kv_rocksdb::TypeConfig;
use serde::Serialize;
use sm_rocks::RocksStateMachineReadOnly;

#[derive(Parser, Debug)]
#[command(about = "Inspect a copied raft-kv-rocksdb store without changing it")]
struct Opt {
    /// Name written into the report for this copied survivor.
    #[arg(long)]
    name: String,

    /// Root directory containing the `log` and `sm` databases.
    #[arg(long, value_name = "PATH")]
    data_dir: PathBuf,

    /// Write the JSON report to this path as well as stdout.
    #[arg(long, value_name = "PATH")]
    output: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
struct Report {
    adapter: &'static str,
    name: String,
    data_dir: String,
    snapshot: SnapshotReport,
    applied: AppliedReport,
    stored_vote: Option<String>,
    persisted_commit: Option<LogPosition>,
    log: LogReport,
    greatest_known_commit: Option<LogPosition>,
    selected_recovery_point: Option<LogPosition>,
    committed_evidence: Vec<&'static str>,
    selection_reason: String,
    missing_evidence: Vec<&'static str>,
    limitations: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
struct SnapshotReport {
    active_generation: String,
    last_log: Option<LogPosition>,
    last_membership: Option<LogPosition>,
}

#[derive(Debug, Serialize)]
struct AppliedReport {
    last_applied: Option<LogPosition>,
    last_membership: Option<LogPosition>,
}

#[derive(Debug, Serialize)]
struct LogReport {
    first_retained: Option<LogPosition>,
    last_purged: Option<LogPosition>,
    last_retained: Option<LogPosition>,
}

#[derive(Debug, Serialize)]
struct LogPosition {
    log_id: String,
    index: u64,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let options = Opt::parse();
    let report = inspect(&options).await?;
    let json = serde_json::to_string_pretty(&report)?;

    if let Some(output) = options.output {
        fs::write(output, &json)?;
    }
    println!("{json}");
    Ok(())
}

async fn inspect(options: &Opt) -> Result<Report, Box<dyn Error>> {
    let state_machine = RocksStateMachineReadOnly::<TypeConfig>::open(options.data_dir.join("sm"))?;
    let snapshot = state_machine.snapshot_meta()?;
    let applied = state_machine.applied_state()?;

    let mut log_store = log_rocks::RocksLogStore::<TypeConfig>::open_read_only(options.data_dir.join("log"))?;
    let log_state = log_store.get_log_state().await?;
    let first_retained = log_store.first_log_id()?;
    let stored_vote = log_store.read_vote().await?.map(|vote| vote.to_string());
    let persisted_commit = log_store.read_committed().await?;

    let applied_log = applied.last_applied.as_ref().map(|position| position.log_id);
    let persisted_commit_log = persisted_commit;
    let (greatest_known_commit, committed_evidence) = greatest_known_commit(applied_log, persisted_commit_log);

    let retained_log_contains_commit = if let Some(candidate) = &greatest_known_commit {
        let entries = log_store.try_get_log_entries(candidate.index()..=candidate.index()).await?;
        entries.first().is_some_and(|entry| entry.log_id() == *candidate)
    } else {
        false
    };
    let applied_contains_commit = greatest_known_commit
        .as_ref()
        .is_some_and(|candidate| applied.last_applied.as_ref().is_some_and(|position| position.log_id >= *candidate));

    let selected_recovery_point =
        greatest_known_commit.filter(|_| retained_log_contains_commit || applied_contains_commit);

    let mut missing_evidence = Vec::new();
    if snapshot.last_log_id().is_none() {
        missing_evidence.push("snapshot metadata has no last_log_id");
    }
    if applied.last_applied.is_none() {
        missing_evidence.push("state machine has no persisted last_applied position");
    }
    if persisted_commit_log.is_none() {
        missing_evidence
            .push("log store has no persisted commit marker: log-rocks uses the default no-op implementation");
    }
    if log_state.last_log_id.is_none() {
        missing_evidence.push("log store has no retained tail entry");
    }

    let selection_reason = selection_reason(
        greatest_known_commit.as_ref(),
        &committed_evidence,
        applied_contains_commit,
        retained_log_contains_commit,
        selected_recovery_point.is_some(),
    );

    Ok(Report {
        adapter: "raft-kv-rocksdb (log-rocks + sm-rocks)",
        name: options.name.clone(),
        data_dir: options.data_dir.display().to_string(),
        snapshot: SnapshotReport {
            active_generation: state_machine.generation_path().display().to_string(),
            last_log: snapshot.last_log_id().map(log_position),
            last_membership: snapshot.last_membership().map(|position| log_position(&position.log_id)),
        },
        applied: AppliedReport {
            last_applied: applied.last_applied.as_ref().map(|position| log_position(&position.log_id)),
            last_membership: applied.last_membership.as_ref().map(|position| log_position(&position.log_id)),
        },
        stored_vote,
        persisted_commit: persisted_commit_log.as_ref().map(log_position),
        log: LogReport {
            first_retained: first_retained.as_ref().map(log_position),
            last_purged: log_state.last_purged_log_id.as_ref().map(log_position),
            last_retained: log_state.last_log_id.as_ref().map(log_position),
        },
        greatest_known_commit: greatest_known_commit.as_ref().map(log_position),
        selected_recovery_point: selected_recovery_point.as_ref().map(log_position),
        committed_evidence,
        selection_reason,
        missing_evidence,
        limitations: vec![
            "This report inspects one copied survivor only.",
            "A single survivor cannot prove that it contains every write acknowledged by a quorum.",
            "The retained log tail is not commitment evidence; entries after the selected point may be uncommitted.",
        ],
    })
}

fn greatest_known_commit(
    applied: Option<LogIdOf<TypeConfig>>,
    persisted: Option<LogIdOf<TypeConfig>>,
) -> (Option<LogIdOf<TypeConfig>>, Vec<&'static str>) {
    let mut evidence = Vec::new();
    if applied.is_some() {
        evidence.push("state_machine.applied");
    }
    if persisted.is_some() {
        evidence.push("log_store.persisted_commit");
    }

    let greatest = match (applied, persisted) {
        (None, None) => None,
        (Some(log_id), None) | (None, Some(log_id)) => Some(log_id),
        (Some(applied), Some(persisted)) => Some(std::cmp::max(applied, persisted)),
    };
    (greatest, evidence)
}

fn selection_reason(
    candidate: Option<&LogIdOf<TypeConfig>>,
    evidence: &[&str],
    applied_contains: bool,
    log_contains: bool,
    selected: bool,
) -> String {
    let Some(candidate) = candidate else {
        return "No applied position or persisted commit marker was found; this copy does not provide a recovery point.".to_string();
    };

    if !selected {
        return format!(
            "The greatest known committed point is {candidate}, from {evidence:?}, but this copy does not show that point in the applied state or retained log. Do not use it without another copy or a repair-specific explanation."
        );
    }

    let mut held_by = Vec::new();
    if applied_contains {
        held_by.push("the applied state");
    }
    if log_contains {
        held_by.push("the retained log");
    }
    format!(
        "Selected {candidate} as the greatest committed point evidenced by {evidence:?}; this copy holds it in {}. The log tail was not used as commitment evidence.",
        held_by.join(" and ")
    )
}

fn log_position(log_id: &LogIdOf<TypeConfig>) -> LogPosition {
    LogPosition {
        log_id: log_id.to_string(),
        index: log_id.index(),
    }
}
