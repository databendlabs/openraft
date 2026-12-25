//! Property tests of the serde encodings that OpenRaft writes by hand or checks when it decodes.
//!
//! For generated values, each type reads back from `serde_json` and `bincode`, and keeps the
//! openraft 0.9 layout that its docs promise. A membership decodes exactly when
//! [`Membership::new()`] accepts its fields. A truncated encoding fails to decode, and an encoding
//! with one byte changed decodes or fails without a panic.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt::Debug;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use proptest::arbitrary::any;
use proptest::collection::btree_map;
use proptest::collection::btree_set;
use proptest::collection::vec;
use proptest::option;
use proptest::prop_assert;
use proptest::prop_assert_eq;
use proptest::prop_oneof;
use proptest::proptest;
use proptest::sample::Index;
use proptest::strategy::Just;
use proptest::strategy::Strategy;
use proptest::test_runner::TestCaseError;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::BasicNode;
use crate::Config;
use crate::Membership;
use crate::StoredMembership;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::impls::NoTimestamp;
use crate::impls::leader_id_std;
use crate::metrics::SerdeInstant;
use crate::storage::AtLogPosition;
use crate::storage::SnapshotMeta;
use crate::storage::SnapshotSignature;
use crate::type_config::alias::CommittedLeaderIdOf;
use crate::type_config::alias::InstantOf;
use crate::type_config::alias::LogIdOf;

type Clid = CommittedLeaderIdOf<UTConfig>;
type Mem = Membership<u64, BasicNode>;
type Meta<T> = SnapshotMeta<Clid, Mem, T>;

/// The fields of an encoded `Membership`, whether or not `Membership::new()` accepts them.
#[derive(Serialize)]
#[serde(rename = "Membership")]
struct MembershipFields<'a> {
    configs: &'a [BTreeSet<u64>],
    nodes: &'a BTreeMap<u64, BasicNode>,
}

/// A std `LeaderId` as openraft 0.9 encoded it, with an optional `voted_for`.
#[derive(Serialize)]
#[serde(rename = "LeaderId")]
struct LeaderIdV09 {
    term: u64,
    voted_for: Option<u64>,
}

/// A `SnapshotMeta` as openraft 0.9 encoded it, with a `snapshot_id`.
#[derive(Serialize)]
#[serde(rename = "SnapshotMeta")]
struct SnapshotMetaV09<'a> {
    last_log_id: &'a Option<LogIdOf<UTConfig>>,
    last_membership: &'a StoredMembership<Clid, Mem>,
    snapshot_id: &'a str,
}

/// A `SnapshotSignature` as openraft 0.9 encoded it, with a `snapshot_id`.
#[derive(Serialize)]
#[serde(rename = "SnapshotSignature")]
struct SnapshotSignatureV09<'a> {
    last_log_id: &'a Option<LogIdOf<UTConfig>>,
    last_membership_log_id: &'a Option<Box<LogIdOf<UTConfig>>>,
    snapshot_id: &'a str,
}

/// The JSON and the bincode encoding of `value`.
fn encodings<T: Serialize>(value: &T) -> (Vec<u8>, Vec<u8>) {
    let json = serde_json::to_vec(value).expect("JSON encodes every generated value");
    let binary = bincode::serialize(value).expect("bincode encodes every generated value");
    (json, binary)
}

/// Decodes a `T` from the JSON and from the bincode encoding of `value`, `None` where it fails.
fn decode<S: Serialize, T: DeserializeOwned>(value: &S) -> [Option<T>; 2] {
    let (json, binary) = encodings(value);
    [serde_json::from_slice(&json).ok(), bincode::deserialize(&binary).ok()]
}

