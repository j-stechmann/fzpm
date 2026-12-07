# fzpm architecture review and refactor plan

Status: proposed
Baseline: `develop` at `70bbb92` (release 0.5.0 merge-back)
Scope decision: behavior-preserving refactor; includes `src/`, tests, packaging
scripts, CI and docs.
Sequencing decision: deduplicate and extract small pieces first; move the cache,
flow and picker boundaries later.

This document records the architectural problems found in the current codebase,
the target structure, and a PR-sized backlog that can be executed one reviewable
change at a time. It is a working plan, not a contract for users.

## Progress log

| Wave | Item | Status | Commit |
|------|------|--------|--------|
| 0.1 | Contract tests | done | `bdcc5e6` |
| 0.2 | Architecture doc | done | `179142a` |
| 0.3 | Architecture metrics script | done | `bdcc5e6` |
| 1.1 | Mode consolidation | done | `ed4c0c7` |
| 1.2 | Package key helpers | done | `f51ff26` |
| 1.3 | Version/extra accessors | done | `09f934c` |
| 1.4 | `CacheHealth` | done | `9d7f51b` |
| 1.5 | Snapshot validation helpers | done | `23d3fe8` |
| 1.6 | Output through `Out` | done | `38d9502` |
| 1.7 | Terminal atomic writer | done | `96df991` |
| 1.8 | Test helper dedupe | done | `f90cb54` |
| 1.9 | Split model into backend/format modules | done | `d589dc8` |
| 2.2 | Backend list dispatcher | done | `b9e41e8` |
| 2.2b | Split pacman scratch sync | done | `0658e91` |
| 2.2c | Split pacman into modules | done | `fee9b0d` |
| 2.4 | Capabilities and refresh requests | done | `4b6ac8c` |
| 2.5 | Preview/details into backends | done | `4007590` |
| 2.5b | Split Flatpak plan construction | done | `68e7a4d` |
| 2.5c | Split Flatpak into parse/plan modules | done | `20ade30` |
| 3.1 | Evidence index + resolve helper | done | `6d0c108`, `1699db0` |
| 3.1b | Split `resolve_unresolved` | done | `e5b090e` |
| 3.1c | Move resolution to `flow/resolve.rs` | done | `201f4da` |
| 3.1d | Split resolution into request/evidence/matching/owner | done | `99c79cd` |
| 3.4b | Split `refresh_and_cache` | done | `270b49b` |
| 3.4c | Split `run_root_refreshes` | done | `603553d` |
| 3.3 | Split flow/commands | done | `f281214` |
| 3.3b | Split `cache_info` | done | `cde6e88` |
| 4.1a | Cache clear/session modules | done | `c0e4b11` |
| 4.1b | `Snapshot` + full cache split | done | `be6cdbf`, `c1de1db` |
| 4.3 | Fallible `RootLock` | done | `dab042a` |
| 5.1 | Picker module split | done | `b5a4f5c` |
| 5.1b | `PickerRun` start/finish split | done | `9015d42` |
| 5.1c | Split `write_refresh_stream` | done | `bbea456` |
| 5.1d | Split `PickerRun::finish` | done | `cdd5e5e` |
| 6.1 | Split tests/e2e.rs | done | `3020dcf` |
| 6.2 | Test scaffolding grouped by module | done | `3020dcf` |
| 6.3 | Shared Podman matrix helpers | done | `d8201aa` |
| 6.4 | CI rust-setup composite action | done | `e1b343f` |
| 6.5 | Docs updated for the refactored layout | done | `581944c` |
| 5.2 | Shared backend-stat builder | done | `0a294f2` |
| 2.1 | Typed `BackendError` | done | `b86c09e` |
| 2.3 | Plan-label/name helpers | done | `2a1005f` |
| 2.6 | Global + per-backend config | done | `16c70bc` |
| 2.7 | Static backend registry; no Custom | done | `595d332` |
| 2.8 | Split backend core into api/config/manager/types/util | done | `65ddf6b` |
| 2.9 | Split apt parsing into `apt/parse.rs` | done | `a43221c` |
| 3.2 | ActionRunner + Selection/RemovalMode | done | `6894393` |
| 3.2b | Split `ActionRunner::run` | done | `32bf45e` |
| 3.5 | Move action execution to `flow/action.rs` | done | `2eb177d` |
| — | All planned waves complete | done | — |

