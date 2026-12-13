//! The two kinds of operation a run sends, as `process_profile.py` names them.

/// A write, a `Set` of one key, or a read of one key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Write,
    Read,
}

impl Kind {
    /// The name in the report and in each history event.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Kind::Write => "write",
            Kind::Read => "read",
        }
    }

    /// The history stream mixed into the sampling hash, as `Recorder.event()` does.
    pub(crate) fn stream(self) -> u64 {
        match self {
            Kind::Write => 0x77_7269_7465,
            Kind::Read => 0x7265_6164,
        }
    }
}
