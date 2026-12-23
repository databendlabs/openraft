use super::LeaderId;
use crate::vote::RaftLeaderId;

#[test]
fn test_display() {
    assert_eq!("T1-N2", LeaderId::<u64, u64>::new(1, 2).to_string());
}

#[cfg(feature = "serde")]
#[test]
fn test_committed_leader_id_serde() -> anyhow::Result<()> {
    use super::CommittedLeaderId;

    let c = CommittedLeaderId::<u64>::new(5);
    let s = serde_json::to_string(&c)?;
    assert_eq!(r#"5"#, s);

    let c2: CommittedLeaderId<u64> = serde_json::from_str(&s)?;
    assert_eq!(CommittedLeaderId::new(5), c2);

    Ok(())
}

/// `voted_for` must be encoded as `Option<NID>`, the shape used by openraft-0.9 and earlier.
///
/// A self-describing format such as JSON encodes `Some(x)` the same as `x`, but a tagged
/// format such as bincode prefixes an `Option` with a discriminant byte.
#[cfg(feature = "serde")]
#[test]
fn test_leader_id_serde_compat_with_option() -> anyhow::Result<()> {
    /// `LeaderId` as defined by openraft-0.9 and earlier.
    #[derive(serde::Deserialize, serde::Serialize)]
    struct LegacyLeaderId {
        term: u64,
        voted_for: Option<u64>,
    }

    let legacy = LegacyLeaderId {
        term: 5,
        voted_for: Some(3),
    };
    let lid = LeaderId::<u64, u64>::new(5, 3);

    let legacy_json = serde_json::to_string(&legacy)?;
    assert_eq!(legacy_json, serde_json::to_string(&lid)?);
    let decoded: LeaderId<u64, u64> = serde_json::from_str(&legacy_json)?;
    assert_eq!(lid, decoded);

    let legacy_bin = bincode::serialize(&legacy)?;
    assert_eq!(legacy_bin, bincode::serialize(&lid)?);
    let decoded: LeaderId<u64, u64> = bincode::deserialize(&legacy_bin)?;
    assert_eq!(lid, decoded);

    Ok(())
}

/// A `None` written by openraft-0.9 or earlier is rejected when decoding, instead of building a
/// `LeaderId` without a node id.
#[cfg(feature = "serde")]
#[test]
fn test_leader_id_serde_reject_none() -> anyhow::Result<()> {
    let res = serde_json::from_str::<LeaderId<u64, u64>>(r#"{"term":5,"voted_for":null}"#);
    assert_eq!(
        "LeaderId.voted_for must not be null at line 1 column 27",
        res.unwrap_err().to_string()
    );

    let legacy_none = bincode::serialize(&(5u64, None::<u64>))?;
    let res = bincode::deserialize::<LeaderId<u64, u64>>(&legacy_none);
    assert_eq!("LeaderId.voted_for must not be null", res.unwrap_err().to_string());

    Ok(())
}

#[test]
#[allow(clippy::neg_cmp_op_on_partial_ord)]
fn test_std_leader_id_partial_order() -> anyhow::Result<()> {
    #[allow(clippy::redundant_closure)]
    let lid = |term, node_id| LeaderId::<u64, u64>::new(term, node_id);

    // Compare term first
    assert!(lid(2, 2) > lid(1, 2));
    assert!(lid(1, 2) < lid(2, 2));

    // Equal
    assert!(lid(2, 2) == lid(2, 2));
    assert!(lid(2, 2) >= lid(2, 2));
    assert!(lid(2, 2) <= lid(2, 2));

    // Incomparable
    assert!(!(lid(2, 2) > lid(2, 3)));
    assert!(!(lid(2, 2) < lid(2, 3)));
    assert!(!(lid(2, 2) == lid(2, 3)));

    Ok(())
}

#[test]
#[allow(clippy::neg_cmp_op_on_partial_ord)]
fn test_leader_id_vs_committed_partial_order() -> anyhow::Result<()> {
    use super::CommittedLeaderId;

    let lid = |term, node_id| LeaderId::<u64, u64>::new(term, node_id);
    let clid = |term| CommittedLeaderId::<u64>::new(term);

    // PartialEq: LeaderId and CommittedLeaderId are never equal
    assert!(lid(2, 2) != clid(2));

    // Same term: CommittedLeaderId > LeaderId
    assert!(lid(2, 2) < clid(2));
    assert!(!(lid(2, 2) > clid(2)));

    // Different terms: compare by term
    assert!(lid(1, 2) < clid(2));
    assert!(lid(3, 2) > clid(2));

    Ok(())
}

#[test]
#[allow(clippy::neg_cmp_op_on_partial_ord)]
fn test_committed_vs_leader_id_partial_order() -> anyhow::Result<()> {
    use super::CommittedLeaderId;

    let lid = |term, node_id| LeaderId::<u64, u64>::new(term, node_id);
    let clid = |term| CommittedLeaderId::<u64>::new(term);

    // PartialEq: CommittedLeaderId and LeaderId are never equal (symmetric)
    assert!(clid(2) != lid(2, 2));
    assert!(clid(2) != lid(2, 5));

    // Same term: CommittedLeaderId > LeaderId (symmetric)
    assert!(clid(2) > lid(2, 2));
    assert!(!(clid(2) < lid(2, 2)));
    assert!(!(clid(2) == lid(2, 2)));

    // Different terms: compare by term (symmetric)
    assert!(clid(2) > lid(1, 2));
    assert!(clid(2) < lid(3, 2));
    assert!(!(clid(2) > lid(3, 2)));
    assert!(!(clid(2) == lid(1, 2)));

    Ok(())
}

/// A leader ID and a committed leader ID compare as the uncommitted vote of the leader ID and
/// the committed vote of any node in the committed term, in both directions, and are never
/// equal. Terms and node IDs range over 0 to 2, which reaches every branch.
#[test]
fn test_leader_id_vs_committed_follows_the_vote_order() {
    use std::cmp::Ordering;

    use super::CommittedLeaderId;
    use crate::Vote;

    for term in 0..3 {
        for node_id in 0..3 {
            let lid = LeaderId::<u64, u64>::new(term, node_id);

            for committed_term in 0..3 {
                let clid = CommittedLeaderId::<u64>::new(committed_term);
                let got = lid.partial_cmp(&clid);

                assert_ne!(lid, clid);
                assert_ne!(clid, lid);
                assert_eq!(clid.partial_cmp(&lid), got.map(Ordering::reverse), "{lid} vs {clid}");

                for committed_node_id in 0..3 {
                    let vote = Vote::<LeaderId<u64, u64>>::new(term, node_id);
                    let committed = Vote::new_committed(committed_term, committed_node_id);
                    assert_eq!(vote.partial_cmp(&committed), got, "{vote} vs {committed}");
                }
            }
        }
    }
}

#[test]
fn test_committed_leader_id_deref() -> anyhow::Result<()> {
    use super::CommittedLeaderId;

    let clid = CommittedLeaderId::<u64>::new(5);
    assert_eq!(5, *clid);

    let term_ref: &u64 = &clid;
    assert_eq!(&5, term_ref);

    Ok(())
}

#[test]
fn test_committed_leader_id_deref_mut() -> anyhow::Result<()> {
    use super::CommittedLeaderId;

    let mut clid = CommittedLeaderId::<u64>::new(5);
    *clid = 10;
    assert_eq!(10, *clid);
    assert_eq!(CommittedLeaderId::new(10), clid);

    Ok(())
}

#[test]
fn test_committed_leader_id_from_int() -> anyhow::Result<()> {
    use super::CommittedLeaderId;

    macro_rules! test_from {
        ($term_type:ty, $value:expr) => {{
            let clid: CommittedLeaderId<$term_type> = $value.into();
            assert_eq!(CommittedLeaderId::new($value), clid);

            let clid = CommittedLeaderId::<$term_type>::from($value);
            assert_eq!(CommittedLeaderId::new($value), clid);
        }};
    }

    test_from!(u64, 5u64);
    test_from!(u32, 5u32);
    test_from!(u16, 5u16);
    test_from!(u8, 5u8);
    test_from!(i64, 5i64);
    test_from!(i32, 5i32);
    test_from!(i16, 5i16);
    test_from!(i8, 5i8);

    Ok(())
}
