all: test send_delay_test check_all

check_all: lint doc unused_dep typos detsim detsim-threshold

compile:
	cargo test --lib
	cargo test --test '*'
	cargo test --features single-threaded --lib

# Fast, read-only gate before pushing or opening a PR. Checks formatting across
# all crates, lints workspace targets, and runs workspace library tests.
verify: fmt_check clippy-basic
	cargo test --lib

# Complete, read-only check: adds isolated features, full lint coverage,
# documentation, integrations, benchmarks, and runtime tests.
verify-full: verify feature-check clippy docs-check test-membership test-bench-minimal verify-bench-durable verify-bench-grpc-groups verify-bench-idle-groups verify-bench-compio-idle-spin test-runtime
	cargo test --test '*'
	# cargo test --features single-threaded --lib

basic_check: verify

# Test the GitHub Actions suite-selection policy (Node.js standard library only).
.PHONY: ci-check
ci-check:
	node --test scripts/tests/ci-plan.test.cjs scripts/tests/ci-failure-report.test.cjs

# Build each supported feature in isolation, without workspace or test dependencies
# enabling features on the library's behalf. Removed features intentionally fail.
.PHONY: feature-check
feature-check:
	cargo check --manifest-path openraft/Cargo.toml --lib --no-default-features
	@set -eu; \
	for feature in tokio-rt clap bench bt serde type-alias compat single-threaded \
		tracing-log runtime-stats metrics-logids anyhow serde_json proptest; do \
		cargo check --manifest-path openraft/Cargo.toml --lib --no-default-features --features "$$feature"; \
	done
	cargo check --manifest-path openraft/Cargo.toml --no-default-features --all-targets
	cargo check --manifest-path openraft/Cargo.toml --no-default-features --features single-threaded --all-targets
	cargo check --manifest-path membership/Cargo.toml --lib --no-default-features
	cargo check --manifest-path membership/Cargo.toml --all-targets --no-default-features
	cargo check --manifest-path membership/Cargo.toml --all-targets --features serde,single-threaded

send_delay_test:
	OPENRAFT_NETWORK_SEND_DELAY=30 cargo test

test:
	cargo test
	cargo test --features bt
	cargo test --features serde
	# only crate `tests` has single-term-leader feature
	cargo test --features single-term-leader -p tests
	# multiraft crate tests
	cargo test --manifest-path multiraft/Cargo.toml
	$(MAKE) test-examples

check-parallel:
	./scripts/check-parallel.sh

# Run the test binaries of `tests/` again and again, to reproduce failures that only show on a
# loaded machine, and count the failed cases. TESTS names test targets [default: all], ROUNDS sets
# the runs of each binary [default: 10], COPIES the copies of a binary that run at once [default:
# 1], and FILTER selects cases by name. One copy loads the machine as `cargo test` does.
# Example: make stress-tests TESTS=client_api ROUNDS=10 COPIES=8 FILTER=t11_client_reads
.PHONY: stress-tests
stress-tests:
	./scripts/stress-tests.sh $(if $(ROUNDS),--rounds $(ROUNDS)) $(if $(COPIES),--copies $(COPIES)) \
		$(if $(FILTER),--filter '$(FILTER)') $(TESTS)


test-examples:
	cargo test --manifest-path examples/app-http/Cargo.toml
	cargo test --manifest-path examples/dir-transfer/Cargo.toml
	cargo test --manifest-path examples/log-fjall/Cargo.toml
	cargo test --manifest-path examples/log-mem/Cargo.toml
	cargo test --manifest-path examples/log-rocks/Cargo.toml
	cargo test --manifest-path examples/log-wal/Cargo.toml
	cargo test --manifest-path examples/network-v1-http/Cargo.toml
	cargo test --manifest-path examples/network-v2-http/Cargo.toml
	cargo test --manifest-path examples/raft-kv-log-wal-sm-mem/Cargo.toml
	cargo test --manifest-path examples/raft-kv-memstore/Cargo.toml
	cargo test --manifest-path examples/raft-kv-memstore-grpc/Cargo.toml
	cargo test --manifest-path examples/raft-kv-memstore-network-v1/Cargo.toml
	cargo test --manifest-path examples/raft-kv-memstore-opendal-snapshot-data/Cargo.toml
	cargo test --manifest-path examples/raft-kv-memstore-single-threaded/Cargo.toml
	cargo test --manifest-path examples/raft-kv-memstore-dedup/Cargo.toml
	cargo test --manifest-path examples/raft-kv-memstore-weighted-membership/Cargo.toml
	cargo test --manifest-path examples/raft-kv-rocksdb/Cargo.toml
	cargo test --manifest-path examples/raft-kv-rkyv/Cargo.toml
	cargo test --manifest-path examples/sm-fjall/Cargo.toml
	cargo test --manifest-path examples/sm-mem/Cargo.toml
	cargo test --manifest-path examples/sm-rocks/Cargo.toml
	cargo test --manifest-path examples/types-kv/Cargo.toml
	cargo test --manifest-path examples/multi-raft-kv/Cargo.toml

