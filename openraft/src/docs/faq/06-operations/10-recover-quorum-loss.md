### How do I recover a cluster that has permanently lost a quorum?

When no quorum of the membership can ever form again, for example after two of
three voters lost their disks, the cluster cannot elect a leader or commit an
entry, and no Openraft API can change its membership. Recovery is an operator
action outside Raft: with every node stopped, rewrite the membership in one
surviving node's storage so that this node is the only voter, start it, then
add new nodes with fresh IDs.

Recovery loses every committed entry that the kept log does not hold, and the
lost nodes must never come back with their data or their IDs. While a quorum
still runs, replace a failed node through membership changes instead.

See [`cluster_recovery`][] for how to choose the log to keep, the storage
change, and how this differs from first bootstrap and from replacing one failed
node.

[`cluster_recovery`]: `crate::docs::cluster_control::cluster_recovery`
