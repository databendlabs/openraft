use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use openraft::Config;
use openraft::ServerState;
use openraft::impls::EmptyNode;

use crate::LogStore;
use crate::Membership;
use crate::Raft;
use crate::network::Network;
use crate::state_machine::StateMachine;

pub(crate) struct Cluster {
    pub(crate) nodes: BTreeMap<u64, (Raft, StateMachine, LogStore)>,
    network: Network,
    config: Arc<Config>,
}

impl Cluster {
    pub(crate) async fn new() -> anyhow::Result<Self> {
        Self::start(None).await
    }

    pub(crate) async fn persistent(directory: &Path) -> anyhow::Result<Self> {
        anyhow::ensure!(
            directory.is_dir(),
            "data directory must already exist: {}",
            directory.display()
        );
        Self::start(Some(directory)).await
    }

    async fn start(directory: Option<&Path>) -> anyhow::Result<Self> {
        let cluster = Self::open(directory).await?;
        if let Err(error) = cluster.bootstrap().await {
            return cluster.abort(error).await;
        }
        Ok(cluster)
    }

    /// Starts nodes 1, 2 and 3 on one network, with the membership that their logs hold.
    async fn open(directory: Option<&Path>) -> anyhow::Result<Self> {
        let config = Arc::new(
            Config {
                enable_tick: false,
                enable_heartbeat: false,
                enable_elect: false,
                enable_leader_restore: Some(false),
                // Without heartbeats only replication acks renew the leader lease, whose length
                // is `election_timeout_max`. A long lease keeps a write after an idle pause from
                // failing with `LeaseExpired`; elections never fire because ticking is off.
                election_timeout_min: 5_000,
                election_timeout_max: 10_000,
                // State and snapshots are volatile. Retain the entire log for restart replay.
                snapshot_policy: openraft::SnapshotPolicy::Never,
                ..Config::default()
            }
            .validate()?,
        );
        let mut cluster = Self {
            nodes: BTreeMap::new(),
            network: Network::default(),
            config,
        };
        for id in 1..=3 {
            if let Err(error) = cluster.open_node(id, directory).await {
                return cluster.abort(error).await;
            }
        }
        Ok(cluster)
    }

    /// Shuts down the started nodes and returns `error`.
    ///
    /// The network holds a `Raft` handle of every node and each node holds the network, so a
    /// dropped cluster leaves its nodes running and their log directories locked.
    async fn abort<T>(self, error: anyhow::Error) -> anyhow::Result<T> {
        if let Err(shutdown_error) = self.shutdown().await {
            tracing::error!(%shutdown_error, "failed to shut down the cluster after a setup error");
        }
        Err(error)
    }

    /// Starts node `id` with a fresh state machine and its log in `directory`, or in memory.
    async fn open_node(&mut self, id: u64, directory: Option<&Path>) -> anyhow::Result<()> {
        let log = match directory {
            None => LogStore::default(),
            Some(directory) => {
                let path = directory.join(id.to_string());
                std::fs::create_dir_all(&path)?;
                std::fs::File::open(directory)?.sync_all()?;
                LogStore::open(&path)?
            }
        };
        let state = StateMachine::default();
        let raft = Raft::new(
            id,
            self.config.clone(),
            self.network.clone(),
            log.clone(),
            state.clone(),
        )
        .await?;
        self.network.insert(id, raft.clone()).await;
        self.nodes.insert(id, (raft, state, log));
        Ok(())
    }

