# OpenRaft Development Guidelines

## Code Quality Checks

Always use `make` targets for checking and linting:

```bash
# Fast completion gate: format, workspace Clippy, and library tests.
# Never writes to the worktree.
make verify

# Delayed-network integration tests and deterministic simulations, as CI runs them.
make verify-timing

# Full check: features, full Clippy, docs, and integration/runtime/benchmark tests.
make verify-full

# Rewrite the worktree: Clippy fixes, typo fixes, formatting
make fix

# Run all tests
make test
```

Finish a change with `make verify`. Run `make fix` only when the change is
yours to rewrite: it edits files in place, so it must never run on a diff
someone else has already reviewed.

Before pushing a change to replication or the network path, such as anything
under `openraft/src/replication/` or `openraft/src/network/`, also run
`make verify-timing`. Its delayed and dropped messages expose ordering bugs that
`make verify` misses, and CI would report them only after the push.

Do not run `cargo clippy` or `cargo fmt` directly. The Makefile targets apply the same settings across every workspace crate.

## Key Makefile Targets

Read-only:

- `make verify`: format check across all crates, default-feature workspace Clippy
  (all targets), and workspace library tests; use before pushing or opening a PR
- `make verify-full`: `verify` plus isolated feature checks, full Clippy coverage,
  documentation, doctests, integration tests, benchmark tests, and runtime tests
- `make verify-timing`: integration tests with a 30 ms network send delay, then the
  simulations of the CI `detsim` jobs: seed 812 and five random seeds with the
  default membership type, and five random seeds with `ThresholdMembership`; use
  before pushing a change to replication or the network path
- `make test`: run all tests
- `make docs-check`: documentation build, doctests, and repository-link check;
  both `make verify-full` and the CI lint job run it

Modifies files:

- `make fix`: apply Clippy fixes, typo fixes, and formatting
- `make fmt`: format all crates
- `make lint`: format all crates and run Clippy
- `make doc`: regenerate the FAQ and feature-flag TOC, then build documentation.
  Requires Python 3 and `npm install -g markdown-toc@1.2.0`.
- `make docs-drift-check`: run `make doc` and compare the generated Markdown
  with the committed files. The CI lint job runs it.

## Subsystem Checks

Start with the [architecture overview](openraft/src/docs/internal/architecture.md)
for the path through the engine, core, and workers. In addition to `make verify`,
use the check for the boundary you changed:

