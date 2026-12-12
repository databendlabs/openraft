use std::fmt::Debug;
use std::fmt::Display;

use openraft_macros::since;

use crate::AppData;
use crate::base::OptionalFeatures;
use crate::membership::RaftMembership;
use crate::timestamp::RaftTimestamp;

/// Defines operations for constructing and inspecting an entry payload.
#[since(
    version = "0.10.3",
    change = "added the `Timestamp` associated type, `with_timestamp()` and `timestamp()`"
)]
#[since(
    version = "0.10.0",
    change = "replaced `NodeId` and `Node` associated types with `Membership`"
)]
#[since(
    version = "0.10.0",
    change = "replaced generic parameters with associated types and added construction methods"
)]
#[since(
    version = "0.10.0",
    change = "replaced `C: RaftTypeConfig` with `NID: NodeId, N: Node`"
)]
pub trait RaftPayload
where Self: OptionalFeatures + Debug + Display + Sized + 'static
{
    /// Application-specific data stored in the payload.
    #[since(version = "0.10.0")]
    type D: AppData;

    /// The membership type that a membership payload carries.
    #[since(version = "0.10.0")]
    type Membership: RaftMembership;

    /// The timestamp type that this payload can store.
    ///
    /// A payload that stores no timestamp sets it to
    /// [`NoTimestamp`](crate::impls::NoTimestamp), as the default
    /// [`EntryPayload`](crate::impls::EntryPayload) does, and keeps the default
    /// [`with_timestamp()`](Self::with_timestamp) and [`timestamp()`](Self::timestamp).
    #[since(version = "0.10.3")]
    type Timestamp: RaftTimestamp;

    /// Create a blank payload.
    ///
    /// OpenRaft uses a new blank payload as the base of a membership-change entry when the
    /// application does not supply a payload.
    #[since(version = "0.10.0")]
    fn blank() -> Self;

    /// Replace the normal application data in this payload.
    #[since(version = "0.10.0")]
    fn with_normal(self, data: Self::D) -> Self;

    /// Replace the membership in this payload.
    ///
    /// OpenRaft calls this method for every physical membership-change entry. An implementation
    /// may preserve other application fields.
    #[since(version = "0.10.0")]
    fn with_membership(self, membership: Self::Membership) -> Self;

    /// Return `Some(Membership)` if the entry payload contains a membership payload.
    #[since(version = "0.10.0", change = "use associated node types")]
    fn get_membership(&self) -> Option<Self::Membership>;

    /// Set the timestamp of this payload.
    ///
    /// An implementation must keep the payload's other content, its normal data and its
    /// membership. The default stores nothing: a payload that stores a timestamp overrides it and
    /// [`timestamp()`](Self::timestamp) together.
    #[since(version = "0.10.3")]
    fn with_timestamp(self, timestamp: Self::Timestamp) -> Self {
        let _ = timestamp;
        self
    }

    /// Return the timestamp this payload stores, or `None` if it stores none.
    ///
    /// It returns an owned value, as [`get_membership()`](Self::get_membership) does, so that a
    /// payload may store the timestamp in another form. The default returns `None`.
    #[since(version = "0.10.3")]
    fn timestamp(&self) -> Option<Self::Timestamp> {
        None
    }

    /// Create a payload containing normal application data.
    #[since(version = "0.10.0")]
    fn normal(data: Self::D) -> Self {
        let payload = Self::blank();
        payload.with_normal(data)
    }

    /// Create a payload containing a membership.
    #[since(version = "0.10.0")]
    fn membership(membership: Self::Membership) -> Self {
        let payload = Self::blank();
        payload.with_membership(membership)
    }
}
