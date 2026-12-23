use maplit::btreeset;

use super::EntryResponderBuilder;
use crate::Membership;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::entry::RaftEntry;
use crate::type_config::alias::EntryOf;

#[test]
fn test_display() {
    let builder = EntryResponderBuilder::<UTConfig> {
        entry: EntryOf::<UTConfig>::new_blank(log_id(1, 2, 3)),
        responder: None,
    };
    assert_eq!(
        "EntryResponderBuilder(log_id=T1-N2.3, has_responder=false, has_membership=false)",
        builder.to_string()
    );

    let membership = Membership::new_with_defaults(vec![btreeset! {1}], []);
    let builder = EntryResponderBuilder::<UTConfig> {
        entry: EntryOf::<UTConfig>::new_membership(log_id(1, 2, 4), membership),
        responder: None,
    };
    assert_eq!(
        "EntryResponderBuilder(log_id=T1-N2.4, has_responder=false, has_membership=true)",
        builder.to_string()
    );
}
