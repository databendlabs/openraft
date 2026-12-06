use openraft_macros::since;

/// The output of the future chosen by [`AsyncRuntime::select5`](crate::AsyncRuntime::select5).
#[since(version = "0.10.3")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Select5<A, B, C, D, E> {
    /// The first future completed.
    First(A),
    /// The second future completed.
    Second(B),
    /// The third future completed.
    Third(C),
    /// The fourth future completed.
    Fourth(D),
    /// The fifth future completed.
    Fifth(E),
}
