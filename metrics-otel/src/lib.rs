//! OpenTelemetry metrics integration for Openraft.
//!
//! This crate provides an implementation of the [`MetricsRecorder`] trait
//! from openraft, allowing applications to export Raft metrics to any
//! OTEL-compatible backend (Prometheus, Jaeger, OTLP, etc.).
//!
//! # Usage
//!
//! 1. Add this crate to your `Cargo.toml`. This crate uses the 0.30 release line of
//!    `opentelemetry`, so the SDK must come from that line too: a meter provider set through
//!    another line's global API does not reach the recorder.
//!   ```toml
//!   [dependencies]
//!   openraft = "0.10"
//!   openraft-metrics-otel = "0.10"
//!   opentelemetry = "0.30"
//!   opentelemetry_sdk = "0.30"  # For configuring exporters
//!   ```
//!
//! 2. Set the global meter provider before you create the recorder, because [`Instruments::new()`]
//!    takes its instruments from the provider that is global at that moment. `exporter` is a push
//!    exporter, such as the one from `opentelemetry-otlp` or `opentelemetry-stdout`. Keep the
//!    returned provider, and call its `shutdown()` before the application exits, so that it exports
//!    the last measurements:
//!   ```rust
//!   use opentelemetry_sdk::metrics::PeriodicReader;
//!   use opentelemetry_sdk::metrics::SdkMeterProvider;
//!   use opentelemetry_sdk::metrics::exporter::PushMetricExporter;
//!
//!   fn init_meter_provider<E>(exporter: E) -> SdkMeterProvider
//!   where E: PushMetricExporter {
//!       let reader = PeriodicReader::builder(exporter).build();
//!       let provider = SdkMeterProvider::builder().with_reader(reader).build();
//!       opentelemetry::global::set_meter_provider(provider.clone());
//!       provider
//!   }
//!   ```
//!
//! 3. Install the recorder in your Raft instance:
//!   ```rust
//!   use std::sync::Arc;
//!
//!   use openraft::Raft;
//!   use openraft::RaftTypeConfig;
//!   use openraft::errors::Fatal;
//!   use openraft::storage::RaftStateMachine;
//!   use openraft_metrics_otel::Instruments;
//!
//!   async fn install_recorder<C, SM>(raft: &Raft<C, SM>) -> Result<(), Fatal<C>>
//!   where
//!       C: RaftTypeConfig,
//!       SM: RaftStateMachine<C>,
//!   {
//!       raft.set_metrics_recorder(Some(Arc::new(Instruments::new()))).await
//!   }
//!   ```
//!
//! # Metrics
//!
//! The following metrics are exported:
//!
//! ## Histograms
//! - `openraft.log.apply.batch_size` - Distribution of log entry counts per successful
//!   [`RaftStateMachine::apply()`] call. The state-machine worker merges queued Apply commands, so
//!   one sample may cover several commands.
//! - `openraft.storage.append.batch_size` - Distribution of log entry counts when appending
//! - `openraft.write.batch_size` - Distribution of client write entries merged together
//!
//! ## Gauges
//!
//! - `openraft.term.current` - Current Raft term
//! - `openraft.log.index.last` - Index of last log entry
//! - `openraft.log.index.committed` - Index of last committed log entry
//! - `openraft.log.index.applied` - Index of last applied log entry
//! - `openraft.snapshot.index` - Index of last snapshot
//! - `openraft.log.index.purged` - Index of last purged log entry
//! - `openraft.server.state` - Server state (0=Learner, 1=Follower, 2=Candidate, 3=Leader,
//!   4=Shutdown)
//!
//! ## Counters
//!
//! - `openraft.operation.vote.total` - Vote requests this node receives. Pre-Vote requests and the
//!   vote requests this node sends are not counted.
//! - `openraft.operation.heartbeat.total` - Heartbeat broadcasts this node starts as leader, when
//!   the heartbeat timer finds one due or on a [`Trigger::heartbeat()`] call. One broadcast counts
//!   once, however many followers it reaches. Heartbeats that a linearizable read sends are not
//!   counted.
//! - `openraft.operation.append.total` - AppendEntries requests this node receives
//!
//! [`MetricsRecorder`]: openraft::metrics::MetricsRecorder
//! [`RaftStateMachine::apply()`]: openraft::storage::RaftStateMachine::apply
//! [`Trigger::heartbeat()`]: openraft::raft::trigger::Trigger::heartbeat