/// Checks that `value` reads back from its JSON and its bincode encoding, and that each strict
/// prefix of the bincode encoding fails to decode, as does the prefix of the JSON before `at`.
/// Either encoding with the byte at `at` replaced by `byte` decodes or fails without a panic.
///
/// A positional format such as bincode is where a truncated record could decode silently, so each
/// of its prefixes is checked. A JSON prefix costs as much to decode as its length, so one is
/// checked per call.
fn check_encodings<T>(value: &T, at: Index, byte: u8) -> Result<(), TestCaseError>
where T: Serialize + DeserializeOwned + PartialEq + Debug {
    let (json, binary) = encodings(value);
    let from_json = serde_json::from_slice::<T>(&json).ok();
    prop_assert_eq!(from_json.as_ref(), Some(value));
    let from_binary = bincode::deserialize::<T>(&binary).ok();
    prop_assert_eq!(from_binary.as_ref(), Some(value));

    let prefix = &json[..at.index(json.len())];
    prop_assert!(
        serde_json::from_slice::<T>(prefix).is_err(),
        "JSON prefix {:?} decodes",
        prefix
    );
    for len in 0..binary.len() {
        let prefix = &binary[..len];
        prop_assert!(
            bincode::deserialize::<T>(prefix).is_err(),
            "bincode prefix {:?} decodes",
            prefix
        );
    }

    for mut encoding in [json.clone(), binary.clone()] {
        let i = at.index(encoding.len());
        encoding[i] = byte;
        let _ = serde_json::from_slice::<T>(&encoding);
        let _ = bincode::deserialize::<T>(&encoding);
    }
    Ok(())
}

fn log_ids() -> impl Strategy<Value = LogIdOf<UTConfig>> {
    (any::<u64>(), any::<u64>(), any::<u64>()).prop_map(|(term, node_id, index)| log_id(term, node_id, index))
}

/// A node whose address is empty, a host and port, or a few of any characters.
fn node() -> impl Strategy<Value = BasicNode> {
    prop_oneof![Just(String::new()), "[a-z0-9.]{1,12}:[0-9]{1,5}", ".{1,4}"].prop_map(|addr| BasicNode { addr })
}

/// The fields of a membership over the IDs 0 to 5: up to three voter configs, empty ones included,
/// and nodes for some of the IDs, so that some voters have none.
fn membership_fields() -> impl Strategy<Value = (Vec<BTreeSet<u64>>, BTreeMap<u64, BasicNode>)> {
    (vec(btree_set(0u64..6, 0..=3), 0..=3), btree_map(0u64..6, node(), 0..=6))
}

/// A membership that `Membership::new()` accepts: up to three voter configs over the IDs 0 to 5,
/// and a node for each voter and for some learners.
fn membership() -> impl Strategy<Value = Mem> {
    let configs = vec(btree_set(0u64..6, 0..=3), 0..=3);
    (configs, btree_map(0u64..8, node(), 0..=4)).prop_map(|(configs, mut nodes)| {
        for id in configs.iter().flatten() {
            nodes.entry(*id).or_insert_with(|| BasicNode { addr: id.to_string() });
        }
        Membership::new(configs, nodes).expect("every voter has a node")
    })
}

fn snapshot_meta() -> impl Strategy<Value = Meta<NoTimestamp>> {
    (option::of(log_ids()), option::of((log_ids(), membership()))).prop_map(|(last_log_id, last_membership)| {
        let last_log = last_log_id.map(|log_id| AtLogPosition::new(log_id, ()));
        let last_membership = last_membership.map(|(log_id, membership)| AtLogPosition::new(log_id, membership));
        SnapshotMeta::new(last_log, last_membership)
    })
}

fn snapshot_signature() -> impl Strategy<Value = SnapshotSignature<Clid>> {
    (option::of(log_ids()), option::of(log_ids())).prop_map(|(last_log_id, membership_log_id)| SnapshotSignature {
        last_log_id,
        last_membership_log_id: membership_log_id.map(Box::new),
    })
}

/// `meta` with the timestamp type `u64` and the timestamp `timestamp`.
fn with_timestamp(meta: &Meta<NoTimestamp>, timestamp: u64) -> Meta<u64> {
    let last_log = meta.last_log().map(|position| AtLogPosition {
        log_id: position.log_id,
        payload: (),
        timestamp,
    });
    let last_membership =
        meta.last_membership().map(|position| AtLogPosition::new(position.log_id, position.payload.clone()));
    SnapshotMeta::new(last_log, last_membership)
}

/// A duration: zero, any, a whole number of milliseconds, or `Duration::MAX`.
fn duration() -> impl Strategy<Value = Duration> {
    prop_oneof![
        Just(Duration::ZERO),
        (any::<u64>(), 0u32..1_000_000_000).prop_map(|(secs, nanos)| Duration::new(secs, nanos)),
        (0u64..100_000).prop_map(Duration::from_millis),
        Just(Duration::MAX),
    ]
}

