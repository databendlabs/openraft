use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use anyhow::Context;
use anyhow::bail;
use app_http::Client;
use openraft::ServerState;
use openraft::async_runtime::WatchReceiver;
use openraft::type_config::TypeConfigExt;
use raft_kv_rocksdb::TypeConfig;
use serde_json::Value;
use tokio::net::TcpStream;

use crate::node::Node;
use crate::node::TIMEOUT;
use crate::util;

const OLD_PORT_BASE: u16 = 30_500;
const RECOVERED_PORT_BASE: u16 = 30_600;
const RECOVERY_TERM: u64 = 100;

#[test]
fn test_permanent_loss_of_quorum_recovery_drill() -> anyhow::Result<()> {
    TypeConfig::run(async { recovery_drill().await })
}

async fn recovery_drill() -> anyhow::Result<()> {
    tracing::info!("--- create a three-voter cluster and write the recovery fixture");
    let (mut survivor, mut old_a, mut old_b, committed_log_id) = {
        let survivor = Node::new(1, OLD_PORT_BASE).await?;
        let old_a = Node::new(2, OLD_PORT_BASE).await?;
        let old_b = Node::new(3, OLD_PORT_BASE).await?;
        survivor.initialize().await?;
        survivor.add_learner(&old_a).await?;
        let admission = survivor.add_learner(&old_b).await?;
        for id in [2, 3] {
            survivor.raft().wait(Some(TIMEOUT)).replication(id, Some(admission.log_id.index()), 0).await?;
        }
        survivor.raft().change_membership(BTreeSet::from([1, 2, 3]), false).await?;
        let committed = survivor.write("before-loss", "retained").await?;
        old_a.wait_applied(committed.log_id.index()).await?;
        old_b.wait_applied(committed.log_id.index()).await?;
        (survivor, old_a, old_b, committed.log_id)
    };
    let committed_index = committed_log_id.index();

    tracing::info!(
        committed_index,
        "--- stop every old replica and fence its client and Raft endpoints"
    );
    {
        survivor.stop().await?;
        old_a.stop().await?;
        old_b.stop().await?;
        assert_old_endpoints_fenced().await?;
    }

    tracing::info!(
        committed_index,
        "--- inspect copied stores before selecting the survivor"
    );
    let copies = tempfile::tempdir()?;
    let reports = {
        let survivor_copy = copy_store(survivor.dir(), &copies.path().join("survivor-1"))?;
        let old_a_copy = copy_store(old_a.dir(), &copies.path().join("survivor-2"))?;
        let old_b_copy = copy_store(old_b.dir(), &copies.path().join("survivor-3"))?;
        [
            run_preflight("survivor-1", &survivor_copy, copies.path().join("survivor-1.json"))?,
            run_preflight("survivor-2", &old_a_copy, copies.path().join("survivor-2.json"))?,
            run_preflight("survivor-3", &old_b_copy, copies.path().join("survivor-3.json"))?,
        ]
    };
    let selected = &reports[0]["selected_recovery_point"];
    let selected_index = selected["index"].as_u64().context("preflight selected a recovery index")?;
    assert_eq!(committed_index, selected_index);
    assert_eq!(committed_log_id.to_string(), selected["log_id"]);
    for report in &reports {
        assert_eq!(*selected, report["applied"]["last_applied"]);
        assert_eq!(*selected, report["selected_recovery_point"]);
        assert_eq!(Value::Null, report["persisted_commit"]);
        assert!(
            report["missing_evidence"]
                .as_array()
                .context("missing evidence is an array")?
                .iter()
                .any(|item| item.as_str().is_some_and(|text| text.contains("no persisted commit marker")))
        );
    }

    tracing::info!(
        selected_index,
        term = RECOVERY_TERM,
        "--- rewrite only the selected survivor outside Raft"
    );
    let membership_index = {
        let report = run_repair(survivor.dir())?;
        assert_eq!(RECOVERY_TERM, report["term"]);
        let index = report["membership_index"].as_u64().context("repair appended a membership entry")?;
        assert_eq!(selected_index + 1, index);
        index
    };

    tracing::info!(
        membership_index,
        "--- restart the repaired survivor on new endpoints and establish its one-voter quorum"
    );
    {
        survivor.restart_on(RECOVERED_PORT_BASE).await?;
        survivor.raft().trigger().elect(false).await?;
        survivor
            .raft()
            .wait(Some(TIMEOUT))
            .state(ServerState::Leader, "repaired survivor becomes leader")
            .await?;
        survivor.wait_applied(membership_index + 1).await?;
        assert_eq!(BTreeSet::from([1]), voters(&survivor)?);
        assert_eq!(
            types_kv::Response::new("retained", selected_index),
            survivor.read("before-loss").await?
        );
    }

    tracing::info!("--- add fresh IDs and form a new quorum without old replicas");
    let (fresh_a, fresh_b) = {
        let fresh_a = Node::new(4, RECOVERED_PORT_BASE).await?;
        let fresh_b = Node::new(5, RECOVERED_PORT_BASE).await?;
        survivor.add_learner(&fresh_a).await?;
        let admission = survivor.add_learner(&fresh_b).await?;
        for id in [4, 5] {
            survivor.raft().wait(Some(TIMEOUT)).replication(id, Some(admission.log_id.index()), 0).await?;
        }
        let changed = survivor.raft().change_membership(BTreeSet::from([1, 4, 5]), false).await?;
        fresh_a.wait_applied(changed.log_id.index()).await?;
        fresh_b.wait_applied(changed.log_id.index()).await?;
        assert_eq!(BTreeSet::from([1, 4, 5]), voters(&survivor)?);
        assert_eq!(BTreeSet::from([1, 4, 5]), voters(&fresh_a)?);
        assert_eq!(BTreeSet::from([1, 4, 5]), voters(&fresh_b)?);
        (fresh_a, fresh_b)
    };

    tracing::info!("--- verify new writes reach the fresh quorum and old endpoints stay fenced");
    {
        let written = survivor.write("new-quorum", "fresh-ids").await?;
        fresh_a.wait_applied(written.log_id.index()).await?;
        fresh_b.wait_applied(written.log_id.index()).await?;
        let expected = types_kv::Response::new("fresh-ids", written.log_id.index());
        assert_eq!(expected, fresh_a.read("new-quorum").await?);
        assert_eq!(expected, fresh_b.read("new-quorum").await?);
        assert_old_endpoints_fenced().await?;
    }

    tracing::info!("--- demonstrate that Raft does not fence an old replica without the external fence");
    {
        old_a.restart_on(RECOVERED_PORT_BASE).await?;
        assert_eq!(types_kv::Response::none(), old_a.read("new-quorum").await?);
        assert_eq!(BTreeSet::from([1, 2, 3]), voters(&old_a)?);
        old_a.stop().await?;
        assert_old_endpoints_fenced().await?;
        assert_eq!(BTreeSet::from([1, 4, 5]), voters(&survivor)?);
    }

    tracing::info!("--- remove the drill data after every recovery assertion succeeds");
    survivor.cleanup().await?;
    old_a.cleanup().await?;
    old_b.cleanup().await?;
    fresh_a.cleanup().await?;
    fresh_b.cleanup().await?;
    Ok(())
}

