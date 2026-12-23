use maplit::btreemap;
use maplit::btreeset;

use super::GridChange;
use crate::NodeChange;

#[test]
fn test_display() {
    let change = GridChange::<u64, ()> {
        node_change: NodeChange {
            add_nodes: btreemap! {4 => ()},
            remove_nodes: btreeset! {5},
            ..Default::default()
        },
        grid: Some(vec![vec![1, 2], vec![3, 4]]),
    };
    assert_eq!(
        "{add_nodes: {4: ()}, grid: [[1, 2], [3, 4]], remove_nodes: {5}, roles: {}}",
        change.to_string()
    );
}
