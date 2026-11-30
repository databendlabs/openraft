//! Reasons a [`Config`](crate::Config) field value failed validation.

use openraft_macros::since;

/// Why a [`Config`](crate::Config) field value failed validation in
/// [`ConfigError::InvalidValue`](crate::ConfigError::InvalidValue).
#[since(version = "0.10.3")]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum InvalidValueReason {
    /// The field value must be strictly greater than zero.
    #[error("must be greater than 0")]
    MustBePositive,
}
