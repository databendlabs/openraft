//! Compares the default `RaftLogReader::entries_stream()`, which reads the range in chunks as the
//! stream is polled, with one `try_get_log_entries()` call for the whole range, which the default
//! did before #2595.
//!
//! The log holds `LOGS` normal entries in memory, each with a `PAYLOAD`-byte string. A read clones
//! the entries of its range, as an in-memory store does. Each read takes `len` entries from the
//! middle of the log, with three consumers:
//!
//! - `first` takes the first entry and drops the stream: the wait before a consumer can start.
//! - `consume` drops each entry as it arrives, as a streaming consumer does.
//! - `collect` collects the stream into a `Vec`, as the state-machine worker does before it calls
//!   `apply()`.
//!
//! Before timing the reads, it prints the Rust heap allocations of one read, and how far the heap
//! grows during it, including the collected `Vec`. A reallocation counts as one allocation.
//!
//! Run: `cargo bench --features bench -p openraft --bench entries_stream`

use std::alloc::GlobalAlloc;
use std::alloc::Layout;
use std::alloc::System;
use std::fmt::Debug;
use std::hint::black_box;
use std::io;
use std::ops::Bound;
use std::ops::Range;
use std::ops::RangeBounds;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use criterion::BenchmarkId;
use criterion::Criterion;
use criterion::Throughput;
use futures_util::FutureExt;
use futures_util::Stream;
use futures_util::StreamExt;
use futures_util::future;
use futures_util::stream;
use openraft::OptionalSend;
use openraft::RaftLogReader;
use openraft::RaftTypeConfig;
use openraft::entry::RaftEntry;
use openraft::testing::log_id;

openraft::declare_raft_types!(TypeConfig: D = String, R = ());

type Entry = <TypeConfig as RaftTypeConfig>::Entry;
type Vote = <TypeConfig as RaftTypeConfig>::Vote;

/// Entries in the log.
const LOGS: u64 = 65_536;

/// Bytes of the string payload of each entry.
const PAYLOAD: usize = 256;

/// Entries of each read.
const LENGTHS: [u64; 4] = [1, 64, 4096, 65_536];

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static ALLOCATED_BYTES: AtomicUsize = AtomicUsize::new(0);
static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);

/// The system allocator, counting allocations and tracking the peak of the allocated bytes.
struct CountingAllocator;

impl CountingAllocator {
    fn record(size: usize) {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        let allocated = ALLOCATED_BYTES.fetch_add(size, Ordering::Relaxed) + size;
        PEAK_BYTES.fetch_max(allocated, Ordering::Relaxed);
    }
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            Self::record(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        ALLOCATED_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() {
            ALLOCATED_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
            Self::record(new_size);
        }
        new_ptr
    }
}

/// The Rust heap use of one call.
struct HeapUse {
    allocations: usize,
    peak_bytes: usize,
}

/// Runs `f` and returns what it allocated; the heap growth includes the value it returns.
fn heap_use<F, T>(f: F) -> (T, HeapUse)
where F: FnOnce() -> T {
    let allocations = ALLOCATIONS.load(Ordering::Relaxed);
    let allocated = ALLOCATED_BYTES.load(Ordering::Relaxed);
    PEAK_BYTES.store(allocated, Ordering::Relaxed);

    let output = f();

    let heap_use = HeapUse {
        allocations: ALLOCATIONS.load(Ordering::Relaxed) - allocations,
        peak_bytes: PEAK_BYTES.load(Ordering::Relaxed) - allocated,
    };
    (output, heap_use)
}

/// An in-memory log of the entries `1..=LOGS`, which keeps the default `entries_stream()`.
#[derive(Clone)]
struct MemLog {
    entries: Arc<Vec<Entry>>,
}

impl MemLog {
    fn new() -> Self {
        let payload = "x".repeat(PAYLOAD);
        let entries = (1..=LOGS).map(|index| Entry::new_normal(log_id::<TypeConfig>(1, 1, index), payload.clone()));
        Self {
            entries: Arc::new(entries.collect()),
        }
    }
}

impl RaftLogReader<TypeConfig> for MemLog {
    async fn try_get_log_entries<RB>(&mut self, range: RB) -> Result<Vec<Entry>, io::Error>
    where RB: RangeBounds<u64> + Clone + Debug + OptionalSend {
        let start = match range.start_bound() {
            Bound::Included(x) => *x,
            Bound::Excluded(x) => x.saturating_add(1),
            Bound::Unbounded => 0,
        };
        let end = match range.end_bound() {
            Bound::Included(x) => x.saturating_add(1),
            Bound::Excluded(x) => *x,
            Bound::Unbounded => u64::MAX,
        };
        let start = start.clamp(1, LOGS + 1) as usize - 1;
        let end = (end.clamp(1, LOGS + 1) as usize - 1).max(start);
        Ok(self.entries[start..end].to_vec())
    }

    async fn read_vote(&mut self) -> Result<Option<Vote>, io::Error> {
        Ok(None)
    }
}

/// [`MemLog`] with the `entries_stream()` of before #2595: one `try_get_log_entries()` call for
/// the whole range, streamed from a boxed stream.
#[derive(Clone)]
struct WholeRange(MemLog);