use openraft::metrics::MetricsRecorder;
use opentelemetry::global;
use opentelemetry::metrics::Counter;
use opentelemetry::metrics::Gauge;
use opentelemetry::metrics::Histogram;
use opentelemetry::metrics::Meter;

const METER_NAME: &str = "openraft";

/// OpenTelemetry instruments for recording Raft metrics.
///
/// This struct holds references to all OTEL instruments used by openraft.
/// It implements the [`MetricsRecorder`] trait for inline metrics recording
/// during Raft operations.
///
/// # Example
///
/// ```rust,ignore
/// use std::sync::Arc;
/// use openraft_metrics_otel::Instruments;
///
/// let recorder = Arc::new(Instruments::new());
/// raft.set_metrics_recorder(Some(recorder)).await?;
/// ```
///
/// [`MetricsRecorder`]: openraft::metrics::MetricsRecorder
#[derive(Debug, Clone)]
pub struct Instruments {
    #[allow(dead_code)]
    meter: Meter,

    // Histograms for performance metrics
    apply_batch_size: Histogram<u64>,
    storage_append_batch_size: Histogram<u64>,
    write_batch_size: Histogram<u64>,

    // Gauges for runtime state
    current_term: Gauge<u64>,
    last_log_index: Gauge<u64>,
    committed_index: Gauge<u64>,
    applied_index: Gauge<u64>,
    snapshot_index: Gauge<u64>,
    purged_index: Gauge<u64>,
    server_state: Gauge<u64>,

    // Counters for operations
    vote_total: Counter<u64>,
    heartbeat_total: Counter<u64>,
    append_total: Counter<u64>,
}

impl Instruments {
    /// Creates a new set of OpenTelemetry instruments.
    ///
    /// This uses the global meter provider configured by the application.
    /// Make sure to configure the OpenTelemetry SDK before calling this.
    pub fn new() -> Self {
        Self::with_meter(global::meter(METER_NAME))
    }

    /// Creates the instruments on `meter`.
    fn with_meter(meter: Meter) -> Self {
        let apply_batch_size = meter
            .u64_histogram("openraft.log.apply.batch_size")
            .with_description("Distribution of log entry counts per successful state machine apply() call")
            .build();

        let storage_append_batch_size = meter
            .u64_histogram("openraft.storage.append.batch_size")
            .with_description("Distribution of log entry counts when appending to storage")
            .build();

        let write_batch_size = meter
            .u64_histogram("openraft.write.batch_size")
            .with_description("Distribution of client write entries merged together")
            .build();

        let current_term = meter.u64_gauge("openraft.term.current").with_description("Current Raft term").build();

        let last_log_index =
            meter.u64_gauge("openraft.log.index.last").with_description("Index of last log entry").build();

        let committed_index = meter
            .u64_gauge("openraft.log.index.committed")
            .with_description("Index of last committed log entry")
            .build();

        let applied_index = meter
            .u64_gauge("openraft.log.index.applied")
            .with_description("Index of last applied log entry")
            .build();

        let snapshot_index =
            meter.u64_gauge("openraft.snapshot.index").with_description("Index of last snapshot").build();

        let purged_index = meter
            .u64_gauge("openraft.log.index.purged")
            .with_description("Index of last purged log entry")
            .build();

        let server_state = meter
            .u64_gauge("openraft.server.state")
            .with_description("Server state (0=Learner, 1=Follower, 2=Candidate, 3=Leader, 4=Shutdown)")
            .build();

        let vote_total = meter
            .u64_counter("openraft.operation.vote.total")
            .with_description("Total vote requests received, excluding Pre-Vote requests")
            .build();

        let heartbeat_total = meter
            .u64_counter("openraft.operation.heartbeat.total")
            .with_description("Total leader heartbeat broadcasts, one per broadcast rather than per follower")
            .build();

        let append_total = meter
            .u64_counter("openraft.operation.append.total")
            .with_description("Total AppendEntries requests received")
            .build();

        Self {
            meter,
            apply_batch_size,
            storage_append_batch_size,
            write_batch_size,
            current_term,
            last_log_index,
            committed_index,
            applied_index,
            snapshot_index,
            purged_index,
            server_state,
            vote_total,
            heartbeat_total,
            append_total,
        }
    }
}

