//! Compile-time test to verify all public API paths remain accessible from external crates.
//!
//! This test ensures that refactoring or restructuring of modules
//! does not break any existing public API paths.

#![allow(unused_imports)]
#![allow(dead_code)]

// =============================================================================
// Root-level exports from openraft
// =============================================================================

use openraft::AnyError;
use openraft::AppData;
use openraft::AppDataResponse;
use openraft::AsyncRuntime;
use openraft::BasicNode;
use openraft::Config;
use openraft::ConfigError;
use openraft::EmptyNode;
use openraft::Entry;
use openraft::EntryPayload;
use openraft::ErrorSubject;
use openraft::ErrorVerb;
use openraft::Instant;
use openraft::LinearizerOption;
use openraft::LogId;
use openraft::LogIdOptionExt;
use openraft::LogIndexOptionExt;
use openraft::LogState;
use openraft::Membership;
use openraft::MembershipState;
use openraft::Node;
use openraft::NodeId;
use openraft::OptionalSend;
use openraft::OptionalSerde;
use openraft::OptionalSync;
use openraft::RPCTypes;
use openraft::Raft;
use openraft::RaftLogReader;
use openraft::RaftMetrics;
#[allow(deprecated)]
use openraft::RaftNetwork;
use openraft::RaftNetworkFactory;
use openraft::RaftSnapshotBuilder;
use openraft::RaftState;
use openraft::RaftTypeConfig;
use openraft::ReadPolicy;
use openraft::Snapshot;
use openraft::SnapshotId;
use openraft::SnapshotMeta;
use openraft::SnapshotPolicy;
#[allow(deprecated)]
use openraft::SnapshotSegmentId as DeprecatedSnapshotSegmentId;
use openraft::StorageError;
use openraft::StorageHelper;
use openraft::StoredMembership;
use openraft::ToStorageResult;
use openraft::TryAsRef;
use openraft::UnstartedRaft;
use openraft::Vote;
use openraft::WatchChangeHandle;
use openraft::WatchSender;
use openraft::add_async_trait;
use openraft::anyerror;
// =============================================================================
// async_runtime module exports
// =============================================================================
use openraft::async_runtime;
use openraft::async_runtime::AsyncRuntime as AsyncRuntime2;
use openraft::async_runtime::Instant as Instant2;
use openraft::async_runtime::Mpsc;
use openraft::async_runtime::MpscReceiver;
use openraft::async_runtime::MpscSender;
use openraft::async_runtime::MpscWeakSender;
use openraft::async_runtime::Mutex;
use openraft::async_runtime::Oneshot;
use openraft::async_runtime::OneshotSender;
use openraft::async_runtime::RecvError;
use openraft::async_runtime::SendError;
use openraft::async_runtime::TokioInstant;
use openraft::async_runtime::TryRecvError;
use openraft::async_runtime::Watch;
use openraft::async_runtime::WatchReceiver;
use openraft::async_runtime::WatchSender as WatchSender2;
use openraft::async_runtime::instant;
use openraft::async_runtime::instant::Instant as InstantTrait;
use openraft::async_runtime::mpsc;
use openraft::async_runtime::mpsc::Mpsc as MpscTrait;
use openraft::async_runtime::mpsc::MpscReceiver as MpscReceiverTrait;
use openraft::async_runtime::mpsc::MpscSender as MpscSenderTrait;
use openraft::async_runtime::mpsc::MpscWeakSender as MpscWeakSenderTrait;
use openraft::async_runtime::mpsc::SendError as MpscSendError;
use openraft::async_runtime::mpsc::TryRecvError as MpscTryRecvError;
use openraft::async_runtime::mutex;
use openraft::async_runtime::mutex::Mutex as MutexTrait;
use openraft::async_runtime::oneshot;
use openraft::async_runtime::oneshot::Oneshot as OneshotTrait;
use openraft::async_runtime::oneshot::OneshotSender as OneshotSenderTrait;
use openraft::async_runtime::watch;
use openraft::async_runtime::watch::RecvError as WatchRecvError;
use openraft::async_runtime::watch::SendError as WatchSendError;
use openraft::async_runtime::watch::Watch as WatchTrait;
use openraft::async_runtime::watch::WatchReceiver as WatchReceiverTrait;
use openraft::async_runtime::watch::WatchSender as WatchSenderTrait;
// =============================================================================
// base module exports
// =============================================================================
use openraft::base::OptionalFeatures;
use openraft::base::OptionalSend as BaseOptionalSend;
use openraft::base::OptionalSerde as BaseOptionalSerde;
use openraft::base::OptionalSync as BaseOptionalSync;
// Note: config module is private; items are re-exported at root level

