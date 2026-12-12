//! Which node the writes go to, and finding the next one after a failed attempt, as
//! `process_profile.py`'s `Cluster.leading()` does.

use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::Value;
use tokio::time::Instant;

/// The longest a `/metrics` request of a discovery may take, as in `process_profile.py`.
const METRICS_TIMEOUT: Duration = Duration::from_millis(300);

/// The nodes and the one the workers send writes to, shared by every worker.
pub(crate) struct Leader {
    /// Each node's ID and API address, `host:port`, in the order discovery asks them.
    nodes: Vec<(u64, String)>,
    current: AtomicU64,
}

impl Leader {
    /// `current` must be one of `nodes`.
    pub(crate) fn new(nodes: Vec<(u64, String)>, current: u64) -> Result<Self, String> {
        if !nodes.iter().any(|(id, _)| *id == current) {
            return Err(format!("leader {current} is not one of the nodes"));
        }
        Ok(Self {
            nodes,
            current: AtomicU64::new(current),
        })
    }

    /// The node writes go to, and its API address.
    pub(crate) fn current(&self) -> (u64, &str) {
        let id = self.current.load(Ordering::Relaxed);
        (id, self.address(id).expect("only a known node becomes the leader"))
    }

    fn address(&self, id: u64) -> Option<&str> {
        self.nodes.iter().find(|(node, _)| *node == id).map(|(_, address)| address.as_str())
    }

    /// Ask each node in turn whom it takes for the leader, until one names a node that reports
    /// itself the leader, and send the writes there from now on. Return that node, or `None` when
    /// none was found before `deadline`.
    ///
    /// A node that cannot be asked is skipped, but an error asking the named leader ends the
    /// search, as `Cluster.leading()` raises it.
    pub(crate) async fn discover(&self, client: &reqwest::Client, deadline: Instant) -> Result<Option<u64>, String> {
        for (_, address) in &self.nodes {
            let Ok(view) = metrics(client, address, deadline).await else {
                continue;
            };
            let Some(named) = view["current_leader"].as_u64() else {
                continue;
            };
            let Some(named_address) = self.address(named) else {
                continue;
            };
            let probe = metrics(client, named_address, deadline).await?;
            if probe["state"] == "Leader" {
                self.current.store(named, Ordering::Relaxed);
                return Ok(Some(named));
            }
        }
        Ok(None)
    }
}

/// The `Ok` of a node's `/metrics`, asked for at most [`METRICS_TIMEOUT`] and not past `deadline`.
async fn metrics(client: &reqwest::Client, address: &str, deadline: Instant) -> Result<Value, String> {
    let timeout = deadline.saturating_duration_since(Instant::now()).min(METRICS_TIMEOUT);
    if timeout.is_zero() {
        return Err("the write's deadline passed before leader discovery".into());
    }
    let response = client.get(format!("http://{address}/metrics")).timeout(timeout).send().await;
    let reply: Value = response.map_err(|e| e.to_string())?.json().await.map_err(|e| e.to_string())?;
    match reply.get("Ok") {
        Some(ok) => Ok(ok.clone()),
        None => Err(format!("application error: {reply}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_leader_must_be_a_node() {
        let nodes = vec![(1, "a:1".to_string()), (2, "b:2".to_string())];
        let leader = Leader::new(nodes.clone(), 2).unwrap();
        assert_eq!((2, "b:2"), leader.current());
        assert!(Leader::new(nodes, 3).is_err());
    }
}
