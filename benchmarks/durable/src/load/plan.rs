//! What each operation of a run writes and whether its history is kept, as `process_profile.py`
//! decides them, so that a run reads the same with either load generator.

/// The history stream of writes, mixed into the sampling hash as `process_profile.py` does.
const WRITE_STREAM: u64 = 0x77_7269_7465;

/// The SplitMix64 finalizer, `process_profile.py`'s `mixed()`.
pub(crate) fn mixed(value: u64) -> u64 {
    let value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
}

/// The keys, values and history sampling of one run.
#[derive(Debug, Clone)]
pub(crate) struct Plan {
    pub(crate) run_id: String,
    pub(crate) seed: u64,
    pub(crate) keys: u64,
    pub(crate) hot_key_percent: u64,
    pub(crate) payload_bytes: usize,
    /// Keep the history of one operation in this many; 0 keeps none.
    pub(crate) history_every: u64,
}

impl Plan {
    /// The key that operation `operation` writes.
    pub(crate) fn key(&self, operation: u64) -> String {
        let value = mixed(operation ^ self.seed);
        let key = if value % 100 < self.hot_key_percent {
            0
        } else {
            value % self.keys
        };
        format!("bench/{}/{key}", self.run_id)
    }

    /// The value that operation `operation` writes; a response carries it back.
    pub(crate) fn value(&self, operation: u64) -> String {
        format!("{}:{operation}:{}", self.run_id, "x".repeat(self.payload_bytes))
    }

    /// Whether the history keeps the attempts of operation `operation`.
    pub(crate) fn sampled(&self, operation: u64) -> bool {
        self.history_every != 0 && mixed(operation ^ WRITE_STREAM ^ self.seed).is_multiple_of(self.history_every)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> Plan {
        Plan {
            run_id: "r".into(),
            seed: 1,
            keys: 64,
            hot_key_percent: 0,
            payload_bytes: 3,
            history_every: 3,
        }
    }

    #[test]
    fn the_hash_matches_the_python_driver() {
        // `process_profile.mixed()` of each input.
        let want = [
            (0, 0),
            (1, 6238072747940578789),
            (7, 1346066267577507604),
            (12345, 17540659726606785873),
            (9223372036854775813, 5517130817076012570),
        ];
        for (input, output) in want {
            assert_eq!(output, mixed(input), "mixed({input})");
        }
    }

    #[test]
    fn an_operation_writes_what_the_python_driver_writes() {
        let plan = plan();
        assert_eq!("bench/r/20", plan.key(5));
        assert_eq!("r:5:xxx", plan.value(5));
        assert!(plan.sampled(5));

        let hot = Plan {
            hot_key_percent: 100,
            ..plan.clone()
        };
        assert_eq!("bench/r/0", hot.key(5), "every key is hot");

        let none = Plan {
            history_every: 0,
            ..plan
        };
        assert!(!none.sampled(5));
    }
}
