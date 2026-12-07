use std::collections::BTreeMap;

use openraft::errors::NodeNotFound;
use openraft::macros::since;

use crate::NodeId;
use crate::pb;
use crate::typ;

/// Decodes membership from the wire, rejecting voters that lack node metadata.
#[since(version = "0.10.3", change = "replaced the infallible `From` conversion")]
impl TryFrom<pb::Membership> for typ::Membership {
    type Error = NodeNotFound<NodeId>;

    fn try_from(value: pb::Membership) -> Result<Self, Self::Error> {
        let configs = value.configs.into_iter().map(|c| c.node_ids.into_keys().collect()).collect();
        Self::new(configs, value.nodes)
    }
}

impl From<typ::Membership> for pb::Membership {
    fn from(value: typ::Membership) -> Self {
        let mut configs = vec![];
        for c in value.get_joint_config() {
            let mut node_ids = BTreeMap::new();
            for nid in c.iter() {
                node_ids.insert(*nid, ());
            }
            configs.push(pb::NodeIdSet { node_ids });
        }
        let nodes = value.nodes().map(|(nid, n)| (*nid, n.clone())).collect();
        pb::Membership { configs, nodes }
    }
}
