//! [`Schedule`]: the order in which a [`SimRuntime`](crate::SimRuntime) runs what is ready.

use std::str::FromStr;

/// The order in which a [`SimRuntime`](crate::SimRuntime) polls ready tasks and fires timers that
/// share a deadline.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Schedule {
    /// Poll tasks in the order they became ready, and fire timers that share a deadline in the
    /// order they were created.
    #[default]
    Fifo,
    /// Poll a ready task drawn at random, and fire timers that share a deadline in a random order.
    /// The draws come from the seed, so a seed replays the same schedule.
    Random,
}

impl FromStr for Schedule {
    type Err = String;

    /// Parses `fifo` or `random`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "fifo" => Ok(Self::Fifo),
            "random" => Ok(Self::Random),
            _ => Err(format!("unknown schedule {s:?}: expected \"fifo\" or \"random\"")),
        }
    }
}
