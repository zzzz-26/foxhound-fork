# Allocation announcements and WC demand commit (Stage 64)

## Source and scope

Adapted from Larp's GPL-3.0-or-later `streamed.rs`, `finals.rs`,
`wcdemand.rs`, `regions.rs`, `larp-game/src/hooks.rs`, and
`apps/larp/src/hooks.rs`. The supported executable hash and exact function
entry signatures are the same as those in Larp's table. Original title
functions still execute. The legacy shadow path stays active. Stage
55–62 heap feed remains off; Stage 63 PSO residency remains on.

The streaming hooks see physical chunk placements and individual releases,
including small slab and whole-map releases. A bounded, non-overlapping
interval ledger records generations at the GPU alias. Replacements and
partial release invalidate whole old records. Explicit layer writes and
GPU write declarations invalidate candidate finality. Refresh census counts
only ranges completely contained in a recorded live interval, not bytes
actually copied or proven redundant. It is observational and not complete
proof: vertex-editor fills, all physical alias generations, and all CPU
writes are not yet tracked. No finality-driven refresh skip is enabled.

The WC allocator hooks record allocation and free announcements. With the
independent demand switch, the exact raw WC reservation request is made
without MEM_COMMIT. Each suballocation commits its covered pages before
return; out-of-range and failed commits terminate rather than return an
invalid allocation. The exception handler commits only uncommitted pages
in the original reservation on read/write access, not protection/guard
faults on committed pages. Whole release through the intercepted
VirtualFree retires the demand range. No free-time decommit, content
discard, heap size change, native pager replacement, or alias-pool backing
changes are attempted. Logical XMem accounting is unchanged.

`observed_unique_committed_bytes` counts distinct pages whose commitment
this code observed; it is not OS working set or process commit, and other
commit paths can make it an underestimate. `requested_commit_bytes` is
cumulative, including overlap. `unexpected_fault_commits` must be examined
before treating the trial as production-ready. The WC live ledger measures
requested live allocation bytes, not committed pages. Any missing release
coverage invalidates inference, not renderer state.

## Switches and test order

- `VICTORY_STAGE64_LIFECYCLE=1`: streamed and WC announcement census.
- `VICTORY_STAGE64_WC_DEMAND=1`: opt-in reserve/commit trial. Requires both
  WC hooks and successful exception handler registration, then the exact
  reservation tuple. Otherwise the stock commitment path remains active.
- Keep `VICTORY_STAGE55_HEAP_FEED=0` and
  `VICTORY_STAGE62_OBSERVED_WRITES=0`.

Run census-only first, then demand with the same route. Compare process
private bytes, system commit and free RAM, GPU memory, allocation census,
fault commits and gameplay stability. Do not assume the difference between
reserved bytes and observed committed bytes equals actual RAM reclaimed.
Native Rust compilation and Windows runtime validation remain outstanding.

## Follow-up

Port WC creation/lock/unlock/borrowed object release and classify by bind
and access flags. Tie per-resource generations to actual mapping and
submission lifetimes, then adopt finalized-range refresh and single
device-local backing for verified GPU-only classes. Integrate decommit
only after coordinating live allocation pages, existing shadows, texture
provenance, outstanding GPU work and CPU fault behavior. Larp's `bufobj`
fallback can lose a write made by the triggering operation; do not
reproduce that transition.