// =============================================================================
// entry module exports
// =============================================================================
use openraft::entry::Entry as EntryModule;
use openraft::entry::EntryPayload as EntryPayloadModule;
use openraft::entry::RaftEntry;
use openraft::entry::RaftPayload;
// =============================================================================
// error module exports
// =============================================================================
use openraft::errors::AllowNextRevertError;
use openraft::errors::ChangeMembershipError;
use openraft::errors::ClientWriteError;
use openraft::errors::EmptyMembership;
use openraft::errors::Fatal;
use openraft::errors::ForwardToLeader;
use openraft::errors::InProgress;
use openraft::errors::Infallible;
use openraft::errors::InitializeError;
#[allow(deprecated)]
use openraft::errors::InstallSnapshotError as DeprecatedInstallSnapshotError;
use openraft::errors::LeaderChanged;
use openraft::errors::LearnerNotFound;
use openraft::errors::LinearizableReadError;
use openraft::errors::MembershipError;
use openraft::errors::NetworkError;
use openraft::errors::NoForward;
use openraft::errors::NodeMetadataChanged;
use openraft::errors::NodeNotFound;
use openraft::errors::NotAllowed;
use openraft::errors::NotInMembers;
use openraft::errors::Operation;
use openraft::errors::QuorumNotEnough;
use openraft::errors::RPCError;
use openraft::errors::RaftError;
use openraft::errors::RemoteError;
use openraft::errors::ReplicationClosed;
use openraft::errors::ShutdownError;
#[allow(deprecated)]
use openraft::errors::SnapshotMismatch as DeprecatedSnapshotMismatch;
use openraft::errors::StreamingError;
use openraft::errors::Timeout;
use openraft::errors::UncommittedLeaderLog;
use openraft::errors::Unreachable;
use openraft::errors::UnsupportedMembershipTransition;
use openraft::errors::decompose;
// =============================================================================
// impls module exports
// =============================================================================
use openraft::impls::BasicNode as ImplsBasicNode;
use openraft::impls::ChangeMembers;
use openraft::impls::EmptyNode as ImplsEmptyNode;
use openraft::impls::Entry as ImplsEntry;
use openraft::impls::LogId as ImplsLogId;
use openraft::impls::NoTimestamp as ImplsNoTimestamp;
use openraft::impls::OneshotResponder;
use openraft::impls::ProgressResponder;
use openraft::impls::TokioRuntime;
use openraft::impls::Vote as ImplsVote;
use openraft::impls::leader_id_adv;
use openraft::impls::leader_id_adv::LeaderId as LeaderIdAdv;
use openraft::impls::leader_id_std;
use openraft::impls::leader_id_std::LeaderId as LeaderIdStd;
// =============================================================================
// log_id module exports
// =============================================================================
use openraft::log_id::LogId as LogIdModule;
use openraft::log_id::LogIdOptionExt as LogIdOptionExtModule;
use openraft::log_id::LogIndexOptionExt as LogIndexOptionExtModule;
// =============================================================================
// Re-exported crates: openraft::macros (openraft-macros)
// =============================================================================
use openraft::macros;
// =============================================================================
// membership module exports
// =============================================================================
use openraft::membership::Membership as MembershipModule;
use openraft::membership::RaftMembershipEditOps;
use openraft::membership::StoredMembership as StoredMembershipModule;
// =============================================================================
// metrics module exports
// =============================================================================
use openraft::metrics::RaftMetrics as RaftMetricsModule;
use openraft::metrics::Wait;
use openraft::metrics::WaitError;
// =============================================================================
// network module exports
// =============================================================================
use openraft::network::Backoff;
use openraft::network::RPCOption;
use openraft::network::RPCTypes as RPCTypesModule;
#[allow(deprecated)]
use openraft::network::RaftNetwork as RaftNetworkModule;
use openraft::network::RaftNetworkFactory as RaftNetworkFactoryModule;
use openraft::network::v2;
use openraft::network::v2::RaftNetworkV2;
// =============================================================================
// raft module exports
// =============================================================================
use openraft::raft::AppendEntriesRequest;
#[allow(deprecated)]
use openraft::raft::AppendEntriesResponse as DeprecatedAppendEntriesResponse;
use openraft::raft::AppendError;
use openraft::raft::AppendResult;
use openraft::raft::AppliedProgress;
use openraft::raft::ClientWriteResponse;
use openraft::raft::ClientWriteResult;
use openraft::raft::CommitProgress;
use openraft::raft::ConflictHint;
use openraft::raft::FlushPoint;
#[allow(deprecated)]
use openraft::raft::InstallSnapshotRequest as DeprecatedInstallSnapshotRequest;
#[allow(deprecated)]
use openraft::raft::InstallSnapshotResponse as DeprecatedInstallSnapshotResponse;
use openraft::raft::Leader;
use openraft::raft::LogProgress;
use openraft::raft::Raft as RaftModule;
use openraft::raft::ReadPolicy as ReadPolicyModule;
use openraft::raft::RuntimeConfigHandle;
use openraft::raft::SnapshotProgress;
use openraft::raft::SnapshotResponse;
use openraft::raft::StreamAppendError;
use openraft::raft::StreamAppendResult;
use openraft::raft::TransferLeaderRequest;
use openraft::raft::UnstartedRaft as UnstartedRaftModule;
use openraft::raft::VoteProgress;
use openraft::raft::VoteRequest;
use openraft::raft::VoteResponse;
use openraft::raft::WatchChangeHandle as WatchChangeHandleModule;
use openraft::raft::WriteManyRequest;
use openraft::raft::WriteOption;
use openraft::raft::WriteRequest;
use openraft::raft::WriteResponse;
use openraft::raft::WriteResult;
use openraft::raft::linearizable_read;
use openraft::raft::linearizable_read::Linearizer;
use openraft::raft::responder;
use openraft::raft::responder::Responder;
use openraft::raft::trigger;
use openraft::raft::trigger::Trigger;
// =============================================================================
// Re-exported crates: openraft::rt (openraft-rt)
// =============================================================================
use openraft::rt;
use openraft::rt::AsyncRuntime as RtAsyncRuntime;
use openraft::rt::Instant as RtInstant;
// =============================================================================
// storage module exports
// =============================================================================
use openraft::storage::ApplyResponder;
use openraft::storage::EntryResponder;
use openraft::storage::IOFlushed;
use openraft::storage::LeaderBoundedStreamError;
use openraft::storage::LeaderBoundedStreamResult;
use openraft::storage::LogApplied;
use openraft::storage::LogState as LogStateModule;
use openraft::storage::RaftLogReader as RaftLogReaderModule;
use openraft::storage::RaftLogReaderExt;
use openraft::storage::RaftLogStorage;
use openraft::storage::RaftLogStorageExt;
use openraft::storage::RaftSnapshotBuilder as RaftSnapshotBuilderModule;
use openraft::storage::RaftStateMachine;
use openraft::storage::Snapshot as SnapshotModule;
use openraft::storage::SnapshotMeta as SnapshotMetaModule;
use openraft::storage::SnapshotSignature;
use openraft::storage::StorageHelper as StorageHelperModule;
// =============================================================================
// testing module exports
// =============================================================================
use openraft::testing;
use openraft::testing::log::StoreBuilder as LogStoreBuilder;
use openraft::testing::log::Suite as LogSuite;
// =============================================================================
// timestamp module exports
// =============================================================================
use openraft::timestamp::NoTimestamp;
use openraft::timestamp::RaftTimestamp;
use openraft::timestamp::TimestampSource;
use openraft::timestamp::Timestamped;
// =============================================================================
// type_config module exports
// =============================================================================
use openraft::type_config::AsyncRuntime as TypeConfigAsyncRuntime;
use openraft::type_config::OneshotSender as TypeConfigOneshotSender;
use openraft::type_config::RaftTypeConfig as TypeConfigRaftTypeConfig;
use openraft::type_config::async_runtime as type_config_async_runtime;
// =============================================================================
// vote module exports
// =============================================================================
use openraft::vote::RaftLeaderId;
use openraft::vote::RaftTerm;
use openraft::vote::Vote as VoteModule;
// =============================================================================
// openraft-legacy crate exports
// =============================================================================
use openraft_legacy::network_v1::AppendEntriesResponse;
use openraft_legacy::network_v1::InstallSnapshotError;
use openraft_legacy::network_v1::InstallSnapshotRequest;
use openraft_legacy::network_v1::InstallSnapshotResponse;
use openraft_legacy::network_v1::SnapshotMismatch;
use openraft_legacy::network_v1::SnapshotReceiverFactory;
use openraft_legacy::network_v1::SnapshotSegmentId;
use openraft_membership::Config as ProvidedConfig;
use openraft_membership::ExplicitChange as ProvidedExplicitChange;
use openraft_membership::ExplicitMembership as ProvidedExplicitMembership;
use openraft_membership::GridChange as ProvidedGridChange;
use openraft_membership::GridMembership as ProvidedGridMembership;
use openraft_membership::HierarchicalChange as ProvidedHierarchicalChange;
use openraft_membership::HierarchicalMembership as ProvidedHierarchicalMembership;
use openraft_membership::ThresholdChange as ProvidedThresholdChange;
use openraft_membership::ThresholdMembership as ProvidedThresholdMembership;
use openraft_membership::WeightedChange as ProvidedWeightedChange;
use openraft_membership::WeightedMembership as ProvidedWeightedMembership;
use openraft_membership::errors::InvalidGrid as ProvidedInvalidGrid;
use openraft_membership::errors::InvalidGroups as ProvidedInvalidGroups;
use openraft_membership::errors::InvalidQuorumLists as ProvidedInvalidQuorumLists;
use openraft_membership::errors::InvalidThresholds as ProvidedInvalidThresholds;
use openraft_membership::errors::InvalidWeights as ProvidedInvalidWeights;
use openraft_membership::quorum::ExplicitQuorumSet as ProvidedExplicitQuorumSet;
use openraft_membership::quorum::GridQuorumSet as ProvidedGridQuorumSet;
use openraft_membership::quorum::GridRule as ProvidedGridRule;
use openraft_membership::quorum::Group as ProvidedGroup;
use openraft_membership::quorum::HierarchicalQuorumSet as ProvidedHierarchicalQuorumSet;
use openraft_membership::quorum::Joint as ProvidedJoint;
use openraft_membership::quorum::ThresholdQuorumSet as ProvidedThresholdQuorumSet;
use openraft_membership::quorum::WeightedQuorumSet as ProvidedWeightedQuorumSet;
// =============================================================================
// Macros
// =============================================================================