impl RaftLogReader<TypeConfig> for WholeRange {
    async fn entries_stream<RB>(&mut self, range: RB) -> impl Stream<Item = Result<Entry, io::Error>> + OptionalSend
    where RB: RangeBounds<u64> + Clone + Debug + OptionalSend {
        type Boxed = std::pin::Pin<Box<dyn Stream<Item = Result<Entry, io::Error>> + Send>>;

        match self.0.try_get_log_entries(range).await {
            Ok(entries) => Box::pin(stream::iter(entries.into_iter().map(Ok))) as Boxed,
            Err(err) => Box::pin(stream::iter([Err(err)])),
        }
    }

    async fn try_get_log_entries<RB>(&mut self, range: RB) -> Result<Vec<Entry>, io::Error>
    where RB: RangeBounds<u64> + Clone + Debug + OptionalSend {
        self.0.try_get_log_entries(range).await
    }

    async fn read_vote(&mut self) -> Result<Option<Vote>, io::Error> {
        self.0.read_vote().await
    }
}

/// `len` entries from the middle of the log.
fn range(len: u64) -> Range<u64> {
    let start = (LOGS - len) / 2 + 1;
    start..start + len
}

/// Reads the first of `len` entries and drops the stream.
fn first<R>(reader: &mut R, len: u64) -> Entry
where R: RaftLogReader<TypeConfig> {
    let read = async {
        let stream = reader.entries_stream(range(len)).await;
        let mut stream = std::pin::pin!(stream);
        stream.next().await.unwrap().unwrap()
    };
    read.now_or_never().expect("an in-memory read completes without waiting")
}

/// Reads `len` entries and drops each as it arrives; returns the count.
fn consume<R>(reader: &mut R, len: u64) -> usize
where R: RaftLogReader<TypeConfig> {
    let read = async {
        let stream = reader.entries_stream(range(len)).await;
        stream
            .fold(0, |count, entry| {
                black_box(entry.unwrap());
                future::ready(count + 1)
            })
            .await
    };
    read.now_or_never().expect("an in-memory read completes without waiting")
}

/// Reads `len` entries into a `Vec`, as the state-machine worker does.
fn collect<R>(reader: &mut R, len: u64) -> Vec<Result<Entry, io::Error>>
where R: RaftLogReader<TypeConfig> {
    let read = async { reader.entries_stream(range(len)).await.collect().await };
    read.now_or_never().expect("an in-memory read completes without waiting")
}

/// Prints the heap use of one read of each case, as a Markdown table.
fn print_heap_use(log: &MemLog) {
    println!("Rust heap use of one read:\n");
    println!(
        "| consumer | entries | whole allocations | chunked allocations | whole peak bytes | chunked peak bytes |"
    );
    println!("| :-- | --: | --: | --: | --: | --: |");

    let mut whole = WholeRange(log.clone());
    let mut chunked = log.clone();
    for len in LENGTHS {
        // Read once first, so that one-time allocations are not counted.
        consume(&mut whole, len);
        consume(&mut chunked, len);

        let (_, w) = heap_use(|| first(&mut whole, len));
        let (_, c) = heap_use(|| first(&mut chunked, len));
        print_row("first", len, &w, &c);

        let (_, w) = heap_use(|| consume(&mut whole, len));
        let (_, c) = heap_use(|| consume(&mut chunked, len));
        print_row("consume", len, &w, &c);

        let (_, w) = heap_use(|| collect(&mut whole, len));
        let (_, c) = heap_use(|| collect(&mut chunked, len));
        print_row("collect", len, &w, &c);
    }
    println!();
}

fn print_row(consumer: &str, len: u64, whole: &HeapUse, chunked: &HeapUse) {
    println!(
        "| {} | {} | {} | {} | {} | {} |",
        consumer, len, whole.allocations, chunked.allocations, whole.peak_bytes, chunked.peak_bytes
    );
}

fn bench_reads(c: &mut Criterion, log: &MemLog) {
    let mut group = c.benchmark_group("first");
    for len in LENGTHS {
        group.bench_with_input(BenchmarkId::new("whole", len), &len, |b, &len| {
            let mut reader = WholeRange(log.clone());
            b.iter(|| first(&mut reader, len));
        });
        group.bench_with_input(BenchmarkId::new("chunked", len), &len, |b, &len| {
            let mut reader = log.clone();
            b.iter(|| first(&mut reader, len));
        });
    }
    group.finish();

    let mut group = c.benchmark_group("consume");
    for len in LENGTHS {
        group.throughput(Throughput::Elements(len));
        group.bench_with_input(BenchmarkId::new("whole", len), &len, |b, &len| {
            let mut reader = WholeRange(log.clone());
            b.iter(|| consume(&mut reader, len));
        });
        group.bench_with_input(BenchmarkId::new("chunked", len), &len, |b, &len| {
            let mut reader = log.clone();
            b.iter(|| consume(&mut reader, len));
        });
    }
    group.finish();

    let mut group = c.benchmark_group("collect");
    for len in LENGTHS {
        group.throughput(Throughput::Elements(len));
        group.bench_with_input(BenchmarkId::new("whole", len), &len, |b, &len| {
            let mut reader = WholeRange(log.clone());
            b.iter(|| collect(&mut reader, len));
        });
        group.bench_with_input(BenchmarkId::new("chunked", len), &len, |b, &len| {
            let mut reader = log.clone();
            b.iter(|| collect(&mut reader, len));
        });
    }
    group.finish();
}

fn main() {
    let log = MemLog::new();

    print_heap_use(&log);

    let mut c = Criterion::default().configure_from_args();
    bench_reads(&mut c, &log);
    c.final_summary();
}