test-runtime:
	cargo test --manifest-path rt-tokio/Cargo.toml
	cargo test --manifest-path rt-tokio/Cargo.toml --features single-threaded
	cargo test --manifest-path rt-tokio/Cargo.toml --features openraft-rt/single-threaded
	cargo test --manifest-path rt-compio/Cargo.toml
	cargo test --manifest-path rt-monoio/Cargo.toml

# Build the library crates for wasm32-wasip1 one crate at a time and without
# test targets, as a downstream crate gets them. Building crates together lets
# one crate's features hide a feature another crate forgot to request, and test
# targets pull in dev-dependencies such as the workspace tokio, whose
# `rt-multi-thread` does not compile for wasm.
# Needs `rustup target add wasm32-wasip1`.
.PHONY: wasm-check
wasm-check:
	cargo check --target wasm32-wasip1 --manifest-path openraft/Cargo.toml --lib
	cargo check --target wasm32-wasip1 --manifest-path openraft/Cargo.toml --lib --no-default-features
	cargo check --target wasm32-wasip1 --manifest-path openraft/Cargo.toml --lib --features serde,single-threaded
	cargo check --target wasm32-wasip1 --manifest-path legacy/Cargo.toml --lib
	cargo check --target wasm32-wasip1 --manifest-path membership/Cargo.toml --lib

# Run openraft-rt-tokio's tests on wasm32-wasip1. Needs the target and `wasmtime`.
.PHONY: test-wasm
test-wasm:
	CARGO_TARGET_WASM32_WASIP1_RUNNER=wasmtime cargo test --target wasm32-wasip1 --manifest-path rt-tokio/Cargo.toml
	CARGO_TARGET_WASM32_WASIP1_RUNNER=wasmtime cargo test --target wasm32-wasip1 --manifest-path rt-tokio/Cargo.toml --features single-threaded

# Exercise serialization, serialization-free builds, and single-threaded builds.
test-membership:
	cargo test --manifest-path membership/Cargo.toml
	cargo test --manifest-path membership/Cargo.toml --no-default-features
	cargo test --manifest-path membership/Cargo.toml --features single-threaded

# Test one example, e.g. `make test-example-raft-kv-rocksdb`.
test-example-%:
	cargo test --manifest-path examples/$*/Cargo.toml

# Check a standalone example without linting every other example.
verify-example-%: test-example-%
	cargo fmt --manifest-path examples/$*/Cargo.toml -- --check
	cargo clippy --no-deps --manifest-path examples/$*/Cargo.toml --all-targets -- -D warnings

bench:
	cargo bench --features bench -p openraft

# Set TOKIO_CONSOLE=1 to enable tokio-console support
# Set FLAMEGRAPH=1 to enable flamegraph profiling
# Example: TOKIO_CONSOLE=1 make bench_cluster_of_3
comma := ,
BENCH_FEATURES := $(if $(TOKIO_CONSOLE),tokio-console,)$(if $(FLAMEGRAPH),$(if $(TOKIO_CONSOLE),$(comma))flamegraph,)
BENCH_FEATURES_FLAG := $(if $(BENCH_FEATURES),--features $(BENCH_FEATURES),)
BENCH_RUSTFLAGS := $(if $(TOKIO_CONSOLE),RUSTFLAGS="--cfg tokio_unstable",)

