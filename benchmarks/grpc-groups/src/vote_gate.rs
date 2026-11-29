use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;
use std::sync::Mutex;

use tokio::sync::oneshot;

/// The lanes of a [`VoteGate`] that have a request in flight, by group id and target node id. A
/// lane holds the sender that hands it to the request that waits, if any.
type Lanes = Arc<Mutex<HashMap<(u64, u64), Option<oneshot::Sender<VotePermit>>>>>;

/// Lets one vote or pre-vote of each group to each target node go out at a time.
///
/// Openraft sends every vote and pre-vote that an election needs, and keeps each in flight until
/// the network returns. The requests to a target that does not answer thus pile up, one per
/// election round, as at a cut node, and all go out together once the target answers again.
///
/// The gate sends a request of a group to a target once the one before it has ended, and sends
/// only the newest of those that wait meanwhile: a newer request replaces a waiting one, which
/// fails without being sent. A candidate needs only the requests of its latest round, and openraft
/// ignores a response to an earlier one.
#[derive(Default)]
pub(crate) struct VoteGate {
    lanes: Lanes,
}

/// The turn of a request in flight. Dropping it hands the lane to the request that waits, if any,
/// or else frees the lane.
pub(crate) struct VotePermit {
    lanes: Lanes,
    key: (u64, u64),
}

impl VoteGate {
    /// Wait until a vote or pre-vote of `group_id` to `target` may go out.
    ///
    /// Returns `None` once a newer request of the group to the target has replaced this one.
    pub(crate) async fn enter(&self, group_id: u64, target: u64) -> Option<VotePermit> {
        let key = (group_id, target);
        let turn = {
            let mut lanes = self.lanes.lock().expect("no thread panics while it holds the lock");
            match lanes.entry(key) {
                Entry::Vacant(lane) => {
                    lane.insert(None);
                    return Some(VotePermit {
                        lanes: self.lanes.clone(),
                        key,
                    });
                }
                Entry::Occupied(mut lane) => {
                    let (next, turn) = oneshot::channel();
                    // Dropping the sender of the request that waited before fails it.
                    lane.insert(Some(next));
                    turn
                }
            }
        };
        turn.await.ok()
    }
}

impl Drop for VotePermit {
    fn drop(&mut self) {
        let next = {
            let mut lanes = self.lanes.lock().expect("no thread panics while it holds the lock");
            let next = lanes.get_mut(&self.key).and_then(Option::take);
            if next.is_none() {
                lanes.remove(&self.key);
            }
            next
        };

        if let Some(next) = next {
            let permit = VotePermit {
                lanes: self.lanes.clone(),
                key: self.key,
            };
            // A request that has gone meanwhile leaves the permit unclaimed. Dropping it, here or
            // with the channel, passes the lane on.
            drop(next.send(permit));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::VoteGate;

    /// Long enough for a request that could go out to have got its turn.
    const WAIT: Duration = Duration::from_millis(50);

    #[tokio::test]
    async fn test_a_request_waits_for_the_one_in_flight() {
        let gate = std::sync::Arc::new(VoteGate::default());
        let in_flight = gate.enter(1, 2).await.expect("an idle lane lets the request out");

        let waiting = tokio::spawn({
            let gate = gate.clone();
            async move { gate.enter(1, 2).await.is_some() }
        });
        tokio::time::sleep(WAIT).await;
        assert!(!waiting.is_finished(), "the request waits for the one in flight");

        drop(in_flight);
        let sent = tokio::time::timeout(Duration::from_secs(5), waiting).await.unwrap().unwrap();
        assert!(sent, "the end of the request in flight lets the waiting one out");
    }

    #[tokio::test]
    async fn test_a_newer_request_replaces_the_waiting_one() {
        let gate = std::sync::Arc::new(VoteGate::default());
        let in_flight = gate.enter(1, 2).await.expect("an idle lane lets the request out");

        let older = tokio::spawn({
            let gate = gate.clone();
            async move { gate.enter(1, 2).await.is_some() }
        });
        tokio::time::sleep(WAIT).await;
        let newer = tokio::spawn({
            let gate = gate.clone();
            async move { gate.enter(1, 2).await.is_some() }
        });

        let sent = tokio::time::timeout(Duration::from_secs(5), older).await.unwrap().unwrap();
        assert!(!sent, "the newer request replaces the older one, which fails unsent");

        drop(in_flight);
        let sent = tokio::time::timeout(Duration::from_secs(5), newer).await.unwrap().unwrap();
        assert!(sent, "the newest request goes out once the one in flight ends");
    }

    #[tokio::test]
    async fn test_each_group_and_target_has_its_own_lane() {
        let gate = VoteGate::default();
        let _in_flight = gate.enter(1, 2).await.expect("an idle lane lets the request out");

        for (group_id, target) in [(1, 3), (2, 2)] {
            let entered = tokio::time::timeout(WAIT, gate.enter(group_id, target)).await;
            assert!(
                matches!(entered, Ok(Some(_))),
                "group {group_id} to node {target} does not wait for group 1 to node 2"
            );
        }
    }

    #[tokio::test]
    async fn test_a_turn_that_nobody_takes_frees_the_lane() {
        let gate = std::sync::Arc::new(VoteGate::default());
        let in_flight = gate.enter(1, 2).await.expect("an idle lane lets the request out");

        let gone = tokio::spawn({
            let gate = gate.clone();
            async move { gate.enter(1, 2).await.is_some() }
        });
        tokio::time::sleep(WAIT).await;
        gone.abort();
        assert!(gone.await.unwrap_err().is_cancelled());

        drop(in_flight);
        let entered = tokio::time::timeout(WAIT, gate.enter(1, 2)).await;
        assert!(
            matches!(entered, Ok(Some(_))),
            "the lane is free once the waiting request is gone"
        );
    }
}
