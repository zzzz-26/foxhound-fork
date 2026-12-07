# Stage 69 — replace the memory architecture, not another shadow optimization

## Decision and rationale

Stage 65–67 standalone ownership did not produce a measured reduction in backing; Stage 67 admitted zero buffers and globally disabled scheduling optimizations. Its native-off control recovered most of the typical frame throughput. Stage 68 finality eliminated only 29 refreshes (458 KiB logical coverage) while performing 14.96 GiB of diagnostic comparisons. Stage 64 demand commitment avoided approximately 509 MiB of unique commitment in the prior engine. These results justify a separate full-engine migration rather than widening the old candidate classifier.

The supplied Larp snapshot (SHA-256 `55985c299020c22f9bed01be41df8000442fc443ad652582caabef654bbcab22`) is the replacement base, not a collection of isolated patches. Source: https://github.com/gamingwithhomie/larp, derived from VIctory. The imported Rust, build files, shaders, locales and tools retain their license and source notices. The prior engine and all history remain on the existing branch. The migration excludes upstream CI automation and user-facing documentation, and replaces the top-level README with migration provenance; the original archive is unchanged. No title files are imported.

## Coupled replacement

| Component | New engine implementation |
|---|---|
| Region ownership | `regions.rs`, `wcheap.rs`, `bufobj.rs`, `streamed.rs`, `finals.rs` |
| Producer events | `larp-game` hook tables, `apps/larp/src/hooks.rs`, `heap_events.rs` |
| Feed and transient upload | `heapfeed.rs`, `staging.rs`, `Host::copy_send`, `Host::behind_copies` |
| Resource selection and view offsets | `shadow.rs`, `descriptor`, `draw.rs`, `byteviews.rs`, `pieces.rs` |
| Mixed ownership/readbacks | `copyback`, `wcheap.rs`, queue and host lifetime paths |
| Backing/residency | `sparse.rs`, `texheap.rs`, `heaps.rs`, `poolheap.rs`, `cardmem.rs`, `hostmem.rs`, `wcdemand.rs` |
| Pipeline/translator | Imported complete Larp implementation, including replacement shaders |

No Stage 55–68 compatibility conditions, certificate cache, or independent WC allocation experiment is active. No old VICTORY_* switch is translated blindly. Foxhound-specific shader, descriptor and scheduling wins are NOT yet merged into this new branch; preserve them in the old branch, then evaluate and reintroduce compatible isolated wins based on matched data. The new branch deliberately includes Larp's loader and settings system rather than attempting ABI-compatible swaps of GPU modules.

## Important limitations

- This imports the actual architecture but does not establish a performance win or prove that most allocations disappear. CPU-accessible allocations, mixed ownership, essential GPU buffers, and some readbacks still exist.
- Larp's `bufobj.rs` explicitly documents a correctness limitation when an allegedly read-only object first receives an unexpected GPU write/copy destination: data may not reach the replacement mirror. Watch departure counters and rendering. Do not ignore these diagnostics or use important saves during experimental runs.
- Larp's heap checks compare announced CPU bytes with a CPU model, not GPU readback. The audit can reveal missing announcements but does not prove GPU correctness. Some differences may be legitimate late or over-wide views. It also retains an additional diagnostic model, so audit mode is not a performance test.
- Larp has a different rendering settings system and DLSS path. The script pins resolution, scale, console, HDR, frame cap, FG and texture detail; it does not claim identical RT, water, ambient, or upscaler implementation. Match rendering settings in the F10 menu where possible and record what cannot be matched.
- The `wcdemand::figures` count charges shared pages to each allocation, unlike Foxhound's Stage 64 unique committed page bitset. Do not compare those figures as identical physical/commit measures.
- Structured logs report tracked resource bytes (not WDDM physical residency) and DXGI usage separately. Cumulative logical bytes are not resident savings; queued feed bytes are not completed transfer bytes.
- Fresh pipeline/translation caches are necessary; do not reuse incompatible Foxhound cache. Use test saves only. The launcher creates a separate data root and does not migrate saves.
- The new engine may need dependencies not present in the offline Cargo cache, and its shader build needs DXC from a Windows SDK (or the `DXC` variable). Source migration, patch applicability and static checks were verified here; Windows PowerShell and Rust compilation/runtime were not available.