bench_cluster_of_1:
	$(BENCH_RUSTFLAGS) cargo run --manifest-path benchmarks/minimal/Cargo.toml --release --bin bench $(BENCH_FEATURES_FLAG) -- -m 1

bench_cluster_of_3:
	$(BENCH_RUSTFLAGS) cargo run --manifest-path benchmarks/minimal/Cargo.toml --release --bin bench $(BENCH_FEATURES_FLAG) -- -m 3

bench_cluster_of_5:
	$(BENCH_RUSTFLAGS) cargo run --manifest-path benchmarks/minimal/Cargo.toml --release --bin bench $(BENCH_FEATURES_FLAG) -- -m 5

BENCH_ARGS ?= --client-workers 1 --server-workers 16 --clients 1024 --operations 131072 \
	--members 3 --batch 1 --warmup-writes 128 --write-rate 24000 \
	--append-delay-us 250 --flush-delay-us 250 --network-delay-us 500 \
	--raft-config '{"api_batch_capacity":4096,"enable_tick":false,"enable_heartbeat":false,"enable_elect":false,"snapshot_policy":"Never"}'

bench_write_latency:
	cargo run --manifest-path benchmarks/minimal/Cargo.toml --release --no-default-features --bin bench -- --latency $(BENCH_ARGS)

# Reproduce the "Apply-path delays" table in benchmarks/minimal/README.md.
bench_apply_delays:
	python3 benchmarks/minimal/scripts/apply_delays.py

# Compare bench at revision BASE with revision TARGET, or with the current checkout when TARGET
# is unset, on this machine. RUNS sets the runs per build [default: 5].
# Example: make bench_compare_apply_delays BASE=a5c043ef
BENCH_COMPARE = python3 benchmarks/minimal/scripts/compare.py --base '$(BASE)' \
	$(if $(TARGET),--target '$(TARGET)') $(if $(RUNS),--runs $(RUNS))

bench_compare_write_latency:
	$(BENCH_COMPARE) --no-default-features -- --latency $(BENCH_ARGS)

bench_compare_apply_delays:
	$(BENCH_COMPARE) --apply-delays

# Regression coverage for the opt-in local relaxed-read API in both leader-ID modes.
.PHONY: test-relaxed-read
test-relaxed-read:
	cargo test -p tests --test client_api t11_relaxed_read
	cargo test -p tests --features single-term-leader --test client_api t11_relaxed_read

# Compare core, cached local, and relaxed lease reads, including a coherent SM query.
bench_relaxed_reads:
	python3 benchmarks/minimal/scripts/relaxed_reads.py

test-bench-minimal:
	$(MAKE) test-bench-scripts
	cargo test --manifest-path benchmarks/minimal/Cargo.toml --all-targets
	cargo test --manifest-path benchmarks/minimal/Cargo.toml --all-targets --no-default-features
	cargo test --manifest-path benchmarks/minimal/Cargo.toml --all-targets --features realistic-profiles
	cargo test --manifest-path benchmarks/minimal/Cargo.toml --all-targets --no-default-features --features realistic-profiles
	cargo test --manifest-path benchmarks/minimal/Cargo.toml --all-targets --no-default-features --features apply-pipeline
	cargo test --manifest-path benchmarks/minimal/Cargo.toml --all-targets --features apply-pipeline,realistic-profiles

.PHONY: test-bench-scripts
test-bench-scripts:
	PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s benchmarks/minimal/scripts -p '*_test.py'

fmt_check:
	$(MAKE) fmt FMT_ARGS='-- --check'

# Apply every automatic rewrite: Clippy fixes first, then typo fixes, then
# formatting last so it also formats what the two fixers produced.
fix:
	cargo clippy --no-deps --all-targets --fix --allow-dirty --allow-staged
	$(MAKE) typos
	$(MAKE) fmt

.PHONY: doc docs-drift-check docs-check
doc:
	$(MAKE) -C openraft/src/docs/faq
	$(MAKE) -C openraft/src/docs/feature_flags
	RUSTDOCFLAGS="-D warnings" cargo doc --document-private-items --all --no-deps

# Compare only the generated Markdown with the committed versions.
docs-drift-check: doc
	git --no-pager diff --no-ext-diff --exit-code HEAD -- \
		openraft/src/docs/faq/faq.md \
		openraft/src/docs/faq/faq-toc.md \
		openraft/src/docs/feature_flags/feature-flags-toc.md