Every completed item passed `cargo fmt --check`, `cargo clippy --locked
--all-targets -- -D warnings` and `cargo test --locked --all-targets`.
The final verification also ran `tests/coverage.sh` (87.31% lines), the
600-second fuzz gate (all 13 targets), the full four-distro Podman and visual
matrices, and every packaging target including Flatpak.

---

## 1. How the system works today

```
main.rs  ──> cli.rs (clap) ──> flow.rs (use-cases)
                                  │
                 ┌────────────────┼─────────────────┐
                 ▼                ▼                 ▼
             picker.rs        flow/refresh.rs    flow/commands.rs
             (fzf, live       (sudo + rebuild)   (list/search/cache)
              refresh)
                 │                │
                 └──────────► backend/mod.rs (Manager, Config, Plan, Backend)
                                  │
                   pacman  aur  flatpak  apt  dnf
                                  │
                              cache.rs (paths, locks, generations,
                              snapshots, shards, sessions, clear)
                                  │
                              model.rs (Package, Status, BackendId,
                              record format, terminal display)
```

Important strengths to protect during the refactor:

- The cache has real integrity invariants: shard manifests, index/record
  hashes, generation tokens, and explicit coherence checks.
- Background refreshes are cancellation-aware and kill their process group.
- Sudo policy is centralized in `sudo.rs`.
- The test layers (unit, e2e, fuzz, podman, visual, packaging) are extensive.

The central structural issue is that `flow`, `cache`, and `model` are each
several modules under one name, and backend knowledge leaks out of `backend/`
into `preview`, `flow/details` and `Manager`. That is why the largest functions
are where they are.

---

## 2. Behavior contract (must not change)

Every phase below keeps the following byte-identical unless a later, explicitly
breaking change is agreed:

- CLI flags, defaults, aliases (`--mode install/remove/update`, backend aliases)
  and exit codes (`0`, `1`, `2`, `100`, `130`).
- Human messages and stdout/stderr routing, including `--json` redirecting
  human output to stderr.
- JSON field sets per path: action result, error object, cancel object. Internal
  construction may be unified; the serialized shape must not change.
- Cache layout: `v11/`, `meta.json`, `index.tsv`, `records/NNN.tsv`,
  `generation`, session/snapshot filenames, `CACHE_VERSION = 11`, record field
  order and `LIST_SEP`.
- Picker behavior: initial list order, ALL-row placement, `reload-sync`
  semantics, SIGINT cleanup, timeout and cancellation flow.
- Backend command lines and user-facing labels.

Characterization tests must pin these before any structural move (Wave 0).

---

## 3. Findings

Line references are against `70bbb92`.

### P0 — Structural problems

| # | Problem | Evidence |
|---|---------|----------|
| 1 | `flow.rs` is a 1,792-line catch-all. `resolve_names` alone is 548 lines and mixes name pinning, cache evidence, corruption checks, Flatpak refs, install-state proof, pass-through and sorting. | `src/flow.rs:691-1238` |
| 2 | `cache.rs` is 2,059 lines with roughly eight responsibilities: paths, file locks, generation/action markers, snapshot read/validation, shard write, session files, pruning and clear. | `src/cache.rs` |
| 3 | Backend knowledge leaks outside `backend/`. `preview.rs` and `flow/details.rs` match on `BackendId` and build pacman/apt/dnf/flatpak commands directly, contradicting the README claim that the rest of the program is backend-agnostic. | `src/preview.rs:69-97`, `src/flow/details.rs:15-18,26-79` |
| 4 | `Manager` hard-codes backend semantics: AUR suppresses pacman sysupgrade, native-before-AUR ordering, Flatpak dot-name heuristic. | `src/backend/mod.rs:500-513,617-656` |
| 5 | `Config` is a god struct with every backend's fields. Adding a backend edits `Config`, `from_env`, `detect`, the `BackendId` enum (five methods), `main.rs` error text and docs. | `src/backend/mod.rs:22-118` |
| 6 | `App` and `Manager` both own a `Config` (`App.config` and `manager.config`), giving two sources of truth that are already used interchangeably. | `src/flow.rs:47-65`, `src/backend/mod.rs:278-283` |
| 7 | `model.rs` is domain model, on-disk record format and terminal rendering (`display`, `source_label`, padding/truncation) at once. | `src/model.rs:341-535` |
| 8 | `main.rs` hand-parses `argv` three times (`json_requested`, `terminal_launch_requested`, `first_positional_is_cache`) around clap, so parsing logic exists in two places. | `src/main.rs:133-205` |

