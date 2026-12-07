# Canonical heap: observed GPU deltas (Stage 62)

This is a bounded diagnostic continuation, not a production ownership policy.
It is based on the Stage 61 log: the 624-byte RGB32 float SRV was created
successfully; two 165675008-byte complement checks passed; check 3 first
mismatched at heap-relative 93176976 inside an earlier 181984-byte sized UAV
view. That correlation does not prove which list wrote the byte, or whether
the submitted CPU model was correct.

Larp's `heapfeed.rs` and `apps/larp/src/heap_events.rs` distinguish producer
announcements, the frame heap's explicitly card-owned intervals, and named
regions. `docs/faq.md` describes the normal event-driven direct feed. The
ordinary Larp feed does not establish lifetime ownership of every additional
UAV view. Its CPU announcement check is not a GPU readback proof. We retain
Foxhound's strict producer map and typed byte-offset descriptors; no overlapping
resource aliases or driver-profile changes are introduced here.

With `VICTORY_STAGE62_OBSERVED_WRITES=1`, diagnostics plus the existing
Stage 58/60 audit switches are required. At an audit mismatch:

- Require every differing run to be inside recorded non-full/non-tail sized
  UAV coverage of at most 4 MiB per declaration. This is a bounded correlation
  census across recorded lists, not a proof that a particular list executed.
- Re-read on the ordered direct queue and require identical offsets and bytes.
- Retain exact changed ranges (no page rounding), update only the submitted
  model, and log first expected/actual byte, named region, recent overlapping
  CPU producer announcements, and cumulative changed-byte coverage.
- Before issuing any pending CPU upload, compare its intersection with the
  observed-delta ledger to the current submitted model. If the bytes differ,
  stop without recording any of those uploads. Identical bytes can pass.
- Reject explicit CPU accesses to already observed divergent ranges. Existing
  remapping, ownership-map and explicit GPU-write restrictions remain intact.

Metadata is bounded to 4096 merged declaration intervals, 32768 changed
runs, 8 MiB of changed bytes per scan and 8 MiB of cumulative observed
coverage. The last 256 clipped producer announcements are kept for correlation.
The entire original complement is still checked, including previously observed
ranges. An accepted mismatch is not counted as a verified audit. The repeat
readback can double audit traffic for that boundary.

The observed ledger is monotonic for this process. It does not establish
allocation generation, reclamation, CPU read visibility, or actual same-value
GPU stores. Native guest CPU loads can bypass the explicit CPU-access hooks,
and repeated GPU reads cannot validate the submitted model's provenance.
Therefore do not use this run for production, saving progress, or performance
comparisons. A conflict is useful evidence, not a reason to suppress a check.
A production design requires producer lifetime and synchronization proof,
including a coherent fallback for unknown CPU/GPU ownership transitions.