impl Default for Instruments {
    fn default() -> Self {
        Self::new()
    }
}

/// Implements the MetricsRecorder trait for inline metrics recording.
///
/// This allows Instruments to be installed in RaftCore for automatic
/// metrics collection during Raft operations.
impl MetricsRecorder for Instruments {
    fn record_apply_batch(&self, entry_count: u64) {
        self.apply_batch_size.record(entry_count, &[]);
    }

    fn record_append_batch(&self, entry_count: u64) {
        self.storage_append_batch_size.record(entry_count, &[]);
    }

    fn record_write_batch(&self, entry_count: u64) {
        self.write_batch_size.record(entry_count, &[]);
    }

    fn set_current_term(&self, term: u64) {
        self.current_term.record(term, &[]);
    }

    fn set_last_log_index(&self, index: u64) {
        self.last_log_index.record(index, &[]);
    }

    fn set_committed_index(&self, index: u64) {
        self.committed_index.record(index, &[]);
    }

    fn set_applied_index(&self, index: u64) {
        self.applied_index.record(index, &[]);
    }

    fn set_snapshot_index(&self, index: u64) {
        self.snapshot_index.record(index, &[]);
    }

    fn set_purged_index(&self, index: u64) {
        self.purged_index.record(index, &[]);
    }

    fn set_server_state(&self, state: u8) {
        self.server_state.record(state as u64, &[]);
    }

    fn increment_vote(&self) {
        self.vote_total.add(1, &[]);
    }

    fn increment_heartbeat(&self) {
        self.heartbeat_total.add(1, &[]);
    }

