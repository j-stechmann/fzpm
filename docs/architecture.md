# fzpm architecture

This document describes the current module boundaries after the architecture
refactor. The historical problem list and the ordered migration backlog live
in [`architecture-refactor-plan.md`](architecture-refactor-plan.md).

## Data flow

```
main.rs (clap)
  → flow.rs (ActionRunner, explicit-name resolution, commands)
      → backend/ (Backend trait, Manager, static registry)
      → cache/ (Snapshot, writers, locks, generation tokens)
      → updates.rs (shared cached update view for summaries and the ALL card)
      → picker/ (fzf session, live refresh writer, reload, signals)
      → preview.rs (backend-owned info-card commands)
      → sudo.rs / cancel.rs / terminal.rs
```

The CLI is a thin dispatcher. `flow` owns use-case orchestration; it does not
spell out package-manager command lines. Backends own their listing, preview,
install-detail, refresh and plan behavior. The cache is a separate subsystem
with explicit locking and validation.

## Source modules

- `cli.rs` — clap definitions only.
- `main.rs` — parse, dispatch, map `AppError` to process exit codes and JSON.
- `flow.rs` — `App`, `ActionRunner` (`Selection`, `RemovalMode`) and the
  non-interactive command modules under `flow/commands/`.
- `flow/resolve.rs` — explicit-name resolution orchestration and the
  pass-through fallback. `flow/resolve/` holds name parsing/validation
  (`request.rs`), cache evidence and owner scans (`evidence.rs`), key/Flatpak
  matching (`matching.rs`) and pinned/installed/update checks (`owner.rs`).
- `flow/action.rs` — `ActionRunner`, plan description/confirmation, sudo,
  action-guard execution and JSON action reporting.
- `flow/refresh.rs` — cache rebuild orchestration and the sudo policy for
  root-requiring metadata refreshes.
- `flow/report.rs` — JSON action/command result objects.
- `stat.rs` — `CacheHealth`, the one definition of fresh/stale coverage, and
  the shared refresh-stat builder used by synchronous refresh and the picker.
- `updates.rs` — one locked read of the update cache for the full-upgrade
  summary and the `ALL` preview card: filters rows to the enabled backends and
  fresh snapshots, and reports stale, metadata-stale, incomplete or unusable
  state to both consumers.
- `key.rs` — cache-key syntax: generic `backend:repo:scope:name` and Flatpak
  installed/update refs (`flatpak:origin:installation:app:branch:arch`).
- `backend/` — the `Backend` trait (`api.rs`), `Manager` and refresh
  orchestration (`manager.rs`), `Action`/`Plan`/`Preview`/`BackendError`
  types (`types.rs`), `Config`/`GlobalConfig` (`config.rs`) and shared plan
  label/name/command helpers (`util.rs`). `mod.rs` is a re-export surface;
  each backend owns its listing commands, plans, preview and install-detail
  enrichment.
- `cache/` — paths, metadata, locks, action markers/generation, `Snapshot`
  reads and validation, atomic writes, clear and session files. The parent
  `cache.rs` is a re-export surface.
- `picker/` — `FzfProcess`, `PickerSession`, `RefreshWriter`,
  `ReloadController` and signal handling. `picker.rs` orchestrates them.
- `preview.rs` — asks the owning backend for a `CommandSpec` or generated text;
  it no longer matches on backend ids itself.
- `model.rs` — `Package` identity, constructors and metadata accessors.
  `model/backend.rs` holds `BackendId`, `Status`, `BackendStat` and the
  metadata keys; `model/format.rs` holds display, fzf index and
  tab-separated record formatting.
- `util.rs`, `output.rs`, `error.rs` — shared process, formatting, output and
  error utilities.

## Backend contract

`Backend` requires:

- `id` and `is_available`;
- `list_available`, `list_installed` and `list_updates` (a default `list(mode)`
  dispatches to them);
- `plans(action, packages, all, remove_deps)`.

Optional hooks:

- `preview(package, installed) -> Preview` — a `CommandSpec` or generated text;
- `resolve_install_details(packages)` — fill in the version/source the manager
  would use;
- `root_refresh(mode) -> Option<RefreshRequest>`;
- `metadata_note(mode)` and `metadata_failed(mode)`.

Adding a backend:

1. Add a `BackendId` variant.
2. Add a per-backend config struct and populate it in `Config::from_env`.
3. Implement `Backend`.
4. Add one row to `BACKENDS` in `backend/mod.rs`.
5. Add packaging and the matrix/docs updates required by `CONTRIBUTING.md`.

Detection order lives only in the `BACKENDS` table; the final manager order is
still sorted by `BackendId::priority`.

## Cache invariants

- A cache mode is one coherent snapshot: `meta.json` records the index hash,
  record hash, backend statistics and the record-shard manifest.
- `Snapshot::read(mode, Validation::{Index, Records})` takes one mode lock and
  returns partial data plus a coherence verdict. `Snapshot::load` requires
  coherence.
- `Index` validates counts, the index digest and the shard manifest;
  `Records` also parses records and validates their hashes and key equality.
- Generation tokens invalidate a snapshot when an action started a command;
  action markers track running writers.
- `RootLock` locks the cache-root directory inode, which always exists and is
  the single cross-process identity for global changes. `ModeLock` locks a
  persistent `.lock` file in each mode directory: the data files are replaced
  by rename, so locking one of them would split the lock domain. The `.lock`
  file is never removed on unlock; it is deleted only with the mode directory
  during `cache clear`, under the root exclusive lock.
- Both locks are fallible. A filesystem that cannot support advisory locking
  degrades to an unlocked guard; any other failure is surfaced. Shared mode
  readers open an existing `.lock` read-only, so populated read-only caches
  remain readable. If `.lock` is absent and cannot be created because the
  filesystem is read-only, a shared read proceeds unlocked: no writer can
  exist on that mount.
- Writes are atomic (temporary file + rename), and shards are independently
  hashed so same-size corruption is rejected.

## Picker lifecycle

`picker::pick` holds the outer root lock and delegates to `PickerRun`:

- `PickerRun::start` sets up `ReloadController`, `SigintGuard`,
  `PickerSession`, the session file and `FzfProcess`, and handles a Ctrl+C
  that arrives before the picker starts.
- `PickerRun::finish` starts the refresh and `RefreshWriter`, reads fzf's
  selection, handles cancellation/timeout, removes the temporary files and
  builds the final `PickOutcome`.

Cancellation kills the refresh process group, removes the session/snapshot
files, and restores the previous SIGINT disposition before any package action
runs.

## Test layers

- `tests/cli.rs` and `tests/e2e/` — fixture-driven CLI, backend, picker,
  preview, cache and signal tests. `tests/e2e/main.rs` owns shared fixtures;
  scenarios live in `tests/e2e/{cli,cache,backends,picker,preview,signals}.rs`.
- `tests/contract.rs` — JSON action/error/cache shapes, record/index
  round-trips and the exit-code matrix.
- `scripts/arch-metrics.sh` — read-only largest-file/function and duplication
  metrics used during review.
- `tests/common/mod.rs` — temporary pacman databases and fake package
  managers, fzf, sudo and terminals.
- `tests/fuzz_regressions.rs` and `fuzz/` — deterministic regressions and
  libFuzzer targets for untrusted parsers.
- `tests/podman/`, `tests/visual/`, `tests/packaging.sh` — real-container
  matrices. Their shared scaffolding is `tests/lib/matrix.sh`.
- `.github/actions/rust-setup/` — the CI toolchain/cache composite action.
