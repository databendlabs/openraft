## Leader-id in Advanced mode and Standard mode

Openraft provides two `LeaderId` types to switch between these two modes:
- the default mode: every term may have more than one leader
  (enabled by default, or explicitly by setting [`RaftTypeConfig::LeaderId`] to [`leader_id_adv::LeaderId`]).
- and the standard Raft mode: every term has only one leader
  (enabled by setting [`RaftTypeConfig::LeaderId`] to [`leader_id_std::LeaderId`]).

[`leader_id_adv::LeaderId`] is totally ordered.
[`leader_id_std::LeaderId`] is `PartialOrd`.

### Definition of `LeaderId`

Within Openraft, and also implicitly in the standard Raft, `LeaderId` is used to uniquely identify a leader.
The `LeaderId` could either be a confirmed leader, one that has been granted by a `Quorum`, or a potential `Leader`, such as a `Candidate`.

- In standard Raft, the definition of `LeaderId` as `(term, node_id)` implies a **`partial order`**, although it is not explicitly articulated in the original paper.

  When comparing two `LeaderId` `A` and `B`, the partial order for `LeaderId` in standard Raft is as follows:

  `A.term > B.term ↔ A > B`.
  <br/><br/>

- Conversely, in Openraft, with [`leader_id_adv::LeaderId`], `LeaderId` follows a `total order` based on lexicographical comparison:

  `A.term > B.term || (A.term == B.term && A.node_id > B.node_id) ↔ A > B`.

Using [`leader_id_std::LeaderId`] makes `LeaderId` conform to the `partial order` seen in standard Raft.

### Usage of `LeaderId`

When handling `VoteRequest`, both Openraft and standard Raft (though not explicitly detailed) rely on the ordering of
`LeaderId` to decide whether to grant a vote:
**a node will grant a vote with a `LeaderId` that is greater than any it has previously granted**.

Consequently, by default in Openraft (with [`leader_id_adv::LeaderId`]), it is possible to elect multiple `Leader`s
within the same term, with the last elected `Leader` being recognized as valid. In contrast, under standard Raft protocol,
only a single `Leader` is elected per `term`.

### Default: advanced mode

Use `openraft::impls::leader_id_adv::LeaderId` for [`RaftTypeConfig::LeaderId`] or leave it to default to switch to advanced mode.
In both modes, `LeaderId` takes two type parameters, `LeaderId<Term, NID>`,
which are the configured [`RaftTypeConfig::Term`] and [`RaftTypeConfig::NodeId`].

In advanced mode, [`leader_id_adv::LeaderId`] has the fields `term` and `node_id`.
It derives `PartialOrd` and `Ord`, comparing `term` first and then `node_id`,
so it is a **totally ordered** value (two or more leaders can be granted in the same term):

```rust
use openraft::impls::leader_id_adv::LeaderId;

let lid = |term: u64, node_id: u64| LeaderId { term, node_id };

// Different terms: the greater term is greater, whatever the node.
assert!(lid(3, 1) > lid(2, 2));
// Same term, same node: equal.
assert!(lid(3, 1) == lid(3, 1));
// Same term, different nodes: the greater node ID is greater.
assert!(lid(3, 2) > lid(3, 1));
```

Which means, in a single `term`, there could be more than one leader
elected (although only the last is valid and can commit logs).

- Pros: election conflict is minimized,

- Cons: `LogId` becomes larger: every log has to store an additional `NodeId` in `LogId`:
  `LogId: {{term, NodeId}, index}`.
  If an application uses a big `NodeId` type, e.g., UUID, the penalty may not
  be negligible.


#### Standard mode

Use `openraft::impls::leader_id_std::LeaderId` for [`RaftTypeConfig::LeaderId`] to switch to standard mode.
In the standard mode, [`leader_id_std::LeaderId`] has the fields `term` and `voted_for`, the candidate that it votes for in that term.
`voted_for` is a plain `NID`, not an `Option`: every `LeaderId` names a candidate.
`LeaderId` is a **partially ordered** value (no two leaders can be granted in the same term):
a greater `term` is greater, whatever the candidate.
In the same `term`, two `LeaderId`s are equal if they name the same candidate, and incomparable otherwise.

```rust
use openraft::impls::leader_id_std::LeaderId;

let lid = |term: u64, voted_for: u64| LeaderId { term, voted_for };

// Different terms: the greater term is greater, whatever the node.
assert!(lid(3, 1) > lid(2, 2));
// Same term, same node: equal.
assert!(lid(3, 1) == lid(3, 1));
// Same term, different nodes: incomparable.
assert_eq!(lid(3, 1).partial_cmp(&lid(3, 2)), None);
```

In this mode, only one leader can be elected in each `term`.

With the `serde` feature, `voted_for` is still encoded as `Option<NID>`,
the encoding of openraft-0.9 and earlier, in which this field was an `Option`.
This keeps the encoding identical to earlier versions, so a stored `LeaderId` that names a candidate needs no migration.
It does not make the field optional: decoding a `None` fails.

The partial order between `Vote` is defined as:
Given two `Vote` `a` and `b`:
`a > b` iff:

```ignore
a.leader_id > b.leader_id || (
  !(a.leader_id < b.leader_id) && a.committed > b.committed
)
```

In other words, if `a.leader_id` and `b.leader_id` is not
comparable(`!(a.leader_id>=b.leader_id) && !(a.leader_id<=b.leader_id)`), use
field `committed` to determine the order between `a` and `b`.

Because a leader must be granted by a quorum before committing any log, two
incomparable `leader_id` cannot both be granted.
So letting a committed `Vote` override an incomparable non-committed vote is safe.

- Pros: `LogId` just store a `term`.

- Cons: election conflicting rate may increase.


[`RaftTypeConfig::LeaderId`]: crate::RaftTypeConfig::LeaderId
[`RaftTypeConfig::NodeId`]: crate::RaftTypeConfig::NodeId
[`RaftTypeConfig::Term`]: crate::RaftTypeConfig::Term
[`leader_id_adv::LeaderId`]: `crate::impls::leader_id_adv::LeaderId`
[`leader_id_std::LeaderId`]: `crate::impls::leader_id_std::LeaderId`
