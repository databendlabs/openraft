use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::error::Error;
use std::io;
use std::path::PathBuf;

use clap::ArgAction;
use clap::Parser;
use log_rocks::RocksLogStore;
use openraft::Membership;
use openraft::NodeInfo;
use openraft::RaftLogReader;
use openraft::Vote;
use openraft::alias::EntryOf;
use openraft::alias::LeaderIdOf;
use openraft::alias::VoteOf;
use openraft::storage::RaftLogStorage;
use openraft::storage::RaftLogStorageExt;
use openraft::vote::RaftLeaderId;
use raft_kv_rocksdb::TypeConfig;
use serde::Serialize;

#[derive(Parser, Debug)]
#[command(about = "Rewrite a stopped raft-kv-rocksdb store for permanent quorum-loss recovery")]
struct Opt {
    /// Root directory containing the `log` and `sm` databases.
    #[arg(long, value_name = "PATH")]
    data_dir: PathBuf,

    /// ID of the survivor that will become the only voter.
    #[arg(long)]
    node_id: u64,

    /// Raft address stored for the recovered survivor.
    #[arg(long)]
    raft_addr: String,

    /// Application address stored for the recovered survivor.
    #[arg(long)]
    api_addr: String,

    /// A term greater than every vote and log ID found on every survivor copy.
    #[arg(long)]
    term: u64,

    /// Confirm that the old quorum is permanently lost and every other replica is fenced.
    #[arg(long, action = ArgAction::SetTrue)]
    confirm_permanent_loss: bool,
}

#[derive(Debug, Serialize)]
struct RepairReport {
    data_dir: String,
    node_id: u64,
    term: u64,
    membership_log_id: String,
    membership_index: u64,
    warning: &'static str,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let options = Opt::parse();
    if !options.confirm_permanent_loss {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing offline recovery without --confirm-permanent-loss",
        )
        .into());
    }

    let report = repair(options).await?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

async fn repair(options: Opt) -> Result<RepairReport, Box<dyn Error>> {
    let mut logs = RocksLogStore::<TypeConfig>::open(options.data_dir.join("log"))?;
    let state = logs.get_log_state().await?;
    let last_log_id = state.last_log_id.ok_or_else(|| invalid("log store has no last log ID"))?;
    let stored_vote = logs.read_vote().await?.ok_or_else(|| invalid("log store has no stored vote"))?;

    if options.term <= stored_vote.leader_id().term {
        return Err(invalid(format!(
            "recovery term {} must be greater than stored vote term {}",
            options.term,
            stored_vote.leader_id().term
        ))
        .into());
    }
    if options.term <= last_log_id.leader_id.term {
        return Err(invalid(format!(
            "recovery term {} must be greater than last log term {}",
            options.term, last_log_id.leader_id.term
        ))
        .into());
    }

    let index = last_log_id.index().checked_add(1).ok_or_else(|| invalid("last log index is u64::MAX"))?;
    let vote: VoteOf<TypeConfig> = Vote::<LeaderIdOf<TypeConfig>>::new_committed(options.term, options.node_id);
    let membership = Membership::new(
        vec![BTreeSet::from([options.node_id])],
        BTreeMap::from([(options.node_id, NodeInfo::new(options.raft_addr, options.api_addr))]),
    )?;
    let entry =
        EntryOf::<TypeConfig>::new_membership(openraft::LogId::new(vote.leader_id().to_committed(), index), membership);

    logs.save_vote(&vote).await?;
    logs.blocking_append([entry.clone()]).await?;

    Ok(RepairReport {
        data_dir: options.data_dir.display().to_string(),
        node_id: options.node_id,
        term: options.term,
        membership_log_id: entry.log_id().to_string(),
        membership_index: index,
        warning: "This rewrites membership outside Raft; keep every old replica and client fenced.",
    })
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