    /// Makes node 1 the leader of voters 1, 2 and 3.
    ///
    /// Node 1 durably initializes itself as the only voter before it adds the others, so a restart
    /// can interrupt this bootstrap. Reopening such a cluster completes the learner and voter
    /// changes that node 1's committed membership still lacks.
    async fn bootstrap(&self) -> anyhow::Result<()> {
        let leader = &self.nodes[&1].0;
        if leader.is_initialized().await? {
            // Check first: under a membership without voter 1, the election would only time out.
            let membership = leader
                .with_raft_state(|st| {
                    st.membership_state.effective().map(|entry| entry.payload.clone()).unwrap_or_default()
                })
                .await?;
            ensure_bootstrap_stage(&membership)?;
            leader.trigger().elect(false).await?;
            // A reopened node starts as a follower, so Leader state proves it won this election.
            // A client write also needs the leader lease that a quorum ack grants.
            leader
                .wait(Some(Duration::from_secs(5)))
                .leader_with_quorum_acked(None, "recovered leader can accept writes")
                .await?;
        } else {
            leader.initialize(BTreeSet::from([1])).await?;
        }
        wait_leader_log_committed(leader).await?;

        // Committing the leader's blank entry also commits the membership entry before it, the
        // last stage that the bootstrap reached.
        let membership = leader
            .with_raft_state(|st| {
                st.membership_state.committed().map(|entry| entry.payload.clone()).unwrap_or_default()
            })
            .await?;
        let voters = BTreeSet::from([1, 2, 3]);
        if *membership.get_joint_config() == [voters.clone()] {
            return Ok(());
        }
        let current_voters = membership.voter_ids().collect::<BTreeSet<_>>();
        for &id in voters.difference(&current_voters) {
            if membership.get_node(&id).is_none() {
                leader.add_learner(id, EmptyNode {}, true).await?;
            }
        }
        // Reopened learners have no progress in this term yet. Wait for every promoted learner
        // to replicate through the last admission, not just the entry that admitted it.
        let wait = leader.wait(Some(Duration::from_secs(5)));
        for &id in voters.difference(&current_voters) {
            wait.replication(id, None, 0).await?;
        }
        leader.change_membership(voters, false).await?;
        Ok(())
    }

    pub(crate) async fn stop_node(&mut self, id: u64) -> anyhow::Result<()> {
        self.network.0.write().await.remove(&id);
        let (raft, _, _) = self.nodes.remove(&id).expect("running node");
        raft.shutdown().await?;
        Ok(())
    }

    pub(crate) async fn restart_node(&mut self, id: u64, directory: &Path) -> anyhow::Result<()> {
        let log = LogStore::open(&directory.join(id.to_string()))?;
        let state = StateMachine::default();
        let raft = Raft::new(
            id,
            self.config.clone(),
            self.network.clone(),
            log.clone(),
            state.clone(),
        )
        .await?;
        self.network.insert(id, raft.clone()).await;
        self.nodes.insert(id, (raft, state, log));
        Ok(())
    }