// Test that declare_raft_types macro is accessible
// openraft::declare_raft_types! is tested implicitly by usage in examples

// A wrapper combines optional standard operations with conversions for general
// membership edits, without adding a constructor to RaftMembershipEdit.
mod compatible_edit {
    use std::convert::Infallible;
    use std::fmt;

    use openraft::Raft;
    use openraft::RaftTypeConfig;
    use openraft::entry::RaftPayload;
    use openraft::errors::MembershipError;
    use openraft::impls::ChangeMembers;
    use openraft::impls::Membership;
    use openraft::membership::RaftMembershipEdit;
    use openraft::membership::RaftMembershipEditOps;
    use openraft::storage::RaftStateMachine;

    #[derive(Debug)]
    struct Edit(ChangeMembers<u64, ()>);

    impl fmt::Display for Edit {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            fmt::Display::fmt(&self.0, f)
        }
    }

    impl From<ChangeMembers<u64, ()>> for Edit {
        fn from(edit: ChangeMembers<u64, ()>) -> Self {
            Self(edit)
        }
    }

    impl RaftMembershipEdit<Membership<u64, ()>> for Edit {
        type Error = Infallible;

        fn apply(
            self,
            current: &Membership<u64, ()>,
            retain: bool,
        ) -> Result<Membership<u64, ()>, MembershipError<u64, Infallible>> {
            self.0.apply(current, retain)
        }
    }

    impl RaftMembershipEditOps<Membership<u64, ()>> for Edit {
        fn add_learner(id: u64, node: ()) -> Self {
            Self(<ChangeMembers<u64, ()> as RaftMembershipEditOps<Membership<u64, ()>>>::add_learner(id, node))
        }
    }

    openraft::declare_raft_types!(Config: Node = (), MembershipEdit = Edit);

    async fn custom_apis<SM>(raft: &Raft<Config, SM>)
    where SM: RaftStateMachine<Config> {
        raft.add_learner(4, (), false).await.unwrap();
        raft.add_learner(5, (), true).await.unwrap();
        let change = ChangeMembers::AddNodes(Default::default());
        let response = raft.change_membership(change, true).await.unwrap();
        let payload = <Config as RaftTypeConfig>::Payload::blank();
        raft.append_membership(response.membership.unwrap(), payload, []).await.unwrap();
    }
}

