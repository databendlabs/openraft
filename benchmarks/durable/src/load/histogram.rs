//! `process_profile.py`'s latency histogram, recorded here and reported there.

use serde::Serialize;

/// Powers of two with 16 sub-buckets each, as many as the Python driver's; a `u64` fills 976 of
/// them.
const BUCKETS: usize = 1025;

/// A histogram of nanoseconds with 16 sub-buckets per power of two, bucket for bucket the one of
/// `process_profile.py`, which computes the percentiles from these counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Histogram {
    buckets: Vec<u64>,
    count: u64,
    total: u64,
}

impl Default for Histogram {
    fn default() -> Self {
        Self {
            buckets: vec![0; BUCKETS],
            count: 0,
            total: 0,
        }
    }
}

impl Histogram {
    pub(crate) fn record(&mut self, nanoseconds: u64) {
        self.buckets[index(nanoseconds)] += 1;
        self.count += 1;
        self.total += nanoseconds;
    }

    pub(crate) fn merge(&mut self, other: &Self) {
        for (mine, theirs) in self.buckets.iter_mut().zip(&other.buckets) {
            *mine += theirs;
        }
        self.count += other.count;
        self.total += other.total;
    }

    #[cfg(test)]
    pub(crate) fn count_for_test(&self) -> u64 {
        self.count
    }
}

/// The bucket of `value`: its top five bits within its power of two.
fn index(value: u64) -> usize {
    let bits = u64::BITS - value.leading_zeros();
    let exponent = bits.saturating_sub(5);
    let index = u64::from(exponent) * 16 + (value >> exponent);
    index.min(BUCKETS as u64 - 1) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_fall_into_the_python_driver_s_buckets() {
        // `Histogram.record()` of `process_profile.py` puts each value into this bucket.
        let want = [
            (0, 0),
            (1, 1),
            (31, 31),
            (32, 32),
            (33, 32),
            (1000, 111),
            (123456789, 381),
            (u64::MAX, 975),
        ];
        for (value, bucket) in want {
            assert_eq!(bucket, index(value), "bucket of {value}");
        }
    }

    #[test]
    fn merged_histograms_add_up() {
        let mut first = Histogram::default();
        first.record(5);
        let mut second = Histogram::default();
        second.record(5);
        second.record(1000);
        first.merge(&second);

        assert_eq!(3, first.count);
        assert_eq!(1010, first.total);
        assert_eq!(2, first.buckets[5]);
        assert_eq!(1, first.buckets[111]);
    }
}
