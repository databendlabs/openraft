use maplit::btreeset;

use crate::Membership;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::impls::Entry;
use crate::type_config::alias::CommittedLeaderIdOf;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::PayloadOf;

/// The entry of `UTConfig` with a `u64` timestamp.
type StampedEntry = Entry<CommittedLeaderIdOf<UTConfig>, PayloadOf<UTConfig>, u64>;

/// A `u64` timestamp is written after the payload, in JSON and in bincode, and reads back.
#[cfg(feature = "serde")]
#[test]
fn test_entry_serializes_its_timestamp_last() {
    let mut entry = StampedEntry::new_normal(log_id(1, 2, 3), 7);
    entry.timestamp = 1_000;

    let want = r#"{"log_id":{"leader_id":{"term":1,"node_id":2},"index":3},"payload":{"Normal":7},"timestamp":1000}"#;
    assert_eq!(want, serde_json::to_string(&entry).unwrap());
    assert_eq!(entry, serde_json::from_str::<StampedEntry>(want).unwrap());

    let without = bincode::serialize(&(&entry.log_id, &entry.payload)).unwrap();
    let bytes = bincode::serialize(&entry).unwrap();
    assert_eq!([without, bincode::serialize(&1_000_u64).unwrap()].concat(), bytes);
    assert_eq!(entry, bincode::deserialize::<StampedEntry>(&bytes).unwrap());
}

/// A named format reads an entry written without a timestamp, such as by 0.10.2, with the
/// default timestamp.
#[cfg(feature = "serde")]
#[test]
fn test_entry_reads_a_record_without_a_timestamp_as_the_default() {
    let old = r#"{"log_id":{"leader_id":{"term":1,"node_id":2},"index":3},"payload":{"Normal":7}}"#;

    let entry = serde_json::from_str::<StampedEntry>(old).unwrap();
    assert_eq!(StampedEntry::new_normal(log_id(1, 2, 3), 7), entry);
    assert_eq!(0, entry.timestamp);
}

/// The timestamp shows only when it is not the default, so an entry without one displays as
/// before.
#[test]
fn test_entry_displays_its_timestamp_when_it_has_one() {
    let entry = EntryOf::<UTConfig>::new_blank(log_id(1, 2, 3));
    assert_eq!(format!("{}:blank", entry.log_id), entry.to_string());

    let mut stamped = StampedEntry::new_blank(log_id(1, 2, 3));
    assert_eq!(format!("{}:blank", stamped.log_id), stamped.to_string());

    stamped.timestamp = 1_000;
    assert_eq!(format!("{}@1000:blank", stamped.log_id), stamped.to_string());
}

/// An entry can hold a value that is no payload, such as a membership, with the log ID and
/// timestamp of the entry that holds it.
#[test]
fn test_entry_holds_a_value_that_is_no_payload() {
    let membership = Membership::<u64, ()>::new_with_defaults(vec![btreeset! {1, 2}], []);
    let mut entry = Entry::<CommittedLeaderIdOf<UTConfig>, _, u64>::new(log_id(1, 2, 3), membership.clone());
    entry.timestamp = 1_000;

    assert_eq!(3, entry.index());
    assert_eq!(membership, entry.payload);
    assert_eq!(entry, entry.clone());

    #[cfg(feature = "serde")]
    {
        let json = serde_json::to_string(&entry).unwrap();
        assert_eq!(entry, serde_json::from_str(&json).unwrap());
    }
}