# Read-only counterpart of `doc`: it builds the documentation, runs the
# doctests, and checks that repository links still resolve, without
# regenerating any file. The CI lint job runs this same target.
docs-check:
	RUSTDOCFLAGS="-D warnings" cargo doc --document-private-items --all --no-deps
	cargo test --doc --all
	./scripts/check-doc-links.py

check_missing_doc:
	# Warn about missing doc for public API
	RUSTDOCFLAGS="-W missing_docs" cargo doc --all --no-deps

test-turmoil: test-turmoil-default test-turmoil-threshold

test-turmoil-default:
	cd tests-turmoil && cargo test --lib --bin fuzz

test-turmoil-threshold:
	cd tests-turmoil && cargo test --lib --bin fuzz --features threshold-membership

DETSIM_ARGS ?= --iterations 5 --max-steps 10000 --storage lossy --reads mixed --one-way-cuts --clock-drift 200

detsim:
	cd tests-turmoil && cargo run --bin fuzz -- $(DETSIM_ARGS)

# The same simulation with `ThresholdMembership` and random read and write sizes.
detsim-threshold:
	cd tests-turmoil && cargo run --bin fuzz --features threshold-membership -- $(DETSIM_ARGS)

# Replay every seed of tests-turmoil/failed-seeds.txt, with each membership type, as CI does.
detsim-replay:
	tests-turmoil/replay-failed-seeds.sh default
	tests-turmoil/replay-failed-seeds.sh threshold

# Read-only checks of message timing that `verify` does not run, as CI runs
# them: the integration tests with a 30 ms network send delay, then the
# simulations of the `detsim` jobs: the replays of the seeds that failed before,
# and `DETSIM_ARGS` with each membership type.
# The release builds keep debug assertions, see `tests-turmoil/Cargo.toml`. Run
# it before pushing a change to replication or the network path.
verify-timing:
	OPENRAFT_NETWORK_SEND_DELAY=30 cargo test -p tests
	$(MAKE) detsim-replay
	cd tests-turmoil && cargo run --release --bin fuzz -- $(DETSIM_ARGS)
	cd tests-turmoil && cargo run --release --bin fuzz --features threshold-membership -- $(DETSIM_ARGS)

# Extra arguments passed to every `cargo fmt` below. Empty rewrites the files;
# `fmt_check` overrides it with `-- --check` to report without rewriting.
FMT_ARGS ?=

fmt:
	cargo fmt $(FMT_ARGS)
	cargo fmt --manifest-path multiraft/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path rt-compio/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path rt-monoio/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path rt-sim/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path rt-tokio/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path metrics-otel/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path benchmarks/minimal/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path benchmarks/durable/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path benchmarks/grpc-groups/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path benchmarks/idle-groups/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path benchmarks/compio-idle-spin/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/app-http/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/network-v1-http/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/network-v2-http/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/dir-transfer/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/log-fjall/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/log-mem/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/log-rocks/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/log-wal/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/sm-fjall/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/sm-mem/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/sm-rocks/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/types-kv/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/raft-kv-log-wal-sm-mem/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/raft-kv-memstore-grpc/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/raft-kv-memstore-network-v1/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/raft-kv-memstore-opendal-snapshot-data/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/raft-kv-memstore-single-threaded/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/raft-kv-memstore-dedup/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/raft-kv-memstore-weighted-membership/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/raft-kv-memstore/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/raft-kv-rocksdb/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/raft-kv-rkyv/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path examples/multi-raft-kv/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path tests-turmoil/Cargo.toml $(FMT_ARGS)
	cargo fmt --manifest-path jepsen/openraft-test-app/Cargo.toml $(FMT_ARGS)

clippy-basic:
	@# This workspace run and the two feature runs in `clippy` mirror the CI lint job
	@# (.github/workflows/ci.yaml); keep them in sync so `make lint` fails
	@# exactly where CI would, feature unification included.
	cargo clippy --no-deps --workspace --all-targets -- -D warnings

