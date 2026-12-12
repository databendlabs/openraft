//! Test the `declare_raft_types` macro with default values

#![allow(dead_code)]

use std::fmt;
use std::hash::Hash;

use openraft_rt_tokio::TokioRuntime;

use crate::Membership;
use crate::RaftTypeConfig;
use crate::declare_raft_types;
use crate::entry::RaftPayload;
use crate::impls::EntryPayload;
use crate::impls::NoTimestamp;
use crate::raft::ChangeMembershipRequest;

#[derive(Debug)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
struct CustomPayload(EntryPayload<u64, Membership<u64, ()>>);

impl fmt::Display for CustomPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl RaftPayload for CustomPayload {
    type D = u64;
    type Membership = Membership<u64, ()>;
    type Timestamp = NoTimestamp;

    fn blank() -> Self {
        Self(EntryPayload::blank())
    }

    fn with_normal(self, data: u64) -> Self {
        Self(self.0.with_normal(data))
    }

    fn with_membership(self, membership: Membership<u64, ()>) -> Self {
        Self(self.0.with_membership(membership))
    }

    fn get_membership(&self) -> Option<Membership<u64, ()>> {
        self.0.get_membership()
    }
}

declare_raft_types!(
    All:
        NodeId = u64,
        Node = (),

        /// This is AppData
        D = u64,
        #[allow(dead_code)]
        #[allow(dead_code)]
        R = (),
        Term = u64,
        LeaderId = crate::impls::leader_id_std::LeaderId<u64, u64>,
        Entry = crate::impls::Entry<<Self::LeaderId as crate::vote::RaftLeaderId>::Committed, Self::Payload>,
        Vote = crate::impls::Vote<Self::LeaderId>,
        AsyncRuntime = TokioRuntime,
        Responder<T> = crate::impls::OneshotResponder<Self, T>,
        Batch<X> = Vec<X>,
);

declare_raft_types!(
    WithoutD:
        R = (),
        NodeId = u64,
        Node = (),
        Entry = crate::impls::Entry<<Self::LeaderId as crate::vote::RaftLeaderId>::Committed, Self::Payload>,
        AsyncRuntime = TokioRuntime,
);

declare_raft_types!(
    WithoutR:
        D = u64,
        NodeId = u64,
        Node = (),
        Entry = crate::impls::Entry<<Self::LeaderId as crate::vote::RaftLeaderId>::Committed, Self::Payload>,
        AsyncRuntime = TokioRuntime,
);

#[cfg(feature = "tokio-rt")]
declare_raft_types!(EmptyWithColon:);

#[cfg(feature = "tokio-rt")]
declare_raft_types!(Empty);

declare_raft_types!(
    WithCustomPayload:
        D = u64,
        R = (),
        Node = (),
        Payload = CustomPayload,
        ErrorSource = anyerror::AnyError,
        AsyncRuntime = TokioRuntime,
);

declare_raft_types!(
    /// Its `cfg` holds, so the struct also gets the `derive` that an impl does not accept.
    #[cfg(test)]
    #[derive(Hash)]
    pub(crate) CfgEnabled:
        D = u64,
        AsyncRuntime = TokioRuntime,
);

declare_raft_types!(
    #[cfg(not(test))]
    CfgDisabled:
        D = u64,
        AsyncRuntime = TokioRuntime,
);

// The default `AsyncRuntime` exists only with `tokio-rt`.
declare_raft_types!(
    #[cfg(feature = "tokio-rt")]
    CfgEnabledWithoutColon
);

declare_raft_types!(
    #[cfg(not(test))]
    CfgDisabledWithoutColon
);

// These reuse the names of the disabled declarations: a struct left behind would conflict with
// them, and an impl left behind would require the derives they lack.
struct CfgDisabled;
struct CfgDisabledWithoutColon;

#[test]
fn test_payload_type() {
    fn assert_payload<C, P>()
    where
        C: RaftTypeConfig<Payload = P>,
        P: RaftPayload,
    {
    }

    assert_payload::<WithCustomPayload, CustomPayload>();
    #[cfg(feature = "tokio-rt")]
    assert_payload::<Empty, EntryPayload<String, Membership<u64, crate::impls::BasicNode>>>();
}

#[test]
fn test_app_data_types() {
    fn assert_app_data<C, D, R>()
    where C: RaftTypeConfig<D = D, R = R> {
    }

    assert_app_data::<WithoutD, String, ()>();
    assert_app_data::<WithoutR, u64, String>();
}

#[test]
fn test_generic_types() {
    fn assert_generic_types<C, R, B>()
    where C: RaftTypeConfig<Responder<u64> = R, Batch<u64> = B> {
    }

    assert_generic_types::<All, crate::impls::OneshotResponder<All, u64>, Vec<u64>>();
    #[cfg(feature = "tokio-rt")]
    assert_generic_types::<Empty, crate::impls::ProgressResponder<Empty, u64>, crate::impls::InlineBatch<u64>>();
}

#[test]
fn test_cfg_inside_invocation() {
    fn assert_type_config<C>()
    where C: RaftTypeConfig {
    }

    fn assert_hash<C>()
    where C: Hash {
    }

    assert_type_config::<CfgEnabled>();
    assert_hash::<CfgEnabled>();
    #[cfg(feature = "tokio-rt")]
    assert_type_config::<CfgEnabledWithoutColon>();
}

#[test]
fn test_change_membership_request_accepts_distinct_non_clone_payloads() {
    let joint_payload = CustomPayload(EntryPayload::Normal(1));
    let uniform_payload = CustomPayload(EntryPayload::Normal(2));
    let request =
        ChangeMembershipRequest::<WithCustomPayload>::new([1], false).with_payload(joint_payload, uniform_payload);

    let (_, _, _, payloads) = request.into_parts();
    let (joint_payload, uniform_payload) = payloads.unwrap();
    let actual = (joint_payload.0, uniform_payload.0);
    let expected = (EntryPayload::Normal(1), EntryPayload::Normal(2));
    assert_eq!(expected, actual);
}