    pub(crate) async fn wait_applied(&self, index: u64) -> anyhow::Result<()> {
        for (id, (raft, _, _)) in &self.nodes {
            raft.wait(Some(Duration::from_secs(5)))
                .applied_index_at_least(Some(index), format!("node {id} applied archive"))
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn shutdown(self) -> anyhow::Result<()> {
        for (raft, _, _) in self.nodes.values() {
            raft.shutdown().await?;
        }
        self.network.clear().await;
        Ok(())
    }
}

/// Fails unless `membership` is a stage that bootstrapping voters 1, 2 and 3 from node 1 writes:
/// voter 1 with learners among nodes 2 and 3, the joint config of voter 1 and voters 1, 2 and 3,
/// or voters 1, 2 and 3.
fn ensure_bootstrap_stage(membership: &Membership) -> anyhow::Result<()> {
    let first = BTreeSet::from([1]);
    let last = BTreeSet::from([1, 2, 3]);
    let configs = membership.get_joint_config();
    let is_stage = *configs == [first.clone()] || *configs == [first, last.clone()] || *configs == [last.clone()];
    let known_nodes = membership.nodes().all(|(id, _)| last.contains(id));
    anyhow::ensure!(
        is_stage && known_nodes,
        "node 1 holds membership {membership}, which bootstrapping voters 1, 2 and 3 never writes; \
         start from an empty data directory"
    );
    Ok(())
}

/// Waits until `leader` is the leader and has committed an entry of its own term.
///
/// A leader rejects a membership change with `UncommittedLeaderLog` until then.
async fn wait_leader_log_committed(leader: &Raft) -> anyhow::Result<()> {
    leader
        .wait(Some(Duration::from_secs(5)))
        .metrics(
            |m| {
                m.state == ServerState::Leader
                    && m.cluster_committed.as_ref().is_some_and(|log_id| log_id.leader_id.term == m.current_term)
            },
            "leader committed an entry of its term",
        )
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::collections::BTreeSet;
    use std::time::Duration;

    use openraft::async_runtime::WatchReceiver;
    use openraft::impls::EmptyNode;

    use super::Cluster;
    use super::wait_leader_log_committed;
    use crate::ArchiveBuffer;
    use crate::LogStore;
    use crate::Membership;
    use crate::Payload;

    #[tokio::test]
    async fn reopen_completes_an_interrupted_bootstrap() -> anyhow::Result<()> {
        // Each fixture is the learners that the bootstrap added, and whether it then wrote the
        // joint config of voter 1 and voters 1, 2 and 3.
        let fixtures: [(&[u64], bool); 4] = [(&[], false), (&[2], false), (&[2, 3], false), (&[2, 3], true)];
        for (learners, joint) in fixtures {
            let directory = tempfile::TempDir::new()?;

            tracing::info!(
                ?learners,
                joint,
                "persist the membership of a bootstrap that stopped here"
            );
            {
                let cluster = Cluster::open(Some(directory.path())).await?;
                let leader = &cluster.nodes[&1].0;
                leader.initialize(BTreeSet::from([1])).await?;
                wait_leader_log_committed(leader).await?;
                for id in learners {
                    leader.add_learner(*id, EmptyNode {}, true).await?;
                }
                if joint {
                    let wait = leader.wait(Some(Duration::from_secs(5)));
                    for &id in learners {
                        wait.replication(id, None, 0).await?;
                    }
                    let configs = vec![BTreeSet::from([1]), BTreeSet::from([1, 2, 3])];
                    let nodes = BTreeMap::from([(1, EmptyNode {}), (2, EmptyNode {}), (3, EmptyNode {})]);
                    leader.append_membership(Membership::new(configs, nodes)?, Payload::Blank, []).await?;
                }
                cluster.shutdown().await?;
            }

            tracing::info!(
                ?learners,
                joint,
                "reopen, then check the voters and that every node applies a write"
            );
            {
                let cluster = Cluster::persistent(directory.path()).await?;
                let response = cluster.nodes[&1].0.client_write(ArchiveBuffer::new("key", "resumed")?).await?;
                cluster.wait_applied(response.log_id.index()).await?;
                for (id, (raft, state, _)) in &cluster.nodes {
                    let membership = raft.metrics().borrow_watched().membership.last.clone().unwrap();
                    assert_eq!(
                        vec![BTreeSet::from([1, 2, 3])],
                        *membership.payload.get_joint_config(),
                        "voters of node {id}"
                    );
                    assert_eq!("resumed", state.get("key").await.unwrap().archived().value.as_str());
                }
                cluster.shutdown().await?;
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn reopen_keeps_a_complete_membership() -> anyhow::Result<()> {
        let directory = tempfile::TempDir::new()?;

        tracing::info!("bootstrap voters 1, 2 and 3, and record the membership entry");
        let membership = {
            let cluster = Cluster::persistent(directory.path()).await?;
            let membership = cluster.nodes[&1].0.metrics().borrow_watched().membership.last.clone().unwrap();
            cluster.shutdown().await?;
            membership
        };

        tracing::info!(log_id = ?membership.log_id(), "reopen and check that no membership entry is added");
        {
            let cluster = Cluster::persistent(directory.path()).await?;
            let reopened = cluster.nodes[&1].0.metrics().borrow_watched().membership.last.clone();
            assert_eq!(Some(membership), reopened);
            cluster.shutdown().await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn reopen_rejects_a_membership_that_bootstrap_never_writes() -> anyhow::Result<()> {
        let directory = tempfile::TempDir::new()?;

        tracing::info!("initialize node 1 with voters 1 and 2");
        {
            let cluster = Cluster::open(Some(directory.path())).await?;
            cluster.nodes[&1].0.initialize(BTreeSet::from([1, 2])).await?;
            cluster.shutdown().await?;
        }

        tracing::info!("reopen: setup fails and releases the log directories");
        {
            let error = Cluster::persistent(directory.path()).await.err().expect("setup fails");
            assert!(error.to_string().contains("never writes"), "{error:#}");
            Cluster::open(Some(directory.path())).await?.shutdown().await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn failed_open_releases_started_nodes() -> anyhow::Result<()> {
        let directory = tempfile::TempDir::new()?;
        std::fs::create_dir(directory.path().join("3"))?;

        tracing::info!("hold the lock of node 3's log so that opening it fails");
        {
            let _held = LogStore::open(&directory.path().join("3"))?;
            assert!(Cluster::persistent(directory.path()).await.is_err());
        }

        tracing::info!("open again: nodes 1 and 2 released their log directories");
        Cluster::persistent(directory.path()).await?.shutdown().await
    }
}