| Boundary | Contract or guide | Make target |
|---|---|---|
| Engine decisions and core command execution | [Engine and runtime](openraft/src/docs/components/engine-runtime.md) | `make verify` |
| State-machine apply and snapshot barriers | [State machine](openraft/src/docs/components/state-machine.md), [snapshot install](openraft/src/docs/internal/architecture.md#snapshot-install) | `make verify-timing` (`state_machine` and `snapshot_streaming` suites) |
| Storage trait implementations and recovery | [Storage traits and conformance](openraft/src/docs/getting_started/getting-started.md#3-implement-raftlogstorage-and-raftstatemachine), [I/O ordering](openraft/src/docs/protocol/io_ordering.md) | `make test-example-<name>` for the backend, such as `make test-example-log-rocks` |
| Replication and network ordering | [Log replication](openraft/src/docs/protocol/log_replication.md), [snapshot replication](openraft/src/docs/protocol/snapshot_replication.md) | `make verify-timing` |
| Simulated runtime and fault scenarios | [`rt-sim`](rt-sim/README.md), [`tests-turmoil`](tests-turmoil/README.md#running-the-fuzzer) | `make test-turmoil` for scenarios, `make detsim-replay` for recorded seeds, `make verify-timing` for the delayed-network and fuzz jobs |
| Jepsen harness and Rust test app | [Jepsen](jepsen/README.md#running) | `make -C jepsen unit-test` or `make -C jepsen app-test`; `make -C jepsen jepsen` for Docker scenarios |
| FAQ | [Entry layout](openraft/src/docs/faq/README.md), [generator](openraft/src/docs/faq/build_faq.py) and [TOC recipe](openraft/src/docs/faq/Makefile); outputs: [FAQ](openraft/src/docs/faq/faq.md) and [TOC](openraft/src/docs/faq/faq-toc.md) | `make doc`, `make docs-drift-check` |
| Feature flags | [Source](openraft/src/docs/feature_flags/feature-flags.md), [TOC recipe](openraft/src/docs/feature_flags/Makefile), [generated TOC](openraft/src/docs/feature_flags/feature-flags-toc.md) | `make doc`, `make docs-drift-check` |
| Changelog | Git history, [versioned notes](change-log/), [generator](scripts/build_change_log.py), [combined changelog](change-log.md) | `python3 scripts/build_change_log.py` |
| Contributor assets | GitHub commit, issue, and PR authors; [list generator](scripts/contributors/list_contributors.py) writes [logins](assets/contributors/contributors.txt) and [Markdown](assets/contributors/contributors.md); [avatar generator](scripts/contributors/generate_contributor_svgs.py) reads the logins and writes [SVGs](assets/contributors/svg/) | `make -C scripts/contributors` |

See the [integration test guide](tests/tests/README.md) for running one suite
and the [CI overview](.github/workflows/README.md) for the full matrix.

## Rust Style

- Reference provided Openraft implementations through `openraft::impls::` (`crate::impls::` inside the core crate).

- Use `where` clauses for trait bounds instead of inline bounds. This applies to functions, methods, structs, enums, `impl` blocks, and trait definitions.
  - Correct: `fn foo<T>(x: T) where T: RaftLeaderId`
  - Wrong: `fn foo<T: RaftLeaderId>(x: T)`
  - Correct: `fn partial_cmp<V>(&self, other: &V) -> Option<Ordering> where V: RaftVote`
  - Wrong: `fn partial_cmp<V: RaftVote>(&self, other: &V) -> Option<Ordering>`

- Use the narrowest named trait bound available. When a trait such as `RaftLeaderId` implies `Debug + Display + Clone + ...`, use the trait instead of expanding its component bounds.
  - Correct: `struct Foo<T> where T: RaftLeaderId`
  - Wrong: `struct Foo<T> where T: OptionalFeatures + PartialOrd + Eq + Clone + Debug + Display + 'static`

## Public API Change Annotations

Any change to a public type, trait, or associated type needs a `#[since]` attribute. Add `#[since(version = "X.Y.Z", change = "description")]` above any existing `#[since]` attribute, where `X.Y.Z` is the next release, the first one that will contain the change. If the workspace version in `Cargo.toml` already has a release tag, the next release is its next patch version, such as `0.10.1` after `v0.10.0`. If the workspace version is a pre-release, such as `0.11.0-alpha.1`, the next release is `0.11.0`.

- Add `#[since]` for new public items, changed struct generic parameters, changed trait bounds on associated types, and new associated types.
- Do not add `#[since]` to methods whose signatures changed only as a mechanical consequence of a parent type's generic parameter change, such as `Vote<LID>` methods that replace `C::Term` with `LID::Term`.
- `pub(crate)` items do not need `#[since]`.

## Code Organization Convention

Each file should contain one main trait or type and its implementations. Apply this rule when adding new types or traits. Do not reorganize existing files unless explicitly asked.

## Test Placement

Keep unit tests inline as `#[cfg(test)] mod tests` at the end of the file. Move them to their own file once they outgrow the code under test, or exceed roughly 200 lines.

A moved test module stays a child of the module it tests, so it keeps access to private items:

- Directory module: declare `#[cfg(test)] mod <topic>_test;` in `mod.rs` and put the file next to it.
- File module `foo.rs`: declare `#[cfg(test)] mod foo_test;` inside `foo.rs` and put the file at `foo/foo_test.rs`.

Both layouts are in use, and the choice follows test size, so a directory containing a mix of inline and separate test modules is expected rather than something to normalize.

Integration tests live in `tests/tests/`, one test binary per directory. Read `tests/tests/README.md` before writing one; it defines the file naming, the `RaftRouter` cluster setup, and the waiting rules.

## Test Style

- Keep short setup and action sequences inline, even when they occur in one or two tests. Extract a helper only when substantial reuse outweighs the extra abstraction level.
- Write each test as one linear sequence of purpose-driven phases.
- Disable ticking, heartbeat, or election in `Config` (`enable_tick`, `enable_heartbeat`, `enable_elect`) before creating the router. Use `runtime_config()` only when a test must flip the flag mid-run.
- Introduce an independent phase with `tracing::info!` that states why the following actions are performed and includes useful runtime context such as the log index, node, or term.
- Put the phase in a scoped `{ ... }` block after its log entry so temporary values stay local and the phase boundary is visible. Use a block expression when a phase must return a value to later phases; phase blocks may be nested.
- Prefer runtime logging over standalone comments for explaining test actions.

## Project Structure

- `openraft/` - Core Raft implementation
- `legacy/` - Backward compatibility for deprecated APIs (formerly `network-v1`)
- `rt/`, `rt-tokio/` - Async runtime abstractions
- `stores/memstore/` - In-memory storage implementation
- `tests/` - Integration tests
- `examples/` - Example applications

## Commit Messages

- Subject format is `type: scope: subject` with colons, never `type(scope):`. The scope is the crate or area as `git log --oneline -20` already names it; the `tests-turmoil/` crate's scope is `turmoil`.
- The type names what part of the codebase changed, not why. A patch entirely under `tests/`, `tests-turmoil/`, or another test harness is `test:`, even when it fixes a bug or adds a new oracle check. `fix:` and `feat:` are for production code under `openraft/src/`; `docs:` for documentation; `chore:` for build, tooling, and CI.
- `change:` is reserved for breaking public API changes: the changelog generator groups by type, and `change:` signals upgrade work to users. A commit that adds public API or alters internal behavior without breaking anything is `feat:`. There is no `improve:` type.

## Writing

Humans read slowly. Write docs, comments, commit messages, PR descriptions and issues in as few words as possible without losing information or readability. Cut each word whose removal leaves the reader knowing the same, but keep full sentences. When shortening, check that every fact, number and link survives.

### Issues

- Start with the problem and its trigger. Group the rest under short headings, such as *Seen in*, *Cause*, *Possible fix* and *Done when*.
- Use a list for separate facts and a numbered list for the steps of a cause.
- Link code by permalink at a commit, with short link text such as `L576`.

## Error Design

When a receive or wait on a response channel fails (sender dropped, channel closed), handle it at the receiver and return an error that says no response arrived. Do not route it through an unrelated category such as `StorageError`, which claims a failure that did not happen, and do not have the producer side (for example a state-machine worker) synthesize the consumer's error. Give the failure its own accurate error variant even when reusing an existing one would need less code.

## Jepsen Clojure Tests

The Makefile runs the `jepsen/` Clojure unit tests (`jepsen/test/jepsen/openraft/*_test.clj`) through Docker. To run them locally without Docker: bootstrap Leiningen standalone (download `https://raw.githubusercontent.com/technomancy/leiningen/stable/bin/lein`, `chmod +x` it, set `LEIN_HOME` to a writable directory, put it on `PATH`), then `cd jepsen && lein deps` and `lein test`; `lein test :only ns/test-name` runs one test.

clojure.test's pass reporting uses `dosync`, whose STM machinery clears the thread interrupt flag. When asserting on `Thread.currentThread().isInterrupted()`, capture the flag into a `let` binding before any `is` or `thrown?` runs, then assert on the captured value.
