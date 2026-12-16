"""Instrument copies of chunked-wal 0.2.5 and raft-log 0.4.8, and log-wal in an openraft worktree,
to print the time of each step of closing a WAL chunk and of slow flush batches (#2732).

    instrument_stall.py REGISTRY_SRC PATCHED_DIR OPENRAFT_WORKTREE

Every line starts with `ORB ` and goes to the node's stderr, its process.log, with the wall clock
in ns. Only the host's build uses this; nothing of it is committed.
"""
import shutil
import sys
from pathlib import Path

registry, patched, worktree = (Path(a) for a in sys.argv[1:4])
cw = patched / "chunked-wal"
rl = patched / "raft-log"
for name, dst in (("chunked-wal-0.2.5", cw), ("raft-log-0.4.8", rl)):
    if dst.exists():
        shutil.rmtree(dst)
    shutil.copytree(registry / name, dst)


def edit(path, old, new, count=1):
    s = path.read_text()
    assert s.count(old) == count, (path, old[:80], s.count(old))
    path.write_text(s.replace(old, new))


WALL = '''
#[doc(hidden)]
pub fn orb_wall_ns() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
}
'''
lib = cw / "src/lib.rs"
lib.write_text(lib.read_text() + WALL)

# The steps of closing a full chunk, as times since its start.
f = cw / "src/wal/chunked_wal.rs"
edit(f, '''        self.send_pending(true, None)?;

        let config = self.config.clone();''', '''        let orb_t0 = std::time::Instant::now();
        let orb_records = self.open.chunk.records_count();
        let orb_size = self.open.chunk.chunk_size();
        self.send_pending(true, None)?;
        let orb_sent = orb_t0.elapsed();

        let config = self.config.clone();''')
edit(f, '''        let checkpoint = Arc::new(checkpoint);

        let new_open = {''', '''        let checkpoint = Arc::new(checkpoint);
        let orb_checkpoint = orb_t0.elapsed();

        let new_open = {''')
edit(f, '''        self.send_request(WorkerRequest::AppendFile(FileEntry::new(''', '''        let orb_created = orb_t0.elapsed();
        self.send_request(WorkerRequest::AppendFile(FileEntry::new(''')
edit(f, '''        let old_open = std::mem::replace(&mut self.open, new_open);
''', '''        let orb_appended_file = orb_t0.elapsed();
        let old_open = std::mem::replace(&mut self.open, new_open);
''')
edit(f, '''        self.send_pending(false, None)?;

        let chunk = old_open.chunk;''', '''        self.send_pending(false, None)?;
        let orb_checkpoint_record = orb_t0.elapsed();

        let chunk = old_open.chunk;''')
edit(f, '''        self.closed.insert(closed_id, closed);
        Ok(Some(checkpoint.as_ref().clone()))''', '''        self.closed.insert(closed_id, closed);
        let orb_done = orb_t0.elapsed();
        eprintln!(
            "ORB close_chunk wall_ns={} records={} bytes={} us_since_start: sync_sent={} checkpoint={} created={} append_file_sent={} checkpoint_record={} done={}",
            crate::orb_wall_ns(),
            orb_records,
            orb_size,
            orb_sent.as_micros(),
            orb_checkpoint.as_micros(),
            orb_created.as_micros(),
            orb_appended_file.as_micros(),
            orb_checkpoint_record.as_micros(),
            orb_done.as_micros()
        );
        Ok(Some(checkpoint.as_ref().clone()))''')

# Creating the new chunk's file: the open and the directory sync.
f = cw / "src/chunk/open_chunk.rs"
edit(f, '''        let path = config.chunk_path(chunk_id);
        // Append mode''', '''        let path = config.chunk_path(chunk_id);
        let orb_t0 = std::time::Instant::now();
        // Append mode''')
edit(f, '''        config.sync_dir()?;

        Ok(Arc::new(f))''', '''        let orb_opened = orb_t0.elapsed();
        config.sync_dir()?;
        eprintln!(
            "ORB create_file wall_ns={} open_us={} sync_dir_us={}",
            crate::orb_wall_ns(),
            orb_opened.as_micros(),
            (orb_t0.elapsed() - orb_opened).as_micros()
        );

        Ok(Arc::new(f))''')

# The flush worker: every batch whose write, sync or callbacks take over 2 ms, or that syncs more
# than one file, and the sync of each older file.
f = cw / "src/wal/flush_worker.rs"
edit(f, '''            let sync_result = {
                // TODO: possible to use write_all_vectored()?''', '''            let orb_files = self.files.len();
            let orb_writes = batch.writes.len();
            let mut orb_write = Duration::ZERO;
            let mut orb_sync = Duration::ZERO;
            let sync_result = {
                // TODO: possible to use write_all_vectored()?''')
edit(f, '''                batch_metrics.record_write_time(write_start);
''', '''                batch_metrics.record_write_time(write_start);
                orb_write = write_start.elapsed();
''')
edit(f, '''                        let res = self.sync_data_files(upto_offset);
                        batch_metrics.record_sync_time(sync_start);''', '''                        let res = self.sync_data_files(upto_offset);
                        batch_metrics.record_sync_time(sync_start);
                        orb_sync = sync_start.elapsed();''')
