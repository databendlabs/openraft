use std::fmt::Debug;
use std::fmt::Display;

use openraft_macros::since;

use crate::base::OptionalFeatures;

/// A trait without items, kept so that code that imports it still compiles.
///
/// Every log entry is an [`Entry`](crate::impls::Entry), which has the methods this trait had,
/// such as [`log_id()`](crate::impls::Entry::log_id) and
/// [`new_normal()`](crate::impls::Entry::new_normal), as inherent methods. A method call on an
/// entry needs no trait, so remove `use openraft::entry::RaftEntry;`.
#[since(version = "0.10.3", change = "removed all methods and associated types")]
#[since(version = "0.10.2", change = "removed `set_log_id`")]
#[since(
    version = "0.10.0",
    change = "replaced `D`, `NodeId`, and `Node` associated types with `Payload`"
)]
#[since(
    version = "0.10.0",
    change = "moved membership inspection from `RaftPayload` to `RaftEntry`"
)]
#[since(
    version = "0.10.0",
    change = "removed `C: RaftTypeConfig` generic parameter, added associated types"
)]
pub trait RaftEntry
where Self: OptionalFeatures + Debug + Display
{
}
