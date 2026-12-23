use maplit::btreemap;
use maplit::btreeset;

use super::WeightedChange;
use crate::NodeChange;

#[test]
fn test_display() {
    let change = WeightedChange::<u64, ()> {
        node_change: NodeChange {
            add_nodes: btreemap! {4 => ()},
            remove_nodes: btreeset! {5},
            ..Default::default()
        },
        weights: Some(btreemap! {1 => 3, 2 => 1}),
        write_weight: Some(2),
    };
    assert_eq!(
        "{add_nodes: {4: ()}, weights: {1: 3, 2: 1}, write_weight: 2, remove_nodes: {5}, roles: {}}",
        change.to_string()
    );
}