### P1 — Duplicate logic

| # | Duplicate | Locations |
|---|-----------|-----------|
| 9 | The same `full_index` + `available_evidence` reload block is written three times inside `resolve_names`. | `src/flow.rs:787-851`, `867-901` |
| 10 | Backend metadata "note / metadata_stale / failed" logic exists in three forms. | `src/flow/refresh.rs:209-253`, `src/picker.rs:651-675`, `src/cache.rs:1059-1080` |
| 11 | `Manager::is_stale_report` and `is_stale_report_deep` are the same algorithm over two input structs; `metadata_is_stale` and `metadata_is_stale_in` repeat the same loop. | `src/backend/mod.rs:406-470` |
| 12 | Four overlapping snapshot readers: `SnapshotState`, `SnapshotReport`, `CoherentSnapshot`, `UpdateSnapshot`, plus five loaders. | `src/cache.rs:524-718,889-907,1320-1344` |
| 13 | The `match mode { Available/Installed/Updates }` dispatcher is copied verbatim in all five backends. | `pacman.rs:593`, `apt.rs:268`, `dnf.rs:255`, `aur.rs:223`, `flatpak.rs:672` |
| 14 | `plans()` repeats `unique_names` + empty check + label formatting for every action arm. | `pacman.rs:605`, `apt.rs:280`, `dnf.rs:267`, `aur.rs:248`, `flatpak.rs:684` |
| 15 | `root_refresh` guard and request construction repeated; only strings differ. | `pacman.rs:678-691`, `apt.rs:372-383`, `dnf.rs:346-360` |
| 16 | Mode names and aliases are parsed in four places, and `ListKind` is a 1:1 clone of `Mode`. | `cache.rs:29-41`, `util.rs:11-18`, `main.rs:333-382`, `flow/commands.rs:18-33` |
| 17 | Version display (`from -> to`, `?`) computed in both `Package::display` and `selection_table`. | `model.rs:357-395`, `picker.rs:831-851` |
| 18 | Flatpak branch and App ID are retrieved by scanning `extra` string keys in three modules. | `model.rs:311-314`, `backend/flatpak.rs:869-875`, `preview.rs:104-110` |
| 19 | Package cache keys are built and parsed ad hoc across modules. | `flow.rs:1245-1288`, `cache.rs:1657-1668`, `backend/mod.rs:357-364`, `pacman.rs:484`, `flatpak.rs:42-47`, `backend/mod.rs:661-671` |
| 20 | Atomic write logic duplicated in `terminal.rs` instead of reusing the cache writer. | `terminal.rs:223-240` vs `cache.rs:1209-1252` |
| 21 | Test helpers duplicate each other (`write_script` vs `TestEnv::script`; two fake-fzf factories). | `tests/common/mod.rs`, `tests/e2e.rs:80-90` |

### P2 — Design smells

