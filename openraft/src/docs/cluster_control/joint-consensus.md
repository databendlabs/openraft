# Joint Consensus in OpenRaft

## Introduction

Joint consensus is a mechanism in the Raft protocol that allows for safe changes to cluster membership.
When membership changes occur (such as adding or removing nodes), the cluster transitions through a joint configuration
phase where both old and new configurations are considered valid. This ensures that the cluster maintains availability
and safety during transitions.

## Membership Change Process

OpenRaft implements membership changes using a two-phase joint consensus approach:

1. **First Phase:** Apply a membership change request (e.g., `AddVoters({x})`) to the current configuration, forming a
   joint configuration that contains both the old and new configurations. This joint configuration is then committed.
   The same application also yields the target configuration, the one the request describes.

2. **Second Phase:** Append the target configuration computed in the first phase. This transitions the cluster from
   joint configuration to a uniform configuration and is then committed.

When OpenRaft can prove that every quorum of the current configuration intersects every quorum of the new one, such as
when the change adds or removes one voter, the first phase writes the new uniform configuration directly, and there is
no second phase.

## Concurrent changes

The second phase does not interpret the request again. It appends the target
configuration that the first phase computed, and it requires the last
membership log to still be the joint configuration of its own first phase. A
concurrent change therefore cannot make a second phase append a configuration
that neither request asked for: a change whose joint configuration another
change has replaced fails with `PreconditionFailed`, and the cluster ends in the
target of the change that replaced it.

A single change in progress is not affected. With concurrent changes, check
the result: the changes that lose the precondition fail, and the cluster ends
in the target of the last change to append its joint configuration.
[Does OpenRaft support calling `change_membership` in parallel?][`faq_parallel`]
walks through an example.

Thanks to @tvsfx for the feedback and the detailed explanation behind this
design.

[`faq_parallel`]: `crate::docs::faq#does-openraft-support-calling-change_membership-in-parallel`
