use std::fmt;

use openraft_macros::since;

/// The default [`RaftTypeConfig::Timestamp`], for a config whose entries carry no timestamp.
///
/// It holds no time, takes no space, and displays as `-`. An [`Entry`] and the [`SnapshotMeta`] of
/// such a config write no timestamp, so their serialized forms stay as they were before 0.10.3.
///
/// With the `serde` feature, it is written as a unit. A human-readable format, such as JSON or
/// RON, reads any value as `NoTimestamp`, so a node without timestamps reads the entries and the
/// `SnapshotMeta` of a node with them, as 0.10.2 did by ignoring the timestamp fields. A binary
/// format reads a unit.
///
/// [`RaftTypeConfig::Timestamp`]: crate::RaftTypeConfig::Timestamp
/// [`Entry`]: crate::impls::Entry
/// [`SnapshotMeta`]: crate::storage::SnapshotMeta
#[since(version = "0.10.3")]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct NoTimestamp;

/// Skips the value in a human-readable format, which names each field and can skip the timestamp
/// of a node with a timestamp type. A binary format has no value to skip, so it reads a unit, as a
/// derived impl does.
#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for NoTimestamp {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: serde::Deserializer<'de> {
        if deserializer.is_human_readable() {
            <serde::de::IgnoredAny as serde::Deserialize>::deserialize(deserializer)?;
        } else {
            deserializer.deserialize_unit_struct("NoTimestamp", UnitVisitor)?;
        }
        Ok(NoTimestamp)
    }
}

/// Accepts only a unit, as the visitor of a derived unit struct does.
#[cfg(feature = "serde")]
struct UnitVisitor;

#[cfg(feature = "serde")]
impl<'de> serde::de::Visitor<'de> for UnitVisitor {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unit struct NoTimestamp")
    }

    fn visit_unit<E>(self) -> Result<(), E>
    where E: serde::de::Error {
        Ok(())
    }
}

impl fmt::Display for NoTimestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "-")
    }
}

/// Returns whether `T` is [`NoTimestamp`], whose value a serializer leaves out.
///
/// It checks the type, not the value: a record of a config with timestamps holds the timestamp
/// field even when it is the default, as a positional format without field counts, such as
/// bincode, requires.
#[cfg(feature = "serde")]
pub(crate) fn is_no_timestamp<T>(_: &T) -> bool
where T: 'static {
    std::any::TypeId::of::<T>() == std::any::TypeId::of::<NoTimestamp>()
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

    /// A human-readable format reads any value as `NoTimestamp`, such as the timestamp that a node
    /// with a timestamp type writes, and still reads what `NoTimestamp` writes.
    #[cfg(feature = "serde")]
    #[test]
    fn test_no_timestamp_skips_any_value_in_human_readable_formats() {
        use ron::ser::PrettyConfig;

        for json in ["null", "1000", r#""x""#, r#"{"a":[1,2]}"#] {
            assert_eq!(
                NoTimestamp,
                serde_json::from_str::<NoTimestamp>(json).unwrap(),
                "{json}"
            );
        }

        let plain = ron::to_string(&NoTimestamp).unwrap();
        let named = ron::ser::to_string_pretty(&NoTimestamp, PrettyConfig::new().struct_names(true)).unwrap();
        for ron in [plain.as_str(), named.as_str(), "1000"] {
            assert_eq!(NoTimestamp, ron::from_str::<NoTimestamp>(ron).unwrap(), "{ron}");
        }
    }
}