| # | Smell | Evidence |
|---|-------|----------|
| 22 | Stringly-typed backend errors: `Backend::list/plans` return `Result<_, String>`, then `Manager` string-matches the message to decide whether to prefix it. | `backend/mod.rs:219-231,643-652` |
| 23 | Two JSON schemas: error output is `{success,error,exit_code}`, action output is a different `JsonResult`. | `main.rs:207-227` vs `flow/report.rs:85-113` |
| 24 | Five output channels: `Out`, `outln!`, `safe_print`, raw `eprintln!/print!`, `replay`; code also branches on `app.opts.json` instead of `Out`. | `output.rs`, `flow/commands.rs:209-222`, `main.rs`, `preview.rs`, `flow/refresh.rs:451-461` |
| 25 | Boolean blindness and long parameter lists (`run_action` has six parameters; `write_refreshed` and `write_cache_at_locked` have seven; `keep_failed`, `explicit`, `installed`, `updates_only`, `names_only`, `require_installed`). | `flow.rs:1432`, `cache.rs:818,982`, `picker.rs:577`, `flow.rs:602` |
| 26 | Stringly-typed metadata bag `extra: Vec<(String, String)>` with keys such as `"Branch"`, `"App ID"`, `"Base package"` and `"Install date"`, queried by string equality. | `model.rs:220-221` and backends |
| 27 | Silent lock degradation: `RootLock::acquire` returns an unlocked guard on error, and only `refresh_and_cache` checks `is_locked`. | `cache.rs:321-326`, `flow/refresh.rs:50-55` |
| 28 | Closed enum with duplicated ordering: `BackendId::priority`, registration order and `primary_backend` each encode precedence; `BackendId::Custom` is unreachable in practice but handled in every match. | `model.rs:124-139`, `backend/mod.rs:304-320,500-513` |
| 29 | Global mutable state: env-based `Config::from_env`, on-disk generation, thread-local cancel; unit tests use `unsafe { set_var }` and serialize on a mutex. | `backend/mod.rs:41-101`, `cache.rs:1729`, `cancel.rs:120-142` |
| 30 | Scattered magic exit codes (`1`, `2`, `100`, `130`) with no shared type. | `main.rs`, `flow.rs`, `backend/dnf.rs:131`, `picker.rs:421-422` |
| 31 | `Arc<dyn Backend>` but no registry: every addition edits a fixed list, so the abstraction only buys dynamic dispatch. | `backend/mod.rs:286-320` |
| 32 | Monolithic tests: `tests/e2e.rs` is 8,064 lines and `tests/cli.rs` 2,385; pty and signal scaffolding is re-implemented inline. | `tests/e2e.rs:3175-3395` |

### File and function size at baseline

- Largest source files: `cache.rs` 2,059 lines, `flow.rs` 1,792, `flatpak.rs`
  1,038, `pacman.rs` 1,026, `picker.rs` 986.
- Largest functions: `resolve_names` 548 lines, `write_refresh_stream` 184,
  `pick` 179, `flatpak::plans` 175, `pacman::sync_scratch` 136,
  `refresh_and_cache` 125, `run_root_refreshes` 113, `cache_info` 100,
  `run_capture_env` 99, `cache::clear` 96, `run_action` 93.
- Test files: `tests/e2e.rs` 8,064 lines, `tests/cli.rs` 2,385,
  `tests/common/mod.rs` 404.

---

## 4. Target structure

Keep one crate (the fuzz harness depends on `fzpm::...`), but split by
responsibility:

```
src/
  main.rs              thin: parse -> dispatch -> map error to exit code / JSON envelope
  cli.rs               clap types only; Mode/RefreshPolicy as ValueEnum
  app/                 use-cases; no raw backend command knowledge
    context.rs         App { config, manager, out, opts } with one Config owner
    install.rs update.rs remove.rs list.rs search.rs cache.rs
    resolve/           NameRequest, EvidenceIndex, OwnerScan, flatpak refs, pass-through
    execute.rs         Plan -> process -> JsonCommand
    confirm.rs
    report.rs          one internal JSON envelope, existing shapes preserved
  domain/
    package.rs         Package, PackageKey, Status, version label
    backend_id.rs      BackendId and capabilities (no Custom)
    stat.rs            BackendStat, CacheHealth/Freshness
    plan.rs action.rs refresh.rs
  backend/
    mod.rs             Backend trait (typed errors), static registry table
    config.rs          GlobalConfig + per-backend config structs
    preview.rs         CommandSpec returned by backends
    pacman.rs aur.rs apt.rs dnf.rs flatpak.rs
  cache/
    mod.rs paths.rs meta.rs lock.rs read.rs validate.rs write.rs
    action.rs clear.rs session.rs
  picker/
    mod.rs session.rs fzf.rs refresh_writer.rs reload.rs signals.rs
  preview/  mod.rs card.rs command.rs
  platform/ terminal.rs sudo.rs cancel.rs process.rs output.rs
  util.rs
```

