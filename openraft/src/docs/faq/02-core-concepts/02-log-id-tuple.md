### Why is log id a tuple of `(term, node_id, log_index)`?

In standard Raft, a log id is `(term, log_index)`. Openraft's default leader
ID, [`leader_id_adv`][], adds the node ID, so that more than one leader can be
elected in a term and the greatest `(term, node_id)` wins. This minimizes the
chance of election conflicts. With [`leader_id_std`][], a log id is
`(term, log_index)`, as in standard Raft.
See: [`leader-id`](`crate::docs::data::leader_id`) for details.

[`leader_id_adv`]: `crate::impls::leader_id_adv`
[`leader_id_std`]: `crate::impls::leader_id_std`
