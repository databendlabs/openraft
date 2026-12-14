use std::fmt;

use openraft_macros::since;

/// The default [`RaftTypeConfig::Timestamp`], for a config whose entries carry no timestamp.
///
/// It holds no time, takes no space, and displays as `-`. The [`SnapshotMeta`] of such a config
/// writes no `last_timestamp`, so its serialized form stays as it was before 0.10.3.
///
/// [`RaftTypeConfig::Timestamp`]: crate::RaftTypeConfig::Timestamp
/// [`SnapshotMeta`]: crate::storage::SnapshotMeta
#[since(version = "0.10.3")]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
pub struct NoTimestamp;

impl fmt::Display for NoTimestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "-")
    }
}

#[cfg(test)]
mod tests {
    use super::NoTimestamp;

    #[test]
    fn test_no_timestamp_takes_no_space_and_displays_a_dash() {
        assert_eq!(0, size_of::<NoTimestamp>());
        assert_eq!("-", NoTimestamp.to_string());
    }

    /// An application type may store a `NoTimestamp`, so its serialized form must not change.
    #[cfg(feature = "serde")]
    #[test]
    fn test_no_timestamp_keeps_its_json_and_bincode_encoding() {
        assert_eq!("null", serde_json::to_string(&NoTimestamp).unwrap());
        assert_eq!(NoTimestamp, serde_json::from_str::<NoTimestamp>("null").unwrap());

        assert_eq!(Vec::<u8>::new(), bincode::serialize(&NoTimestamp).unwrap());
        assert_eq!(NoTimestamp, bincode::deserialize::<NoTimestamp>(&[]).unwrap());
    }
}