fn copy_store(source: &Path, destination: &Path) -> anyhow::Result<PathBuf> {
    copy_dir(source, destination)?;
    Ok(destination.to_path_buf())
}

fn copy_dir(source: &Path, destination: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(destination)?;
    for item in fs::read_dir(source)? {
        let item = item?;
        let source_path = item.path();
        let destination_path = destination.join(item.file_name());
        let file_type = item.file_type()?;
        if file_type.is_dir() {
            copy_dir(&source_path, &destination_path)?;
        } else if file_type.is_file() {
            fs::copy(source_path, destination_path)?;
        } else {
            bail!("cannot copy unsupported store entry {}", source_path.display());
        }
    }
    Ok(())
}

fn run_preflight(name: &str, data_dir: &Path, report_path: PathBuf) -> anyhow::Result<Value> {
    let executable = tool_path("CARGO_BIN_EXE_recovery-preflight")?;
    let output = Command::new(executable)
        .args([
            "--name",
            name,
            "--data-dir",
            data_dir.to_str().context("data directory is UTF-8")?,
            "--output",
            report_path.to_str().context("report path is UTF-8")?,
        ])
        .output()
        .context("run recovery-preflight")?;
    if !output.status.success() {
        bail!("recovery-preflight failed: {}", String::from_utf8_lossy(&output.stderr));
    }
    let report = fs::read_to_string(&report_path)?;
    let report: Value = serde_json::from_str(&report)?;
    tracing::info!(name, report = %serde_json::to_string(&report)?, "recovery-preflight report");
    Ok(report)
}

fn run_repair(data_dir: &Path) -> anyhow::Result<Value> {
    let executable = tool_path("CARGO_BIN_EXE_recovery-repair")?;
    let output = Command::new(executable)
        .args([
            "--data-dir",
            data_dir.to_str().context("data directory is UTF-8")?,
            "--node-id",
            "1",
            "--raft-addr",
            &util::raft_addr(RECOVERED_PORT_BASE, 1),
            "--api-addr",
            &util::api_addr(RECOVERED_PORT_BASE, 1),
            "--term",
            &RECOVERY_TERM.to_string(),
            "--confirm-permanent-loss",
        ])
        .output()
        .context("run recovery-repair")?;
    if !output.status.success() {
        bail!("recovery-repair failed: {}", String::from_utf8_lossy(&output.stderr));
    }
    let report: Value = serde_json::from_slice(&output.stdout)?;
    tracing::info!(report = %serde_json::to_string(&report)?, "recovery-repair report");
    Ok(report)
}

fn tool_path(variable: &str) -> anyhow::Result<PathBuf> {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .with_context(|| format!("Cargo did not provide {variable}; run this as an integration test"))
}

fn voters(node: &Node) -> anyhow::Result<BTreeSet<u64>> {
    let metrics_handle = node.raft().metrics();
    let metrics = metrics_handle.borrow_watched();
    let membership = metrics.membership.last.as_ref().context("node has a membership")?;
    Ok(membership.payload.voter_ids().collect())
}

async fn assert_old_endpoints_fenced() -> anyhow::Result<()> {
    for id in [1, 2, 3] {
        let api_addr = util::api_addr(OLD_PORT_BASE, id);
        let raft_addr = util::raft_addr(OLD_PORT_BASE, id);
        for address in [&api_addr, &raft_addr] {
            let connected = tokio::time::timeout(Duration::from_millis(500), TcpStream::connect(address)).await;
            if matches!(connected, Ok(Ok(_))) {
                bail!("fenced endpoint is still accepting connections: {address}");
            }
        }

        let client = Client::<TypeConfig>::new(id, api_addr.clone());
        let key = "before-loss".to_string();
        let read = tokio::time::timeout(Duration::from_secs(1), client.read(&key)).await;
        if matches!(read, Ok(Ok(_))) {
            bail!("fenced old client still received a response from {api_addr}");
        }
    }
    Ok(())
}