clippy: clippy-basic
	cargo clippy --no-deps --workspace --all-targets --features "bt,serde,bench,compat,openraft-rt/proptest" -- -D warnings
	cargo clippy --no-deps --workspace --all-targets --features "metrics-logids,serde" -- -D warnings
	cargo clippy --no-deps --manifest-path multiraft/Cargo.toml                                       --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path rt-compio/Cargo.toml                                       --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path rt-monoio/Cargo.toml                                       --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path rt-sim/Cargo.toml                                          --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path rt-tokio/Cargo.toml                                        --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path metrics-otel/Cargo.toml                                    --all-targets -- -D warnings
	$(MAKE) clippy-bench-minimal
	cargo clippy --no-deps --manifest-path examples/app-http/Cargo.toml                               --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/network-v1-http/Cargo.toml                         --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/network-v2-http/Cargo.toml                         --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/dir-transfer/Cargo.toml                           --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/log-fjall/Cargo.toml                              --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/log-mem/Cargo.toml                                --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/log-rocks/Cargo.toml                              --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/log-wal/Cargo.toml                                --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/sm-fjall/Cargo.toml                               --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/sm-mem/Cargo.toml                                --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/sm-rocks/Cargo.toml                                --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/types-kv/Cargo.toml                               --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/raft-kv-log-wal-sm-mem/Cargo.toml                 --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/raft-kv-memstore-grpc/Cargo.toml                  --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/raft-kv-memstore-network-v1/Cargo.toml            --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/raft-kv-memstore-opendal-snapshot-data/Cargo.toml --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/raft-kv-memstore-single-threaded/Cargo.toml       --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/raft-kv-memstore-dedup/Cargo.toml                 --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/raft-kv-memstore-weighted-membership/Cargo.toml   --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/raft-kv-memstore/Cargo.toml                       --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/raft-kv-rocksdb/Cargo.toml                        --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/raft-kv-rkyv/Cargo.toml                           --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path examples/multi-raft-kv/Cargo.toml                          --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path tests/Cargo.toml --features rt-sim                         --all-targets -- -D warnings
	@# Run from inside tests-turmoil so cargo reads its .cargo/config.toml,
	@# which supplies `--cfg tokio_unstable`; `--manifest-path` from the repo
	@# root would not pick it up.
	cd tests-turmoil && cargo clippy --no-deps --all-targets -- -D warnings
	cd tests-turmoil && cargo clippy --no-deps --all-targets --features threshold-membership -- -D warnings
	cargo clippy --no-deps --manifest-path jepsen/openraft-test-app/Cargo.toml                        --all-targets -- -D warnings
	@# Bug: clippy --all-targets reports false warning about unused dep in
	@# `[dev-dependencies]`:
	@# https://github.com/rust-lang/rust/issues/72686#issuecomment-635539688
	@# Thus we only check unused deps for lib
	RUSTFLAGS=-Wunused-crate-dependencies cargo clippy --no-deps  --lib -- -D warnings

lint: fmt clippy

unused_dep:
	cargo machete
	cargo machete examples/app-http
	cargo machete examples/raft-kv-log-wal-sm-mem
	cargo machete examples/raft-kv-memstore
	cargo machete examples/raft-kv-rocksdb
	cargo machete examples/raft-kv-memstore-grpc
	cargo machete examples/raft-kv-memstore-single-threaded
	cargo machete examples/raft-kv-memstore-opendal-snapshot-data
	cargo machete examples/raft-kv-memstore-network-v1
	cargo machete examples/raft-kv-memstore-dedup
	cargo machete examples/raft-kv-memstore-weighted-membership
	cargo machete examples/raft-kv-rkyv
	cargo machete examples/multi-raft-kv
	cargo machete examples/sm-fjall
	cargo machete examples/sm-rocks
	cargo machete examples/log-fjall
	cargo machete examples/log-rocks
	cargo machete examples/log-wal
	cargo machete examples/dir-transfer
	cargo machete multiraft
	cargo machete rt-compio
	cargo machete rt-monoio
	cargo machete rt-tokio

typos:
	# cargo install typos-cli
	typos --write-changes openraft/ tests/ stores/memstore/ stores/memstore-custom-node-id/ examples/log-wal/ examples/raft-kv-log-wal-sm-mem/ examples/raft-kv-memstore/ examples/raft-kv-rocksdb/
	#typos --write-changes --exclude change-log/ --exclude change-log.md --exclude derived-from-async-raft.md
	# typos

