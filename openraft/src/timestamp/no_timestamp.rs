use std::fmt;

use openraft_macros::since;

/// The default [`RaftTypeConfig::Timestamp`](crate::RaftTypeConfig::Timestamp): it holds no time
/// and takes no space.
///
/// The default [`EntryPayload`](crate::impls::EntryPayload) uses it: it stores no timestamp, and
/// its [`timestamp()`](crate::entry::RaftPayload::timestamp) returns `None`. It displays as `-`.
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

    /// A custom payload may store a `NoTimestamp`, so its encoding is a durable schema.
    #[cfg(feature = "serde")]
    #[test]
    fn test_no_timestamp_keeps_its_json_and_bincode_encoding() {
        assert_eq!("null", serde_json::to_string(&NoTimestamp).unwrap());
        assert_eq!(NoTimestamp, serde_json::from_str::<NoTimestamp>("null").unwrap());

        assert_eq!(Vec::<u8>::new(), bincode::serialize(&NoTimestamp).unwrap());
        assert_eq!(NoTimestamp, bincode::deserialize::<NoTimestamp>(&[]).unwrap());
    }
}
