use super::IOId;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::type_config::alias::VoteOf;
use crate::vote::raft_vote::RaftVoteExt;

#[test]
fn test_display() {
    let vote = VoteOf::<UTConfig>::new(1, 2);
    assert_eq!("(<T1-N2:->)", IOId::<UTConfig>::new(&vote).to_string());

    let vote = VoteOf::<UTConfig>::new_committed(1, 2).to_committed();
    let io_id = IOId::<UTConfig>::new_log_io(vote, Some(log_id(1, 2, 3)));
    assert_eq!("(by:<T1-N2:Q>, T1-N2.3)", io_id.to_string());
}
