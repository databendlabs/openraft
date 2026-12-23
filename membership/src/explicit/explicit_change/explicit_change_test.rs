use maplit::btreemap;
use maplit::btreeset;

use super::ExplicitChange;
use crate::NodeChange;

#[test]
fn test_display() {
    let change = ExplicitChange::<u64, ()> {
        node_change: NodeChange {
            add_nodes: btreemap! {4 => ()},
            remove_nodes: btreeset! {5},
            ..Default::default()
        },
        read: Some(vec![btreeset! {1, 2}]),
        write: None,
    };
    assert_eq!(
        "{add_nodes: {4: ()}, read: [{1, 2}], write: None, remove_nodes: {5}, roles: {}}",
        change.to_string()
    );
}