edit(f, '''            for w in batch.writes.drain(..) {''', '''            let orb_cb = Instant::now();
            for w in batch.writes.drain(..) {''')
edit(f, '''            self.worker_state.queued_bytes().release(batch_bytes);
''', '''            let orb_cb = orb_cb.elapsed();
            if orb_write.as_micros() > 2000
                || orb_sync.as_micros() > 2000
                || orb_cb.as_micros() > 2000
                || orb_files > 1
            {
                eprintln!(
                    "ORB batch wall_ns={} writes={} bytes={} files={} group_wait_us={} write_us={} sync_us={} callbacks_us={}",
                    crate::orb_wall_ns(),
                    orb_writes,
                    batch_bytes,
                    orb_files,
                    group_wait.as_micros(),
                    orb_write.as_micros(),
                    orb_sync.as_micros(),
                    orb_cb.as_micros()
                );
            }
            self.worker_state.queued_bytes().release(batch_bytes);
''')
edit(f, '''            let f = files.remove(0);
            f.f.sync_data()?;''', '''            let f = files.remove(0);
            let orb_t0 = Instant::now();
            f.f.sync_data()?;
            eprintln!(
                "ORB sync_old_file wall_ns={} starting_offset={} us={}",
                crate::orb_wall_ns(),
                f.starting_offset,
                orb_t0.elapsed().as_micros()
            );''')

# ORB_CHUNK_MAX_RECORDS overrides the records per chunk, 1,048,576 by default.
f = cw / "src/config.rs"
edit(f, """        self.chunk_max_records.unwrap_or(1024 * 1024)""", """        self.chunk_max_records.unwrap_or_else(|| {
            std::env::var("ORB_CHUNK_MAX_RECORDS").ok().and_then(|v| v.parse().ok()).unwrap_or(1024 * 1024)
        })""")

# raft-log's payload cache: each try_evict() that evicts over 1,000 entries or takes over 2 ms.
# ORB_EVICT_PER_INSERT bounds the entries one call evicts; 0 or unset keeps raft-log 0.4.8. It
# reads the environment on every insert, which slows inserts: use it to time the eviction, not to
# measure throughput.
f = rl / "src/raft_log/state_machine/payload_cache.rs"
edit(f, """    pub(crate) fn try_evict(&mut self) {
        while self.need_evict() && self.first_is_evictable() {
            self.evict_first();
        }
    }""", """    pub(crate) fn try_evict(&mut self) {
        let orb_t0 = std::time::Instant::now();
        let orb_before = self.cache.len();
        let limit = std::env::var("ORB_EVICT_PER_INSERT").ok().and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
        let mut evicted = 0;
        while self.need_evict() && self.first_is_evictable() && (limit == 0 || evicted < limit) {
            self.evict_first();
            evicted += 1;
        }
        if evicted > 1000 || orb_t0.elapsed().as_micros() > 2000 {
            eprintln!(
                "ORB try_evict wall_ns={} evicted={} items_before={} items_after={} us={}",
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
                evicted, orb_before, self.cache.len(), orb_t0.elapsed().as_micros()
            );
        }
    }""")

# raft-log: each append_and_apply() over 2 ms.
f = rl / "src/raft_log/raft_log.rs"
edit(f, '''        self.state_machine.check(rec)?;

        WAL::append(&mut self.wal, rec)?;''', '''        self.state_machine.check(rec)?;
        let orb_t0 = std::time::Instant::now();

        WAL::append(&mut self.wal, rec)?;''')
edit(f, '''        if closed.is_some() {
            self.buffer_removable_chunks();
        }
''', '''        if closed.is_some() {
            self.buffer_removable_chunks();
        }
        if orb_t0.elapsed().as_micros() > 2000 {
            eprintln!(
                "ORB append_and_apply wall_ns={} us={} closed={}",
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
                orb_t0.elapsed().as_micros(),
                closed.is_some()
            );
        }
''')

# log-wal: each wait for and hold of the write lock in append() over 2 ms.
f = worktree / "examples/log-wal/src/lib.rs"
s = f.read_text()
at = s.index("    async fn append<I>(")
lock = s.index("        let mut log = self.inner.write().await;", at)
s = s[:lock] + '''        let orb_t0 = std::time::Instant::now();
        let mut log = self.inner.write().await;
        let orb_locked = orb_t0.elapsed();''' + s[lock + len("        let mut log = self.inner.write().await;"):]
flush = s.index("        log.flush(true, Some(callback))?;", at)
end = flush + len("        log.flush(true, Some(callback))?;")
s = s[:end] + '''
        let orb_held = orb_t0.elapsed() - orb_locked;
        if orb_locked.as_micros() > 2000 || orb_held.as_micros() > 2000 {
            eprintln!(
                "ORB log_wal_append wall_ns={} lock_wait_us={} held_us={}",
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
                orb_locked.as_micros(),
                orb_held.as_micros()
            );
        }''' + s[end:]
f.write_text(s)

cargo = worktree / "benchmarks/durable/Cargo.toml"
cargo.write_text(cargo.read_text() + f'''
[patch.crates-io]
chunked-wal = {{ path = "{cw}" }}
raft-log = {{ path = "{rl}" }}
''')
print("instrumented")