### Key internal types

These types do most of the deduplication work. Signatures are illustrative;
exact fields can follow the existing code.

```rust
// domain/backend_id.rs
pub enum BackendId { Pacman, Aur, Flatpak, Apt, Dnf }
impl BackendId {
    pub fn parse(&self, value: &str) -> Option<Self>;      // aliases preserved
    pub fn parse_canonical(&self, value: &str) -> Option<Self>;
    pub fn capabilities(&self) -> Capabilities;            // priority, is_native, covers_sysupgrade
}

// domain/package.rs (or cache::key first, newtype later)
pub struct PackageKey(String);
impl PackageKey {
    pub fn make(backend: BackendId, repo: &str, scope: &str, name: &str) -> Self;
    pub fn make_flatpak(origin: &str, installation: &str, app: &str, branch: &str, arch: &str) -> Self;
    pub fn parse(&self, raw: &str) -> Option<Self>;
    pub fn backend(&self) -> Option<BackendId>;
    pub fn name(&self) -> Option<&str>;
    pub fn flatpak_parts(&self) -> Option<FlatpakRefParts>;
}

// domain/stat.rs
pub struct CacheHealth { /* coherent, generation_stale, stats */ }
impl CacheHealth {
    pub fn is_fresh(&self, backend: BackendId) -> bool;
    pub fn metadata_is_stale(&self, backend: BackendId) -> bool;
    pub fn coverage(&self, backends: &[BackendId]) -> Coverage; // Full | Partial | None
    pub fn is_stale_for(&self, backends: &[BackendId]) -> bool;
}

// cache/read.rs
pub enum Validation { Index, Records, Deep }
pub struct Snapshot { pub meta: CacheMeta, pub index: Vec<IndexEntry>, pub packages: Option<Vec<Package>> }
impl Snapshot {
    pub fn load(mode: Mode, validation: Validation) -> Option<Self>;
    pub fn update() -> Option<Self>;
}

// backend/mod.rs
pub enum BackendError { /* typed variants */ }
pub trait Backend {
    fn caps(&self) -> Capabilities;
    fn list_available(&self, sink: &mut dyn FnMut(Package)) -> Result<usize, BackendError>;
    fn list_installed(&self, sink: &mut dyn FnMut(Package)) -> Result<usize, BackendError>;
    fn list_updates(&self, sink: &mut dyn FnMut(Package)) -> Result<usize, BackendError>;
    fn refresh_spec(&self, mode: Mode) -> Option<RefreshSpec>;
    fn preview(&self, package: &Package) -> Option<CommandSpec>;
    fn resolve_install_details(&self, packages: &mut [Package]);
    fn plans(&self, request: &PlanRequest) -> Result<Vec<Plan>, BackendError>;
}
```

`CacheMeta::validate()` owns the count/hash/manifest invariants. `Mode`
implements `Display`, `FromStr` and clap `ValueEnum`, with one alias table that
keeps `install`/`remove`/`update`.

---

## 5. Refactor backlog

Rules for every item:

- One PR per row, branched from `develop` as `refactor/<slug>`.
- One logical change per PR; no unrelated cleanup.
- Behavior-preserving: no message, JSON field, exit code, cache byte or command
  line changes unless the row says so.
- `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings` and
  `cargo test --locked --all-targets` on every PR.
- Full suite before merge, per `CONTRIBUTING.md`.

### Wave 0 — Safety net