    fn increment_append(&self) {
        self.append_total.add(1, &[]);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::time::Duration;

    use opentelemetry::metrics::MeterProvider;
    use opentelemetry_sdk::error::OTelSdkResult;
    use opentelemetry_sdk::metrics::PeriodicReader;
    use opentelemetry_sdk::metrics::SdkMeterProvider;
    use opentelemetry_sdk::metrics::Temporality;
    use opentelemetry_sdk::metrics::data::AggregatedMetrics;
    use opentelemetry_sdk::metrics::data::MetricData;
    use opentelemetry_sdk::metrics::data::ResourceMetrics;
    use opentelemetry_sdk::metrics::exporter::PushMetricExporter;

    use super::*;

    /// One data point of a collected metric, by the kind of instrument that produced it.
    #[derive(Debug, PartialEq, Eq)]
    enum Point {
        /// The sample count and the sum of a histogram.
        Histogram { count: u64, sum: u64 },
        /// The last value of a gauge.
        Gauge(u64),
        /// The value of a monotonic sum, which a counter produces.
        Counter(u64),
        /// Data of any other kind or value type, in `Debug` form.
        Other(String),
    }

    /// An exporter that keeps the data points of its latest export, by metric name.
    #[derive(Debug, Clone, Default)]
    struct Collector {
        points: Arc<Mutex<BTreeMap<String, Vec<Point>>>>,
    }

    impl Collector {
        /// Exports the measurements of `provider` and returns their data points.
        fn collect(&self, provider: &SdkMeterProvider) -> BTreeMap<String, Vec<Point>> {
            provider.force_flush().unwrap();
            std::mem::take(&mut *self.points.lock().unwrap())
        }
    }

    impl PushMetricExporter for Collector {
        fn export(&self, metrics: &ResourceMetrics) -> impl Future<Output = OTelSdkResult> + Send {
            let mut points = BTreeMap::new();
            for metric in metrics.scope_metrics().flat_map(|scope| scope.metrics()) {
                let collected = match metric.data() {
                    AggregatedMetrics::U64(MetricData::Histogram(h)) => h
                        .data_points()
                        .map(|p| Point::Histogram {
                            count: p.count(),
                            sum: p.sum(),
                        })
                        .collect(),
                    AggregatedMetrics::U64(MetricData::Gauge(g)) => {
                        g.data_points().map(|p| Point::Gauge(p.value())).collect()
                    }
                    AggregatedMetrics::U64(MetricData::Sum(s)) if s.is_monotonic() => {
                        s.data_points().map(|p| Point::Counter(p.value())).collect()
                    }
                    other => vec![Point::Other(format!("{other:?}"))],
                };
                points.insert(metric.name().to_string(), collected);
            }
            *self.points.lock().unwrap() = points;
            std::future::ready(Ok(()))
        }

        fn force_flush(&self) -> OTelSdkResult {
            Ok(())
        }

        fn shutdown_with_timeout(&self, _timeout: Duration) -> OTelSdkResult {
            Ok(())
        }

        fn temporality(&self) -> Temporality {
            Temporality::Cumulative
        }
    }

    /// Each callback records to its own instrument. Every instrument gets a value that no other one
    /// gets, so a crossed or missing update changes the collected points.
    #[test]
    fn test_callbacks_record_to_their_instruments() {
        let collector = Collector::default();
        let reader = PeriodicReader::builder(collector.clone()).build();
        let provider = SdkMeterProvider::builder().with_reader(reader).build();
        let instruments = Instruments::with_meter(provider.meter(METER_NAME));

        instruments.record_apply_batch(10);
        instruments.record_apply_batch(6);
        instruments.record_append_batch(5);
        instruments.record_write_batch(3);

        instruments.set_current_term(42);
        instruments.set_last_log_index(100);
        instruments.set_committed_index(99);
        instruments.set_applied_index(98);
        instruments.set_snapshot_index(50);
        instruments.set_purged_index(25);
        instruments.set_server_state(3);

        instruments.increment_vote();
        for _ in 0..2 {
            instruments.increment_heartbeat();
        }
        for _ in 0..3 {
            instruments.increment_append();
        }

        let want: BTreeMap<String, Vec<Point>> = [
            ("openraft.log.apply.batch_size", Point::Histogram { count: 2, sum: 16 }),
            ("openraft.storage.append.batch_size", Point::Histogram {
                count: 1,
                sum: 5,
            }),
            ("openraft.write.batch_size", Point::Histogram { count: 1, sum: 3 }),
            ("openraft.term.current", Point::Gauge(42)),
            ("openraft.log.index.last", Point::Gauge(100)),
            ("openraft.log.index.committed", Point::Gauge(99)),
            ("openraft.log.index.applied", Point::Gauge(98)),
            ("openraft.snapshot.index", Point::Gauge(50)),
            ("openraft.log.index.purged", Point::Gauge(25)),
            ("openraft.server.state", Point::Gauge(3)),
            ("openraft.operation.vote.total", Point::Counter(1)),
            ("openraft.operation.heartbeat.total", Point::Counter(2)),
            ("openraft.operation.append.total", Point::Counter(3)),
        ]
        .into_iter()
        .map(|(name, point)| (name.to_string(), vec![point]))
        .collect();
        assert_eq!(want, collector.collect(&provider));
    }

    /// A clone records to the same instruments as the original.
    #[test]
    fn test_clone_records_to_the_same_instruments() {
        let collector = Collector::default();
        let reader = PeriodicReader::builder(collector.clone()).build();
        let provider = SdkMeterProvider::builder().with_reader(reader).build();
        let instruments = Instruments::with_meter(provider.meter(METER_NAME));
        let cloned = instruments.clone();

        instruments.record_apply_batch(10);
        cloned.record_apply_batch(4);
        instruments.set_current_term(5);
        cloned.set_current_term(7);
        instruments.increment_vote();
        cloned.increment_vote();

        let want: BTreeMap<String, Vec<Point>> = [
            ("openraft.log.apply.batch_size", Point::Histogram { count: 2, sum: 14 }),
            ("openraft.term.current", Point::Gauge(7)),
            ("openraft.operation.vote.total", Point::Counter(2)),
        ]
        .into_iter()
        .map(|(name, point)| (name.to_string(), vec![point]))
        .collect();
        assert_eq!(want, collector.collect(&provider));
    }

    #[test]
    fn test_instruments_default() {
        let instruments = Instruments::default();
        instruments.record_apply_batch(1);
    }
}