check:
	RUSTFLAGS="-D warnings" cargo check
	RUSTFLAGS="-D warnings" cargo check --manifest-path multiraft/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path rt-compio/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path rt-monoio/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path rt-tokio/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path metrics-otel/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path benchmarks/minimal/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/app-http/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/network-v1-http/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/network-v2-http/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/dir-transfer/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/log-fjall/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/log-mem/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/log-rocks/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/log-wal/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/sm-fjall/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/sm-mem/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/sm-rocks/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/types-kv/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/raft-kv-log-wal-sm-mem/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/raft-kv-memstore-grpc/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/raft-kv-memstore-network-v1/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/raft-kv-memstore-opendal-snapshot-data/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/raft-kv-memstore-single-threaded/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/raft-kv-memstore-dedup/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/raft-kv-memstore-weighted-membership/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/raft-kv-memstore/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/raft-kv-rocksdb/Cargo.toml
	RUSTFLAGS="-D warnings" cargo check --manifest-path examples/multi-raft-kv/Cargo.toml

# Type-check all targets of every example and benchmark, as the `examples-check` job of
# ci.yaml does. Each is a separate workspace, which `make verify` does not build. They share one
# target directory, and every crate is checked even after one fails. A symlinked directory is
# skipped: it names a crate that the loop already checks.
.PHONY: check-examples
check-examples:
	@export RUSTFLAGS="-D warnings"; \
	export CARGO_TARGET_DIR="$${CARGO_TARGET_DIR:-$(CURDIR)/target/examples-check}"; \
	failed=""; \
	for manifest in examples/*/Cargo.toml benchmarks/*/Cargo.toml; do \
		dir=$${manifest%/Cargo.toml}; \
		if [ -L "$$dir" ]; then continue; fi; \
		echo "=== $$dir"; \
		cargo check --manifest-path "$$manifest" --all-targets || failed="$$failed $$dir"; \
	done; \
	echo "=== benchmarks/durable with its RocksDB backend"; \
	cargo check --manifest-path benchmarks/durable/Cargo.toml --all-targets --all-features \
		|| failed="$$failed benchmarks/durable(--all-features)"; \
	if [ -n "$$failed" ]; then echo "check-examples failed in:$$failed"; exit 1; fi

clean:
	cargo clean
	cargo clean --manifest-path multiraft/Cargo.toml
	cargo clean --manifest-path rt-compio/Cargo.toml
	cargo clean --manifest-path rt-monoio/Cargo.toml
	cargo clean --manifest-path rt-tokio/Cargo.toml
	cargo clean --manifest-path metrics-otel/Cargo.toml
	cargo clean --manifest-path benchmarks/minimal/Cargo.toml
	cargo clean --manifest-path tests-turmoil/Cargo.toml
	cargo clean --manifest-path examples/app-http/Cargo.toml
	cargo clean --manifest-path examples/network-v1-http/Cargo.toml
	cargo clean --manifest-path examples/network-v2-http/Cargo.toml
	cargo clean --manifest-path examples/dir-transfer/Cargo.toml
	cargo clean --manifest-path examples/log-fjall/Cargo.toml
	cargo clean --manifest-path examples/log-mem/Cargo.toml
	cargo clean --manifest-path examples/log-rocks/Cargo.toml
	cargo clean --manifest-path examples/log-wal/Cargo.toml
	cargo clean --manifest-path examples/sm-fjall/Cargo.toml
	cargo clean --manifest-path examples/sm-mem/Cargo.toml
	cargo clean --manifest-path examples/sm-rocks/Cargo.toml
	cargo clean --manifest-path examples/types-kv/Cargo.toml
	cargo clean --manifest-path examples/raft-kv-log-wal-sm-mem/Cargo.toml
	cargo clean --manifest-path examples/raft-kv-memstore-grpc/Cargo.toml
	cargo clean --manifest-path examples/raft-kv-memstore-network-v1/Cargo.toml
	cargo clean --manifest-path examples/raft-kv-memstore-opendal-snapshot-data/Cargo.toml
	cargo clean --manifest-path examples/raft-kv-memstore-single-threaded/Cargo.toml
	cargo clean --manifest-path examples/raft-kv-memstore-dedup/Cargo.toml
	cargo clean --manifest-path examples/raft-kv-memstore-weighted-membership/Cargo.toml
	cargo clean --manifest-path examples/raft-kv-memstore/Cargo.toml
	cargo clean --manifest-path examples/raft-kv-rocksdb/Cargo.toml
	cargo clean --manifest-path examples/multi-raft-kv/Cargo.toml
	cargo clean --manifest-path jepsen/openraft-test-app/Cargo.toml
	rm -rf tests/_log

