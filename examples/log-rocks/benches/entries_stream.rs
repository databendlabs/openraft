//! Compares `RocksLogStore::entries_stream()` with the default `RaftLogReader::entries_stream()`,
//! which reads the range with `try_get_log_entries()` in chunks of up to 1,024 entries.
//!
//! The log holds `LOGS` normal entries with a `PAYLOAD`-byte string each. They stay in the RocksDB
//! memtable, where the state machine reads recently committed entries from. Each read takes `len`
//! entries from the middle of the log, with two consumers:
//!
//! - `consume` drops each entry as it arrives, as a streaming consumer does.
//! - `collect` collects the stream into a `Vec`, as the state-machine worker does before it calls
//!   `apply()`.
//!
//! Before timing the reads, it prints the Rust heap allocations of one read, and how far the heap
//! grows during it, including the collected `Vec`. A reallocation counts as one allocation. RocksDB
//! allocates through C++, which these numbers do not include.
//!
//! Run: `cargo bench --manifest-path examples/log-rocks/Cargo.toml --bench entries_stream`

use std::alloc::GlobalAlloc;
use std::alloc::Layout;
use std::alloc::System;
use std::fmt::Debug;
use std::hint::black_box;
use std::io;
use std::ops::Range;
use std::ops::RangeBounds;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use criterion::BenchmarkId;
use criterion::Criterion;
use criterion::Throughput;
use futures_util::FutureExt;
use futures_util::StreamExt;
use futures_util::future;
use log_rocks::RocksLogStore;
use openraft::OptionalSend;
use openraft::RaftLogReader;
use openraft::alias::EntryOf;
use openraft::alias::VoteOf;
use openraft::entry::RaftEntry;
use openraft::storage::IOFlushed;
use openraft::storage::RaftLogStorage;
use openraft::testing::log_id;
use openraft::type_config::TypeConfigExt;
use tempfile::TempDir;

openraft::declare_raft_types!(TypeConfig: D = String, R = ());

/// Entries in the log.
const LOGS: u64 = 16_384;

/// Bytes of the string payload of each entry.
const PAYLOAD: usize = 256;

/// Entries of each read.
const LENGTHS: [u64; 3] = [1, 64, 4096];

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

/// Reads through the store's `try_get_log_entries()`, and keeps the default `entries_stream()`.
#[derive(Clone)]
struct DefaultStream(RocksLogStore<TypeConfig>);

impl RaftLogReader<TypeConfig> for DefaultStream {
    async fn try_get_log_entries<RB>(&mut self, range: RB) -> Result<Vec<EntryOf<TypeConfig>>, io::Error>
    where RB: RangeBounds<u64> + Clone + Debug + OptionalSend {
        self.0.try_get_log_entries(range).await
    }

    async fn read_vote(&mut self) -> Result<Option<VoteOf<TypeConfig>>, io::Error> {
        self.0.read_vote().await
    }
}

/// `len` entries from the middle of the log.
fn range(len: u64) -> Range<u64> {
    let start = (LOGS - len) / 2 + 1;
    start..start + len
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
    read.now_or_never().expect("a RocksDB read completes without waiting")
}

/// Reads `len` entries into a `Vec`, as the state-machine worker does.
fn collect<R>(reader: &mut R, len: u64) -> Vec<Result<EntryOf<TypeConfig>, io::Error>>
where R: RaftLogReader<TypeConfig> {
    let read = async { reader.entries_stream(range(len)).await.collect().await };
    read.now_or_never().expect("a RocksDB read completes without waiting")
}

/// Opens a store in `dir` and appends `LOGS` entries to it.
fn open_store(dir: &TempDir) -> RocksLogStore<TypeConfig> {
    TypeConfig::run(async {
        let mut store = RocksLogStore::<TypeConfig>::open(dir.path()).unwrap();
        let payload = "x".repeat(PAYLOAD);
        let entries = (1..=LOGS).map(|index| {
            let log_id = log_id::<TypeConfig>(1, 1, index);
            EntryOf::<TypeConfig>::new_normal(log_id, payload.clone())
        });

        let (tx, rx) = TypeConfig::oneshot();
        store.append(entries, IOFlushed::signal(tx)).await.unwrap();
        rx.await.unwrap().unwrap();
        store
    })
}

/// Prints the heap use of one read of each case, as a Markdown table.
fn print_heap_use(store: &RocksLogStore<TypeConfig>) {
    println!("Rust heap use of one read:\n");
    println!(
        "| consumer | entries | default allocations | rocks allocations | default peak bytes | rocks peak bytes |"
    );
    println!("| :-- | --: | --: | --: | --: | --: |");

    let mut default_reader = DefaultStream(store.clone());
    let mut rocks_reader = store.clone();
    for len in LENGTHS {
        // Read once first, so that one-time allocations are not counted.
        consume(&mut default_reader, len);
        consume(&mut rocks_reader, len);

        let (_, default) = heap_use(|| consume(&mut default_reader, len));
        let (_, rocks) = heap_use(|| consume(&mut rocks_reader, len));
        print_row("consume", len, &default, &rocks);

        let (_, default) = heap_use(|| collect(&mut default_reader, len));
        let (_, rocks) = heap_use(|| collect(&mut rocks_reader, len));
        print_row("collect", len, &default, &rocks);
    }
    println!();
}

fn print_row(consumer: &str, len: u64, default: &HeapUse, rocks: &HeapUse) {
    println!(
        "| {} | {} | {} | {} | {} | {} |",
        consumer, len, default.allocations, rocks.allocations, default.peak_bytes, rocks.peak_bytes
    );
}

fn bench_reads(c: &mut Criterion, store: &RocksLogStore<TypeConfig>) {
    let mut group = c.benchmark_group("consume");
    for len in LENGTHS {
        group.throughput(Throughput::Elements(len));
        group.bench_with_input(BenchmarkId::new("default", len), &len, |b, &len| {
            let mut reader = DefaultStream(store.clone());
            b.iter(|| consume(&mut reader, len));
        });
        group.bench_with_input(BenchmarkId::new("rocks", len), &len, |b, &len| {
            let mut reader = store.clone();
            b.iter(|| consume(&mut reader, len));
        });
    }
    group.finish();

    let mut group = c.benchmark_group("collect");
    for len in LENGTHS {
        group.throughput(Throughput::Elements(len));
        group.bench_with_input(BenchmarkId::new("default", len), &len, |b, &len| {
            let mut reader = DefaultStream(store.clone());
            b.iter(|| collect(&mut reader, len));
        });
        group.bench_with_input(BenchmarkId::new("rocks", len), &len, |b, &len| {
            let mut reader = store.clone();
            b.iter(|| collect(&mut reader, len));
        });
    }
    group.finish();
}

fn main() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir);

    print_heap_use(&store);

    let mut c = Criterion::default().configure_from_args();
    bench_reads(&mut c, &store);
    c.final_summary();
}