| PR | Work | Acceptance |
|----|------|------------|
| 0.1 | Contract tests: JSON success/error/no-op/dry-run/declined/cancelled for install/update/remove; cache info/refresh/clear; stale-cache and resolve errors; exit-code matrix; record/index/meta round-trip. | Pass on unchanged `develop` |
| 0.2 | Add `docs/architecture.md` with boundaries and invariants; add re-export shims for fuzz-facing items. | `cargo test --all-targets` and fuzz build |
| 0.3 | Add `scripts/arch-metrics.sh` (max file/function size, direct-output count, duplicate match count) as a review aid only. | Script runs read-only |

### Wave 1 — Mechanical dedupe

| PR | Problem removed | Work |
|----|-----------------|------|
| 1.1 | `ListKind`, `parse_mode_name`, `cache_modes`, alias drift. | `Mode: Display + FromStr + ValueEnum`; one alias table preserving `install/remove/update`; delete `ListKind`; `main.rs` uses `Mode`. |
| 1.2 | Ad-hoc key parsing in `flow`, `cache`, `Manager`, backends. | Add `domain::key` helpers (`parse_key`, `key_backend`, `key_name`, `flatpak_key_parts`, `make_key`, `make_flatpak_key`) and migrate call sites. A `PackageKey` newtype can follow if tests allow. |
| 1.3 | Version label and `extra` key scans. | `Package::version_label()`, `branch()`, `app_id()`, `installation()`; use in `display`, `selection_table`, preview and flatpak. |
| 1.4 | Duplicate freshness/metadata logic. | `domain::stat::CacheHealth` with `is_fresh`, `metadata_is_stale`, `coverage`, `is_stale_for`; migrate `Manager`, `flow`, `picker`, `cache`. |
| 1.5 | Four snapshot readers and five loaders. | `cache::Snapshot::load(mode, Validation)` and `Snapshot::update()`; preserve every validation rule. |
| 1.6 | Multiple output channels. | Route human output through `Out`; add `Out::json_mode()`; keep streams and schemas identical. |
| 1.7 | Duplicated atomic write in terminal. | Reuse `cache::write_atomic` / `write_json_atomic`. |
| 1.8 | Duplicated test helpers. | Single helpers in `tests/common/mod.rs`. |

Exit: duplicate items 9-21 are gone or isolated; no behavior change.

### Wave 2 — Backend boundary

| PR | Work | Acceptance |
|----|------|------------|
| 2.1 | Replace `Result<_, String>` with `BackendError`; preserve exact text and the "already names backend" prefix rule. | Backend error tests unchanged |
| 2.2 | Required `list_available/installed/updates` with a provided `list(mode)` dispatcher. | Five duplicate `match` blocks deleted |
| 2.3 | Add `PlanBuilder` for empty-name handling and labels. | Labels byte-identical |
| 2.4 | Add `capabilities()` and `refresh_spec(mode)`; remove Manager AUR/native special cases. | `Manager::plans` and `primary_backend` simplified |
| 2.5 | `Backend::preview` and `resolve_install_details`; delete `match BackendId` in `preview` and `details`. | Preview output identical |
| 2.6 | Split `Config` into `GlobalConfig` + per-backend configs; `App` keeps the only shared reference. | `Config` stops growing per backend |
| 2.7 | Single `BACKENDS: &[BackendFactory]` table; remove `BackendId::Custom`. | Adding a backend means one file, one registry row, one enum variant, packaging and docs |

### Wave 3 — Decompose `flow.rs`

| PR | Work |
|----|------|
| 3.1 | Extract `resolve_names` into `app/resolve/`: `NameRequest`, `EvidenceIndex` (loaded once with `reload()`), `OwnerScan`, `installed_proof`, `flatpak_ref`, `pass_through`. Removes the three duplicate reload blocks. |
| 3.2 | Extract `run_action` into `ActionRunner`; replace `all`/`remove_deps` booleans with `Selection`/`RemovalMode` enums. |
| 3.3 | Split `flow/commands.rs` into `list`, `search`, `cache_info`, `cache_refresh`, `cache_clear`. |
| 3.4 | Move refresh orchestration to `app/refresh.rs` with a `RefreshPlan` value. |

Exit: no `app/` function over roughly 100 lines.

### Wave 4 — Decompose `cache.rs`