/// A count of nanoseconds since the Unix epoch: any, within a century of now, or next to the
/// epoch or to `i64::MAX`.
fn epoch_nanos() -> impl Strategy<Value = u64> {
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).expect("the clock is past the epoch");
    let now = u64::try_from(since_epoch.as_nanos()).expect("the clock is before 2554");
    let century = 100 * 365 * 24 * 3600 * 1_000_000_000_i64;
    let max = i64::MAX.unsigned_abs();
    prop_oneof![
        any::<u64>(),
        (-century..=century).prop_map(move |offset| now.saturating_add_signed(offset)),
        0u64..=3,
        (max - 2)..=(max + 2),
    ]
}

proptest! {
    /// A membership decodes from its fields, in JSON and in bincode, exactly when
    /// `Membership::new()` accepts them, to the membership that it builds.
    #[test]
    fn prop_membership_decodes_what_new_accepts((configs, nodes) in membership_fields()) {
        let want = Membership::new(configs.clone(), nodes.clone()).ok();
        let fields = MembershipFields { configs: &configs, nodes: &nodes };
        prop_assert_eq!(decode::<_, Mem>(&fields), [want.clone(), want]);
    }

    /// A membership, a stored membership, a snapshot's metadata, with and without timestamps, and
    /// a snapshot signature read back from JSON and bincode. A truncated encoding fails to decode,
    /// and no changed byte makes decoding panic.
    #[test]
    fn prop_encodings_read_back(
        meta in snapshot_meta(),
        timestamp in any::<u64>(),
        signature in snapshot_signature(),
        at in any::<Index>(),
        byte in any::<u8>(),
    ) {
        check_encodings(meta.stored_membership().membership(), at, byte)?;
        check_encodings(&meta.stored_membership(), at, byte)?;
        check_encodings(&meta, at, byte)?;
        check_encodings(&with_timestamp(&meta, timestamp), at, byte)?;
        check_encodings(&signature, at, byte)?;
    }

    /// A std `LeaderId` writes the openraft 0.9 encoding, in which `voted_for` is an `Option`, and
    /// reads it back. A 0.9 `LeaderId` that votes for no one fails to decode.
    #[test]
    fn prop_std_leader_id_keeps_the_0_9_encoding(
        term in any::<u64>(),
        voted_for in any::<u64>(),
        at in any::<Index>(),
        byte in any::<u8>(),
    ) {
        let leader_id = leader_id_std::LeaderId { term, voted_for };
        prop_assert_eq!(encodings(&leader_id), encodings(&LeaderIdV09 { term, voted_for: Some(voted_for) }));
        check_encodings(&leader_id, at, byte)?;

        let none = LeaderIdV09 { term, voted_for: None };
        prop_assert_eq!(decode::<_, leader_id_std::LeaderId<u64, u64>>(&none), [None, None]);
    }

    /// A 0.9 snapshot record without a membership log ID reads only if its membership is default.
    #[test]
    fn prop_snapshot_meta_validates_legacy_membership(
        last_log_id in option::of(log_ids()),
        membership in membership(),
    ) {
        let accepts = membership == Mem::default();
        let stored = StoredMembership::new(None, membership);
        let old = SnapshotMetaV09 {
            last_log_id: &last_log_id,
            last_membership: &stored,
            snapshot_id: "old-snapshot",
        };

        let expected = accepts.then(|| SnapshotMeta::new(last_log_id.map(|id| AtLogPosition::new(id, ())), None));
        prop_assert_eq!(decode::<_, Meta<NoTimestamp>>(&old), [expected.clone(), expected]);
    }

    /// The metadata of a snapshot without timestamps, and a snapshot signature, write the openraft
    /// 0.9 layout with an empty `snapshot_id`, and read a 0.9 record with any `snapshot_id` as the
    /// same value.
    #[test]
    fn prop_snapshot_meta_and_signature_keep_the_0_9_layout(
        meta in snapshot_meta(),
        signature in snapshot_signature(),
        snapshot_id in any::<String>(),
    ) {
        let last_log_id = meta.last_log_id().cloned();
        let last_membership = meta.stored_membership();
        let meta_v09 = |snapshot_id| SnapshotMetaV09 {
            last_log_id: &last_log_id,
            last_membership: &last_membership,
            snapshot_id,
        };
        prop_assert_eq!(encodings(&meta), encodings(&meta_v09("")));
        let decoded = decode::<_, Meta<NoTimestamp>>(&meta_v09(&snapshot_id));
        prop_assert_eq!(decoded, [Some(meta.clone()), Some(meta.clone())]);

        let signature_v09 = |snapshot_id| SnapshotSignatureV09 {
            last_log_id: &signature.last_log_id,
            last_membership_log_id: &signature.last_membership_log_id,
            snapshot_id,
        };
        prop_assert_eq!(encodings(&signature), encodings(&signature_v09("")));
        let decoded = decode::<_, SnapshotSignature<Clid>>(&signature_v09(&snapshot_id));
        prop_assert_eq!(decoded, [Some(signature.clone()), Some(signature.clone())]);
    }

    /// With timestamps enabled, an empty snapshot writes the default log time. JSON reads older
    /// records without timestamp fields as defaults.
    #[test]
    fn prop_snapshot_meta_writes_its_timestamp_last(meta in snapshot_meta(), timestamp in any::<u64>()) {
        let with = with_timestamp(&meta, timestamp);
        let log_time = meta.last_log_id().map_or(0, |_| timestamp);
        let fields = (with.last_log_id(), with.stored_membership(), "", log_time, 0u64);
        prop_assert_eq!(bincode::serialize(&with).ok(), bincode::serialize(&fields).ok());

        let json = serde_json::to_vec(&meta).expect("JSON encodes every generated value");
        let decoded = serde_json::from_slice::<Meta<u64>>(&json).ok();
        prop_assert_eq!(decoded, Some(with_timestamp(&meta, 0)));
    }

    /// `Config::append_entries_timeout` reads back from JSON, which writes it as a duration
    /// string, and from bincode. JSON also reads the same duration from a `{secs, nanos}` object
    /// and from a `[secs, nanos]` array.
    #[test]
    fn prop_append_entries_timeout_reads_back(timeout in option::of(duration())) {
        let config = Config {
            append_entries_timeout: timeout,
            ..Config::default()
        };
        let read = |json: &serde_json::Value| {
            serde_json::from_value::<Config>(json.clone()).ok().map(|config| config.append_entries_timeout)
        };

        let binary = bincode::serialize(&config).expect("bincode encodes every config");
        let decoded = bincode::deserialize::<Config>(&binary).ok().map(|config| config.append_entries_timeout);
        prop_assert_eq!(decoded, Some(timeout));

        let mut json = serde_json::to_value(&config).expect("JSON encodes every config");
        prop_assert_eq!(read(&json), Some(timeout));

        if let Some(d) = timeout {
            prop_assert!(json["append_entries_timeout"].is_string(), "written as {}", json["append_entries_timeout"]);

            json["append_entries_timeout"] = serde_json::json!({"secs": d.as_secs(), "nanos": d.subsec_nanos()});
            prop_assert_eq!(read(&json), Some(timeout));

            json["append_entries_timeout"] = serde_json::json!([d.as_secs(), d.subsec_nanos()]);
            prop_assert_eq!(read(&json), Some(timeout));
        }
    }

    /// Decoding any count of nanoseconds since the Unix epoch as a `SerdeInstant` returns an
    /// instant or an error, without a panic. A count past `i64::MAX` fails. An instant that
    /// decodes writes back a count within a second of the one it was read from, the room that the
    /// clock reads between the two conversions leave, or fails within a second of either end of the
    /// range.
    #[test]
    fn prop_serde_instant_decodes_any_count(nanos in epoch_nanos()) {
        let json = serde_json::to_vec(&nanos).expect("JSON encodes a u64");
        let decoded = serde_json::from_slice::<SerdeInstant<InstantOf<UTConfig>>>(&json);
        let max = i64::MAX.unsigned_abs();
        if nanos > max {
            prop_assert!(decoded.is_err(), "{} decodes", nanos);
        }

        let Ok(instant) = decoded else {
            return Ok(());
        };
        let second = 1_000_000_000;
        match serde_json::to_vec(&instant) {
            Ok(written) => {
                let written = serde_json::from_slice::<u64>(&written).expect("an instant writes a u64");
                prop_assert!(written.abs_diff(nanos) < second, "{} written back as {}", nanos, written);
            }
            Err(e) => prop_assert!(nanos < second || nanos > max - second, "{} fails to encode: {}", nanos, e),
        }
    }
}
