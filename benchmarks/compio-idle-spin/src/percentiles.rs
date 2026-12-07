//! Latency percentiles of a set of samples.

/// Percentiles in µs of samples taken in ns.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Percentiles {
    pub n: usize,
    pub p50_us: f64,
    pub p90_us: f64,
    pub p99_us: f64,
    pub p999_us: f64,
    pub max_us: f64,
    pub mean_us: f64,
}

impl Percentiles {
    /// The percentiles of `samples_ns`, which this sorts. Every field is 0 when there is no sample.
    pub fn of(samples_ns: &mut [u64]) -> Self {
        samples_ns.sort_unstable();
        let n = samples_ns.len();
        let at = |q: f64| {
            if n == 0 {
                return 0.0;
            }
            // The nearest-rank percentile: the smallest sample with at least `q` of them at or
            // below it.
            let rank = ((q * n as f64).ceil() as usize).clamp(1, n);
            samples_ns[rank - 1] as f64 / 1000.0
        };
        let mean_us = if n == 0 {
            0.0
        } else {
            samples_ns.iter().sum::<u64>() as f64 / n as f64 / 1000.0
        };
        Percentiles {
            n,
            p50_us: at(0.50),
            p90_us: at(0.90),
            p99_us: at(0.99),
            p999_us: at(0.999),
            max_us: at(1.0),
            mean_us,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Percentiles;

    #[test]
    fn nearest_rank_percentiles_in_us() {
        let mut samples: Vec<u64> = (1..=1000).rev().map(|i| i * 1000).collect();
        let p = Percentiles::of(&mut samples);
        assert_eq!(p.n, 1000);
        assert_eq!(p.p50_us, 500.0);
        assert_eq!(p.p90_us, 900.0);
        assert_eq!(p.p99_us, 990.0);
        assert_eq!(p.p999_us, 999.0);
        assert_eq!(p.max_us, 1000.0);
        assert_eq!(p.mean_us, 500.5);
    }

    #[test]
    fn no_samples_give_zeros() {
        let p = Percentiles::of(&mut []);
        assert_eq!(p.n, 0);
        assert_eq!(p.max_us, 0.0);
        assert_eq!(p.mean_us, 0.0);
    }
}
