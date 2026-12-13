//! The newest acknowledged write of each key, which every worker shares while the run goes on, as
//! `process_profile.py`'s `Recorder.acknowledged`.

use std::sync::Mutex;
use std::sync::PoisonError;

/// A write that a response acknowledged: the version it gave its key, and its operation, from
/// which `Plan::value()` gives the value it set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Acknowledgement {
    pub(crate) version: u64,
    pub(crate) operation: u64,
}

/// The newest [`Acknowledgement`] of each key, by key index. A read takes its key's entry when it
/// is first sent, and must not return an older version.
pub(crate) struct Acknowledged {
    keys: Vec<Mutex<Option<Acknowledgement>>>,
}

impl Acknowledged {
    pub(crate) fn new(keys: u64) -> Self {
        Self {
            keys: (0..keys).map(|_| Mutex::new(None)).collect(),
        }
    }

    /// Keep `acknowledgement` for key `index` if it is newer than the one kept.
    pub(crate) fn acknowledge(&self, index: u64, acknowledgement: Acknowledgement) {
        let mut kept = self.keys[index as usize].lock().unwrap_or_else(PoisonError::into_inner);
        if kept.is_none_or(|known| acknowledgement.version > known.version) {
            *kept = Some(acknowledgement);
        }
    }

    pub(crate) fn get(&self, index: u64) -> Option<Acknowledgement> {
        *self.keys[index as usize].lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Each acknowledged key's index and newest acknowledgement.
    pub(crate) fn entries(&self) -> impl Iterator<Item = (u64, Acknowledgement)> + '_ {
        (0..self.keys.len() as u64).filter_map(|index| Some((index, self.get(index)?)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_newer_version_replaces_a_key_s_acknowledgement() {
        let acknowledged = Acknowledged::new(4);
        let older = Acknowledgement {
            version: 3,
            operation: 9,
        };
        let newer = Acknowledgement {
            version: 5,
            operation: 2,
        };
        acknowledged.acknowledge(1, newer);
        acknowledged.acknowledge(1, older);
        acknowledged.acknowledge(3, older);

        assert_eq!(Some(newer), acknowledged.get(1));
        assert_eq!(None, acknowledged.get(0));
        assert_eq!(vec![(1, newer), (3, older)], acknowledged.entries().collect::<Vec<_>>());
    }
}
