# Stage 68 — producer generations on the existing backing

## Decision and evidence

Stage 67 native-on admitted zero standalone objects. The native-off run
used the same executable and restored the prior scheduling path. The six
Present intervals were 503.116 ms on and 413.812 ms off. Recorded relay gate
coverage was 188.486 ms on and zero off; those gates overlap GPU work and
are not additive wall time. The control still reported significant memory
pressure. Its last lifecycle census recorded 1,748,556 WC refreshes covering
391,938,295,548 logical bytes and 18,532 streamed refreshes covering
12,441,540,780 logical bytes. These are not PCIe transfer measurements.
Different scenes and sampling windows prevent attribution of exact FPS deltas.

Rejected designs:

- More standalone admission exclusions: no useful admissions in Stage 67,
  and global restrictions on split submission/card steps imposed a cost even
  with no native resources.
- A broad mixed-ownership heap: earlier audit failures show that declarations
  alone do not establish its ownership boundaries.
- Blindly dropping the CPU twin of a resource: existing copy, readback and
  versioned-prelude consumers still use it. A safe replacement must have
  producer upload ordering and real backing lifetime ownership, not just a
  descriptor alias or a delayed fallback after a write has already occurred.

Instead, port the **producer lifetime mechanism** from Larp `finals.rs`,
`streamed.rs`, `wcheap.rs` and the read-only classification from `bufobj.rs`
(GPL-3.0-or-later). Keep the existing shader-facing backing, descriptor shape,
queue scheduling and upload retirement. No new persistent GPU buffer is
created. The old Stage 65–67 experiment is retained for reproduction only;
all Stage 68 profiles disable it and the canonical heap feed.

## Implementation

- Separate streamed lifetime from finality: a GPU/layer write revokes the
  producer certificate without counting a false allocation release. Each
  placement has a unique generation; remapping and release revoke it.
- Use Larp's exact-image `tex_unlock` signature alongside existing creation,
  lock, placement, release and allocator hooks. Only allocator-proven owned
  WC buffers without GPU-write/readback/texture binds can publish finality.
  Initial-data creation and paired mode-2 write locks publish exact bytes.
  While another lock on the object overlaps, no final range is published.
  Unmatched/ambiguous events and registry overflow fail closed.
- Range checks reject unrelated addresses before lifecycle mutexes. Stage
  68 does not run the previous standalone candidate census.
- A bounded thread-local cache holds metadata only (256 entries per thread).
  A proof is tied to the existing Shadow identity, its content revision,
  exact contained interval, fault epoch and producer generation. A new
  backing cannot inherit a proof. Eligibility excludes previously GPU-written
  shadows, pending writes, in-place resources, mapped windows, retained-card-
  word modes and explicit upload checking. Existing card/tile ownership and
  dirty publication stay unchanged.
- The first proof is seeded only after a normal legacy refresh and exact
  comparison against resident backing. An absent tile or unreadable byte
  cannot seed a proof. No legacy write-watch stamps are advanced by a skip.
- Layer write notifications, CPU access, resource reuse/release, GPU-write
  declarations and both mapped aliases revoke producer finality. Guard fault
  handling only changes an atomic cache epoch; no extra lock in the handler.
- Audit mode never suppresses a refresh. Skip mode requires a matching
  certificate and rechecks every 64th proposed hit in each class. A verified
  repeat mismatch stops skip mode; audit mode revokes the certificate and
  continues on the legacy path. All comparison work is capped at 32 MiB of
  title bytes per frame, with a 64 KiB scratch vector per active thread.
  If a required check has no budget, the refresh proceeds normally.

## Profiles and evidence gate

Use the exact same diagnostic binary for all profiles. Fast-control disables
producer finality but includes the range-filter and lifetime bookkeeping
changes. Audit enables producer tracking without skipping, and is not a
performance benchmark. The skip trial is separate: use only after a clean
representative audit, with actual repeat hits and no repeat mismatches. Do
not use the trial for important saved progress. Compare the same route and
warm caches; retain the native-off control's scheduling switches.

`stage68 producer finality census` reports `creates`, `unlocks`, `stream_hits`,
`stream_bytes`, `wc_hits`, `wc_bytes`, `checks_ok`, `checks_failed`,
`repeat_mismatch`, `seed_failed`, `budget_refused`, `skips`, `skipped_bytes`,
`fault_epoch`, `seeded`, open lock counts and registry invalidity. Hit bytes
are logical candidate coverage, and skipped bytes are logical bypassed
refresh coverage, not actual physical transfers saved. Seed failures differ
from mismatches of previously verified resident bytes. The Stage 29 trace
and existing CPU refresh counters remain necessary to establish improvement.

## Limits and next architecture

This is not a complete port of Larp's GPU-only backing or CPU-produced
object upload subsystem. It does not remove the existing CPU mirror, nor
prove that the title cannot write without a hooked event. Sampled validation
cannot establish completeness; the full audit is a diagnostic gate, not a
proof of future correctness. Only whole requests contained in a single
producer interval, between 4 KiB and 8 MiB, participate. Other requests and
GPU-card prelude paths remain as before. Fault epochs may conservatively
invalidate unrelated proofs. Generation checks cannot replace the title's
normal producer/consumer synchronization.

A future allocation-native upload path should use these producer boundaries
with immutable upload slices and queue-local dependencies, then release
persistent staging only when every descriptor and copy path can use the
same versioned resource. Do not globally serialize the renderer to do so.

Validation in the patch preparation environment: source review, clean git
application and independent randomized metadata/range models. Native Rust
compilation and Windows GPU runtime testing remain outstanding.