| PR | Work |
|----|------|
| 4.1 | Mechanical split into `paths`, `lock`, `meta`, `read`, `validate`, `write`, `action`, `clear`, `session`; re-exports preserve the API. |
| 4.2 | `CacheMeta::validate()` owns count/hash/manifest invariants; delete repeated checks. |
| 4.3 | `RootLock::acquire` returns `Result`; callers hold the lock or warn explicitly on degradation. |
| 4.4 | Route every read through `Snapshot`. |

Exit: no cache file over roughly 400 lines; freshness and coherence defined in
one place.

### Wave 5 — Picker and preview

| PR | Work |
|----|------|
| 5.1 | Split `picker.rs` into `PickerSession` (files/cleanup), `FzfProcess` (spawn/IO), `RefreshWriter` (stream/cache), `ReloadController` (socket/snapshot), `signals`. |
| 5.2 | Add `BackendStatBuilder` shared by synchronous refresh and the picker stream (removes triplicate note logic). |
| 5.3 | Preview rendering driven by `CommandSpec`; `all_card_text` uses shared `render_argv`. |

Exit: `pick` and `write_refresh_stream` under roughly 100 lines each.

### Wave 6 — Tests, packaging, CI and docs

| PR | Work | Validation |
|----|------|------------|
| 6.1 | Split `tests/e2e.rs` into `tests/e2e/{cli,cache,backends,picker,preview,signals}.rs`; do the same for `tests/cli.rs` if warranted. | `cargo test --all-targets` |
| 6.2 | Move pty/signal/shell scaffolding into `tests/common`; delete inline copies. | same |
| 6.3 | Deduplicate packaging scripts (`podman/`, `visual/`, `packaging/`) with shared container helpers and shellcheck annotations; no build or install behavior change. | `tests/packaging.sh`, `tests/podman/run.sh`, `tests/visual/run.sh` |
| 6.4 | CI: composite action for toolchain and cache; keep matrices identical. | CI green |
| 6.5 | Docs: README "Adding a backend", CONTRIBUTING, `tests/*/README.md`, `docs/architecture.md`. | review |

Packaging and CI land last and separately because they are release-critical.

---

## 6. Guardrails and success metrics

- `src/` functions at or under roughly 100 lines; files at or under roughly 600.
  Current status: met — largest source file is `flow.rs` at 595 lines and the
  largest function is `run_capture_env` at 99 lines (`scripts/arch-metrics.sh`).
- Adding a backend touches only its backend module, one registry row, one
  `BackendId` variant, packaging and docs.
- Exactly one definition each for package-key parsing, version label, cache
  freshness, metadata notes and snapshot validation.
- Exactly one user-facing output path; one internal JSON construction path.
- Zero behavior change in cache format, CLI, JSON fields, exit codes and
  messages during Waves 0-5.
- A read-only metrics script reports file size, function size and the counts of
  known duplicate patterns so reviews can see progress.

## 7. Risks and non-goals

- Highest risk: freshness/generation semantics (`Manager::is_stale*`,
  `write_refreshed`, `ActionGuard`) and picker SIGINT/cleanup. Do these after
  characterization tests and the smaller extractions.
- Fuzz API: keep re-exports or update `fuzz/fuzz_targets/*` in the same PR that
  moves a parser.
- MSRV 1.88 and edition 2024: no new dependencies; split modules instead of
  rewriting algorithms.
- Non-goal: changing the cache version/format, CLI surface or packaging layout.
- Non-goal: rewriting backend parsers; they are already well tested and fuzzed.
- Non-goal: changing the serialized JSON schema or any user-facing message.

## 8. Suggested first PRs

1. Wave 0.1 contract tests, to freeze the behavior being preserved.
2. Wave 1.1 mode consolidation, the smallest change that proves the workflow and
   removes `ListKind` and alias drift.

## Appendix: verification commands

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
tests/coverage.sh
FZPM_FUZZ_SECONDS=600 tests/fuzz.sh
tests/podman/run.sh
tests/visual/run.sh
tests/packaging.sh
# or all of the above, in parallel, with:
FZPM_FUZZ_SECONDS=600 tests/suite.sh
```