## Build and run

Extract the Stage 69 migration package next to the exact original Larp source zip. From PowerShell:

```powershell
cd "$HOME\Downloads\foxhound-stage69"
.\foxhound-stage69-migrate.ps1 -LarpZip "$HOME\Downloads\larp-main (1).zip"
cd D:\Games\foxhound-larp-engine
.\scripts\foxhound-stage69-run.ps1 -GameExe 'D:\path\to\your\game_scarlett_master.exe' -Build
```

The `-GameExe` value is your existing local executable. The build uses `cargo build --locked --profile diag -p larp --features diagnostics` and compiles replacement shaders. Pass `-OfflineBuild` if all Larp dependencies are cached, or `-Release` to build/run the release binary. For existing SDKs, `-DlssDir` and `-AgilityDir` can override the defaults. The script checks the exact archive hash, never resets the original repository, creates and commits a new branch in a separate worktree, and does not push. If migration fails after worktree creation, the new tree is retained for inspection. The original working tree (including uncommitted Stage 68 keyword fix) remains intact. The launcher does not install mods, alter driver profiles, or make system security changes.

`-Mode performance` (default) logs counters without expensive explicit proof checks. After warming caches, benchmark the same route with the same visual settings, duration and diagnostic/release profile as control. Compare time series, not a single six-frame trace. The script defaults to Series X and leaves stream/card budget at engine defaults; only add `-StreamBudget` or `-CardBudget` in a clearly labeled second run. Use `-Mode audit` in a separate short diagnostic run. That enables the three upstream checks; do not compare its RAM or FPS with the normal performance run. Do not run both engines concurrently.

Logs: `%LOCALAPPDATA%\foxhound-stage69\logs\stage69-*.log`. Send the warm diagnostic log and any audit log. Larp's profiler differs from Foxhound's timeline, so do not request the old JSON timeline with a VICTORY_* flag.

## New accounting

- `stage69 backing account`: tracked card/PC bytes; heap free bytes; fed heap, legacy copies, geometry, upload/readback and texture bytes; untagged resources; DXGI local and nonlocal budget and usage (validity separately recorded).
- `stage69 producer object account`: actual object lifetimes, logical capacity, rounded uploaded copies, uploads at first use/unlock/submit, stale and overlapping registrations, and departures classified by reason. Reuses existing diagnostic object walk.
- `stage69 heap feed account`: interval producer events and queued byte counts, excluded GPU-owned ranges, early drops, faulted reads and announcement lock time. Uses existing interval counter snapshot.
- The existing Larp logs additionally report frame time, transfer traffic, heap pressure, demand commitment, and producer/finality details. The new structured lines reuse those snapshots with no new allocations of D3D resources and no extra resource walk or device query.

## Acceptance criteria and follow-up

1. Confirm the actual heap feed is made, object counts/first-use uploads are nonzero, and owner-specific backing and finality are exercised. A successful launch with no owner admissions is not acceptance.
2. Compare matched warm gameplay against Stage 67 native-off and Stage 65 decommit; record median/p95/p99, memory headroom, local and nonlocal usage, visual differences, and copy/readback bytes per frame. Prefer consistent run lengths and repeated routes. Do not conflate tracked bytes, logical capacity and residency.
3. Inspect unexpected departures, missing upload storage, stale/overlaid registrations and audit differences. Any lost writes or mismatches require fixing ownership transition, not suppressing the diagnostics.
4. Retain the new branch only if its actual results support it. Prior Foxhound optimizations can be recovered from Git history and ported into the announcement-driven engine selectively; do not port global submission restrictions or global invalidation epochs.
