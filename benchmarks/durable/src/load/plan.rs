//! What each operation of a run writes or reads, whether its history is kept, and whether a value
//! read is one the run could have written, as `process_profile.py` decides them, so that a run
//! reads the same with either load generator.

use serde_json::Value;

use crate::acknowledged::Acknowledgement;
use crate::kind::Kind;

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
    /// The index of the key that operation `operation` writes or reads.
    pub(crate) fn key_index(&self, operation: u64) -> u64 {
        let value = mixed(operation ^ self.seed);
        if value % 100 < self.hot_key_percent {
            0
        } else {
            value % self.keys
        }
    }

    /// The key of index `index`.
    pub(crate) fn key(&self, index: u64) -> String {
        format!("bench/{}/{index}", self.run_id)
    }

    /// The value that operation `operation` writes; a response carries it back.
    pub(crate) fn value(&self, operation: u64) -> String {
        format!("{}:{operation}:{}", self.run_id, "x".repeat(self.payload_bytes))
    }

    /// Whether the history keeps the attempts of operation `operation` of `kind`.
    pub(crate) fn sampled(&self, kind: Kind, operation: u64) -> bool {
        self.history_every != 0 && mixed(operation ^ kind.stream() ^ self.seed).is_multiple_of(self.history_every)
    }

    /// Check `value`, read from key `index`, as `Cluster.check_value()` does: it is no older than
    /// `required`, the key's newest acknowledged write when the read was first sent, it is that
    /// write's value if it has its version, and it is a value this run wrote to this key.
    pub(crate) fn check_value(
        &self,
        index: u64,
        value: &Value,
        required: Option<Acknowledgement>,
    ) -> Result<(), String> {
        let key = self.key(index);
        let (version, text) = match value {
            Value::Null => (0, None),
            _ => match (value["version"].as_u64(), value["value"].as_str()) {
                (Some(version), Some(text)) => (version, Some(text)),
                _ => return Err(format!("{key}: malformed application value")),
            },
        };
        if let Some(required) = required {
            if version < required.version {
                return Err(format!(
                    "{key}: read {version} behind acknowledged {}",
                    required.version
                ));
            }
            if version == required.version && text != Some(self.value(required.operation).as_str()) {
                return Err(format!("{key}: acknowledged version has another value"));
            }
        }
        let Some(text) = text else {
            return Ok(());
        };
        let mut parts = text.splitn(3, ':');
        let (Some(prefix), Some(operation), Some(payload)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(format!("{key}: malformed application value"));
        };
        let decimal = !operation.is_empty() && operation.bytes().all(|byte| byte.is_ascii_digit());
        let operation = operation.parse::<u64>().ok().filter(|_| decimal);
        let payload_intact = payload.len() == self.payload_bytes && payload.bytes().all(|byte| byte == b'x');
        let Some(operation) = operation.filter(|_| prefix == self.run_id && payload_intact) else {
            return Err(format!("{key}: corrupted application payload"));
        };
        if self.key_index(operation) != index {
            return Err(format!("{key}: value belongs to a different key"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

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
        assert_eq!(20, plan.key_index(5));
        assert_eq!("bench/r/20", plan.key(20));
        assert_eq!("r:5:xxx", plan.value(5));
        // What `Recorder.event()` keeps of operations 0 to 11, with seed 1 and history-every 3.
        let kept = |kind| (0..12).filter(|operation| plan.sampled(kind, *operation)).collect::<Vec<_>>();
        assert_eq!(vec![0, 1, 2, 3, 5, 9], kept(Kind::Write));
        assert_eq!(vec![2, 9, 11], kept(Kind::Read));

        let hot = Plan {
            hot_key_percent: 100,
            ..plan.clone()
        };
        assert_eq!(0, hot.key_index(5), "every key is hot");

        let none = Plan {
            history_every: 0,
            ..plan
        };
        assert!(!none.sampled(Kind::Write, 5));
    }

    #[test]
    fn a_read_value_must_be_no_older_than_its_floor_and_written_by_the_run() {
        let plan = plan();
        let index = plan.key_index(5);
        let value = json!({"version": 4, "value": plan.value(5)});
        let floor = |version, operation| Some(Acknowledgement { version, operation });

        assert_eq!(Ok(()), plan.check_value(index, &value, floor(4, 5)));
        assert_eq!(Ok(()), plan.check_value(index, &value, floor(3, 7)));
        assert_eq!(
            Ok(()),
            plan.check_value(index, &Value::Null, None),
            "a key not written yet"
        );

        let error = |value: &Value, required| plan.check_value(index, value, required).unwrap_err();
        assert_eq!("bench/r/20: read 4 behind acknowledged 6", error(&value, floor(6, 7)));
        assert_eq!(
            "bench/r/20: read 0 behind acknowledged 1",
            error(&Value::Null, floor(1, 5))
        );
        assert_eq!(
            "bench/r/20: acknowledged version has another value",
            error(&value, floor(4, 7))
        );
        assert_eq!(
            "bench/r/20: malformed application value",
            error(&json!({"version": 4}), None)
        );
        assert_eq!(
            "bench/r/20: malformed application value",
            error(&json!({"version": 4, "value": "r:5"}), None)
        );
        for corrupt in ["r:5:xx", "s:5:xxx", "r:+5:xxx", "r::xxx"] {
            let value = json!({"version": 4, "value": corrupt});
            assert_eq!(
                "bench/r/20: corrupted application payload",
                error(&value, None),
                "{corrupt}"
            );
        }
        let other = (0..).find(|operation| plan.key_index(*operation) != index).unwrap();
        let value = json!({"version": 4, "value": plan.value(other)});
        assert_eq!("bench/r/20: value belongs to a different key", error(&value, None));
    }
}