.PHONY: test test-runtime test-turmoil test-turmoil-default test-turmoil-threshold verify verify-full verify-timing basic_check fmt fmt_check fix clippy-basic clippy lint clean doc docs-check detsim detsim-threshold typos

# Focused validation for the optional core-loop occupancy timer.
.PHONY: test-core-busy-time
test-core-busy-time:
	cargo build -p openraft --features runtime-stats
	cargo clippy --no-deps -p openraft --all-targets --features runtime-stats -- -D warnings
	cargo test -p openraft --features runtime-stats --lib core::runtime_stats
	cargo test -p tests --features runtime-stats --test metrics t60_runtime_stats
	cargo check -p openraft --no-default-features

.PHONY: clippy-bench-minimal
clippy-bench-minimal:
	cargo clippy --no-deps --manifest-path benchmarks/minimal/Cargo.toml --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path benchmarks/minimal/Cargo.toml --no-default-features --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path benchmarks/minimal/Cargo.toml --features realistic-profiles --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path benchmarks/minimal/Cargo.toml --no-default-features --features realistic-profiles --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path benchmarks/minimal/Cargo.toml --no-default-features --features apply-pipeline --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path benchmarks/minimal/Cargo.toml --features apply-pipeline,realistic-profiles --all-targets -- -D warnings
	@# The profiler builds that benchmarks/minimal/README.md documents.
	cargo clippy --no-deps --manifest-path benchmarks/minimal/Cargo.toml --features flamegraph --all-targets -- -D warnings
	RUSTFLAGS="--cfg tokio_unstable" cargo clippy --no-deps --manifest-path benchmarks/minimal/Cargo.toml --features tokio-console --all-targets -- -D warnings

# Separate-process durable benchmark; RocksDB is opt-in for node builds.
verify-bench-durable:
	cargo test --manifest-path benchmarks/durable/Cargo.toml --all-targets
	cargo clippy --no-deps --manifest-path benchmarks/durable/Cargo.toml --all-targets -- -D warnings

verify-bench-durable-rocks:
	cargo test --manifest-path benchmarks/durable/Cargo.toml --all-targets --all-features
	cargo clippy --no-deps --manifest-path benchmarks/durable/Cargo.toml --all-targets --all-features -- -D warnings

# Raft groups across node processes over gRPC, through the crash, the hang or the partition of a
# node (#2458). The tests run each scenario with a few groups.
verify-bench-grpc-groups:
	cargo test --manifest-path benchmarks/grpc-groups/Cargo.toml --all-targets
	cargo clippy --no-deps --manifest-path benchmarks/grpc-groups/Cargo.toml --all-targets -- -D warnings

# Tasks, memory and CPU of many idle Raft groups in one process (#2304).
verify-bench-idle-groups:
	PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s benchmarks/idle-groups/scripts -p '*_test.py'
	cargo test --manifest-path benchmarks/idle-groups/Cargo.toml --all-targets
	cargo test --manifest-path benchmarks/idle-groups/Cargo.toml --all-targets --features runtime-stats
	cargo clippy --no-deps --manifest-path benchmarks/idle-groups/Cargo.toml --all-targets -- -D warnings
	cargo clippy --no-deps --manifest-path benchmarks/idle-groups/Cargo.toml --all-targets --features runtime-stats -- -D warnings

# Hand-off latency and 3-node writes on CompioRuntime, with and without its idle spin window (#2609).
verify-bench-compio-idle-spin:
	PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s benchmarks/compio-idle-spin/scripts -p '*_test.py'
	cargo test --manifest-path benchmarks/compio-idle-spin/Cargo.toml --all-targets
	cargo clippy --no-deps --manifest-path benchmarks/compio-idle-spin/Cargo.toml --all-targets -- -D warnings
