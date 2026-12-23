use super::CommittedVote;
use crate::Vote;
use crate::vote::RaftLeaderId;
use crate::vote::leader_id_adv;
use crate::vote::leader_id_std;

#[test]
fn test_display() {
    let vote = CommittedVote::new(leader_id_adv::LeaderId::<u64, u64>::new(1, 2));
    assert_eq!("<T1-N2:Q>", vote.to_string());
}

/// `cmp()` and the derived `partial_cmp()` order committed votes as `Vote` orders the same
/// votes, over terms and node IDs 0 to 2. `LogIOId` derives both of its comparisons from them.
fn assert_order_follows_the_vote_order<LID>()
where LID: RaftLeaderId<Term = u64, NodeId = u64> {
    let mut votes = Vec::new();
    for term in 0..3 {
        for node_id in 0..3 {
            let leader_id = LID::new(term, node_id);
            let vote = Vote {
                leader_id: leader_id.clone(),
                committed: true,
            };
            votes.push((CommittedVote::new(leader_id), vote));
        }
    }

    for (a, vote_a) in &votes {
        for (b, vote_b) in &votes {
            let want = vote_a.partial_cmp(vote_b);
            assert_eq!(a.partial_cmp(b), want, "{a} vs {b}");
            if let Some(want) = want {
                assert_eq!(a.cmp(b), want, "{a} vs {b}");
            }
        }
    }
}

#[test]
fn test_std_order_follows_the_vote_order() {
    assert_order_follows_the_vote_order::<leader_id_std::LeaderId<u64, u64>>();
}

#[test]
fn test_adv_order_follows_the_vote_order() {
    assert_order_follows_the_vote_order::<leader_id_adv::LeaderId<u64, u64>>();
}

/// Standard leader IDs of one term and different nodes are incomparable, so `cmp()` of their
/// committed votes panics rather than ordering them.
#[test]
#[should_panic]
fn test_cmp_panics_on_incomparable_leader_ids() {
    let a = CommittedVote::new(leader_id_std::LeaderId::<u64, u64>::new(1, 1));
    let b = CommittedVote::new(leader_id_std::LeaderId::<u64, u64>::new(1, 2));
    let _ = a.cmp(&b);
}