// The handles that `Raft::watch_*_progress()` return have public names, so an
// application can keep them in fields and return them from functions.
mod progress_handles {
    use openraft::Raft;
    use openraft::RaftTypeConfig;
    use openraft::raft::AppliedProgress;
    use openraft::raft::CommitProgress;
    use openraft::raft::LogProgress;
    use openraft::raft::SnapshotProgress;
    use openraft::raft::VoteProgress;
    use openraft::storage::RaftStateMachine;

    struct ProgressHandles<C>
    where C: RaftTypeConfig
    {
        log: LogProgress<C>,
        vote: VoteProgress<C>,
        commit: CommitProgress<C>,
        snapshot: SnapshotProgress<C>,
        applied: AppliedProgress<C>,
    }

    fn watch_progress<C, SM>(raft: &Raft<C, SM>) -> ProgressHandles<C>
    where
        C: RaftTypeConfig,
        SM: RaftStateMachine<C>,
    {
        ProgressHandles {
            log: raft.watch_log_progress(),
            vote: raft.watch_vote_progress(),
            commit: raft.watch_commit_progress(),
            snapshot: raft.watch_snapshot_progress(),
            applied: raft.watch_apply_progress(),
        }
    }
}

#[test]
fn test_public_api_accessible() {
    let age = std::time::Duration::from_millis(100);
    let _linearizer_option = LinearizerOption::new(Some(age), true);
}
