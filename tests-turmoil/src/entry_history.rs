//! Entry identities observed at append time, including entries later lost or purged.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use crate::typ::Entry;
use crate::typ::LogId;
use crate::typ::NodeId;

#[derive(Default)]
pub(crate) struct EntryHistory {
    /// The entry, all nodes that appended it, and whether its sole holder lost it.
    entries: BTreeMap<LogId, (Entry, BTreeSet<NodeId>, bool)>,
    violations: Vec<String>,
}

impl EntryHistory {
    pub(crate) fn record(&mut self, node: NodeId, entry: &Entry) {
        let Some((recorded, holders, locally_lost)) = self.entries.get_mut(&entry.log_id) else {
            let holders = BTreeSet::from([node]);
            self.entries.insert(entry.log_id, (entry.clone(), holders, false));
            return;
        };
        if recorded == entry {
            holders.insert(node);
            *locally_lost = false;
            return;
        }
        // Only the node that lost its sole copy may issue a replacement.
        if *locally_lost && holders.contains(&node) {
            *recorded = entry.clone();
            *locally_lost = false;
            return;
        }
        self.violations.push(format!(
            "LogIdReused: {} held by nodes {holders:?}: {:?}; now on n{node}: {:?}",
            entry.log_id, recorded.payload, entry.payload
        ));
    }

    /// Note an entry that was visible before power loss but did not survive it.
    /// Keep every historical sighting, even if the entry is no longer on disk.
    pub(crate) fn record_loss(&mut self, node: NodeId, entry: &Entry) {
        let Some((recorded, holders, locally_lost)) = self.entries.get_mut(&entry.log_id) else {
            return;
        };
        if recorded == entry && holders.len() == 1 && holders.contains(&node) {
            *locally_lost = true;
        }
    }

    pub(crate) fn drain_violations(&mut self) -> Vec<String> {
        std::mem::take(&mut self.violations)
    }
}

#[cfg(test)]
mod entry_history_test;
