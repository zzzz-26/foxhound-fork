# Hot pipeline residency and reclaimable speculative PSOs

Stage 63 follows the Larp v1.1.11 memory strategy (GPL-3.0-or-later), in
particular `docs/faq.md`, `docs/environment-variables.md`,
`crates/larp-gpu/src/pipeline/make.rs`, `created.rs` and `blobs.rs` in the
reviewed archive. Larp reports roughly 11.7 GB held by about 95,000 graphics
PSOs in a different run. This is not a measured saving in Foxhound. The
Stage 62 feed-off control reported only 2,050 made and 960 loaded host
pipelines, 1,508 static-sampler bypasses and 542 library refusals. Counts
are cumulative calls, not an exact census of distinct live PSOs. The same
control ran to a normal shutdown, with 9,903 MiB local GPU use, 7,661 MiB
shared GPU use, and 585 MiB free physical RAM at the last memory sample.
The canonical heap remains disabled for this experiment.

## Design

Foxhound already records asked pipeline keys with run ages and has an
opt-in per-PSO disk cache. Use that history rather than a second key file.
`VICTORY_STAGE63_HOT_PSO=1` only queues ordinary speculative graphics PSOs
asked for in the last two runs by default. Existing compute, screen/bake,
and first-scene priority rules are unchanged. `VICTORY_EARLY_ALL=1`
allows bounded speculative warming; it is not evidence that a pipeline
is hot. The offline warm tool is unaffected.

A worker may create an ordinary graphics PSO but, until an actual draw
asks for it, holds it in separate stock with a weak owner reference.
`QUEUE` serializes publication, first ask, eviction and reset to
NOT_QUEUED. First ask transfers the object to the existing immutable
OnceLock, which supplies borrowed references to command recording; no
published PSO is evicted. A worker racing an ask publishes its result.
The memory guard can defer a queued but unasked job before creation, or
release a successful unasked creation before publishing it. If a driver
blob cannot be stored or loaded, the existing ordinary creation path
remains available on demand. This can introduce first-use compilation
hitches, particularly for static-sampler pipelines, and must be measured.

`VICTORY_STAGE63_HOT_LIMIT` bounds the number of speculative resident PSOs
(default 1024, max 8192; 0 disables their retention). It is a count cap,
not a byte cap. Active compilation and already-requested PSOs are not
included. `VICTORY_STAGE63_HOT_RUNS` sets the recent-use window (1..32,
default 2). A maintenance thread samples actual current Windows commit
and free physical RAM every 250 ms. Below 4 GiB commit or 1 GiB physical
headroom it stops retaining and drains unasked stock. Reopening requires
5 GiB commit and 1.5 GiB physical headroom. Dead owner entries are removed
even without pressure. Driver object destruction is outside the queue
lock and off the submission path (host sweep fallback if thread creation
fails). The guard is advisory: memory can change between samples and
required allocations are never denied by this policy.

The existing Stage 46 per-PSO cache can be enabled independently; it
validates cached blob identity and payload, falls back to ordinary
creation, and preserves the NVIDIA static-sampler bypass. Do not force
static sampler library reuse. Existing cache recipes and history are
preserved; no cache deletion. The existing `VICTORY_DROP_DXIL=1` switch
can separately release reloadable translated bytecode. In the control
run the reported translated-code population was only about 108 MB, so
it is not the main multi-GB opportunity. No new PSO blob format, license
change, runtime ABI change, or canonical heap ownership relaxation.

## Test and measurement

Run `cargo test --locked -p victory-gpu --lib --features diagnostics stage63_ -- --nocapture`.
Use a matched feed-off route, with the same diagnostic or release build
mode and caches warmed; compare cold launch and second launch separately.
Test stock-only against the Stage 62 control, then stock plus native
per-PSO blobs and DXIL release. Inspect `stage63 hot pipeline stock`
(held, peak, stocked, promoted, deferred, released, evicted), pressure
transitions, per-PSO cache hits/refusals and first-use wait/drop reports.
Record peak and final process private bytes, OS commit/free physical RAM,
local/shared GPU use, frame-time distribution, texture failures and world
entry. A PSO count alone cannot estimate driver memory saved. No claims
of native execution or memory savings until Windows testing.

## Remaining work

Used PSOs are pinned by the existing borrowed-reference API; reclaiming
those needs explicit ref-counted recording lifetime and fence retirement.
Larp's separate streamed-resource finalization, sparse residency, texture
allocation and direct graphics heap feed remain independent integration
projects. Do not use diagnostic GPU-write observations as permanent
ownership declarations.
