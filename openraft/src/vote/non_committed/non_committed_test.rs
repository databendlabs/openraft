use super::UncommittedVote;
use crate::vote::RaftLeaderId;
use crate::vote::leader_id_adv;

#[test]
fn test_display() {
    let vote = UncommittedVote::new(leader_id_adv::LeaderId::<u64, u64>::new(1, 2));
    assert_eq!("<T1-N2:->", vote.to_string());
}
