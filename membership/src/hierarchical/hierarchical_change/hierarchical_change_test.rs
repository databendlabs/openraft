use maplit::btreemap;
use maplit::btreeset;

use super::HierarchicalChange;
use crate::NodeChange;
use crate::hierarchical::Group;

#[test]
fn test_display() {
    let change = HierarchicalChange::<u64, ()> {
        node_change: NodeChange {
            add_nodes: btreemap! {4 => ()},
            remove_nodes: btreeset! {5},
            ..Default::default()
        },
        groups: Some(Group::of_voters(2, [1, 2, 3])),
    };
    assert_eq!(
        "{add_nodes: {4: ()}, groups: Group { quorum_size: 2, voters: {1, 2, 3}, groups: {} }, remove_nodes: {5}, roles: {}}",
        change.to_string()
    );
}
