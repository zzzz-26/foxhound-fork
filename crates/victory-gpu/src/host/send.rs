//! What goes up to copies in the card's memory goes up as it was when its
//! submission was prepared (`VICTORY_SEND_OWN`, on by default; `0`: as
//! before).
//!
//! The sends were copies out of the copies' CPU sides, which the card makes
//! when it comes to the submission. By then later submissions are prepared
//! (two frames of them with `VICTORY_RELAY`), and their refreshes have
//! written the same CPU sides: the earlier submission's shaders then read a
//! later one's bytes. For what the title's CPU writes that is as on the
//! console (it does not write what the card still reads). But the title's
//! own buffer copies are commands in its lists, and those are done by us
//! when a submission is prepared: "a value to a buffer, a draw that reads
//! it" in one submission and the same with another value in the next is
//! ordinary, and both draws read the second value.
//!
//! So each submission's bytes are taken out of the CPU sides into memory of
//! the submission's own when they are taken from the dirty lists, and the
//! card copies them from there. Runs of a few words, which a refresh that
//! sends only what changed makes many of, go as pairs of offset and value,
//! stored by one dispatch per copy; the others as a copy each.

use super::*;
use crate::shadow::Shadow;

pub(super) fn own() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_OWN").is_none_or(|v| v != "0"))
}

/// Runs up to this many bytes go as pairs.
const SHORT: usize = 256;

/// Whether a run of `len` bytes at offset `at` of a copy goes as pairs.
fn short(at: usize, len: usize) -> bool {
    len <= SHORT && at.is_multiple_of(4) && len.is_multiple_of(4)
}

/// Whether a run of `len` bytes at offset `at` of a copy in the card's memory
/// is no copy command of its own, but pairs of one dispatch.
pub(crate) fn goes_as_words(at: usize, len: usize) -> bool {
    own() && short(at, len)
}

/// Whether the title's bytes that go in under flights' writes
/// (`Shadow::merge_under_writes`) go in by whole words
/// (`VICTORY_UNDER_WORDS=0`: by the bytes that changed, as before).
///
/// By bytes nearly every run (a float's three low bytes) was a copy command
/// of its own, and a submission with more than 4,096 of them stood until the
/// flights had landed: 4 to 14 ms of a steady frame (session play-1125-0203:
/// "more changed runs than a submission sends up"), for some 20 KB. Whole
/// words are pairs of one dispatch, and are not counted.
///
/// A word is taken to be the title's or the shaders', not shared: where the
/// title changed a byte of a word of which a flight's shader writes another
/// byte, that byte is as it was before the flight. The landing rests on the
/// same ([`crate::shadow::exact_back`]).
pub(crate) fn words_under() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| own() && std::env::var_os("VICTORY_UNDER_WORDS").is_none_or(|v| v != "0"))
}

const SCATTER: &str = crate::shader_sources::SEND_SCATTER;

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

fn pass(host: &Host) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let code = compile(SCATTER, windows::core::s!("main"), windows::core::s!("cs_5_1")).ok()?;
        // SAFETY: the code lives through the calls; the root signature is
        // inside it.
        unsafe {
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).ok()?;
            let pso: ID3D12PipelineState = host
                .device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
                .ok()?;
            name(&pso, || "victory: changed words sent to the card".into());
            Some(Pass { root, pso })
        }
    })
    .as_ref()
}

/// Memory a submission's sends come from, mapped.
pub(super) struct Memory {
    buffer: ID3D12Resource,
    data: usize,
    gpu: u64,
    size: u64,
    returned_ms: u64,
}

// SAFETY: a D3D12 object (free-threaded) and its mapping, with one owner.
unsafe impl Send for Memory {}

/// What submissions that have run gave back.
static SPARE: Mutex<Vec<Memory>> = Mutex::new(Vec::new());

/// At most this much is kept (of the card's memory, with [`on_card`]).
fn kept() -> u64 {
    if on_card() { 256 << 20 } else { 768 << 20 }
}

/// Whether the memory lies in the card's memory, written by the CPU through
/// the bus (`VICTORY_SEND_BAR=1`): the copies on the card's drawing queue, which
/// nothing overlaps, then cross no bus. In a captured frame they took 5.4 ms of
/// the card's 30 (342 copies), and take 0.4 this way; but filling it takes the
/// submitting thread 8-9 ms a frame instead of 3 (73-93 MB, run card-3 against
/// card-1), so it is a loss while the card waits for that thread: off by
/// default.
fn on_card() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_BAR").is_some_and(|v| v == "1"))
}

/// Whether submission send buffers use CPU write-back (`L0`) memory instead of
/// write-combined upload memory (`VICTORY_SEND_WB=1`; off by default). Large
/// send buffers (16–64 MiB) can evict hotter CPU working sets from L3 when
/// write-back cached, so write-combined upload memory remains the default.
fn writeback() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_WB").is_some_and(|v| v == "1"))
}

fn sized() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_SEND_SIZED"))
}

fn send_capacity(size: u64, sized: bool) -> Option<u64> {
    let size = size.max(if sized { 64 << 10 } else { 8 << 20 });
    const STEP: u64 = 256 << 20;
    if size <= STEP { size.checked_next_power_of_two() } else { size.div_ceil(STEP).checked_mul(STEP) }
}

// Large requests need contiguous backing, but do not need a power-of-two
// resource size. Keep the small reuse classes; round large requests more
// finely to reduce stranded upload memory and the size of later releases.
fn stage54_tight_send() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE54_TIGHT_SEND"))
}
fn tight_capacity(size: u64, sized: bool) -> Option<u64> {
    const MIB: u64 = 1 << 20;
    if size <= 64*MIB { return send_capacity(size,sized); }
    let step=if size <= 256*MIB { 16*MIB } else { 64*MIB };
    size.div_ceil(step).checked_mul(step)
}
static STAGE54_TIGHT: [AtomicU64; 3] = [const {AtomicU64::new(0)};3];

// Requested/assigned bytes and allocation/cache reuse counts. Live capacity
// includes both in-flight immutable sends and completed cached sends.
use std::sync::atomic::AtomicU64;
static SIZED_STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static SEND_LIVE: AtomicU64 = AtomicU64::new(0);
static SEND_PEAK: AtomicU64 = AtomicU64::new(0);

impl Drop for Memory {
    fn drop(&mut self) {
        if sized() { SEND_LIVE.fetch_sub(self.size, Ordering::Relaxed); }
    }
}

fn take_spare(size: u64, max: u64) -> Option<Memory> {
    let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
    let fit = spare.iter().enumerate().filter(|(_, m)| size <= m.size && m.size <= max)
        .min_by_key(|(_, m)| m.size).map(|(i, _)| i)?;
    Some(spare.swap_remove(fit))
}

fn memory(host: &Host, needed: u64) -> Option<Memory> {
    let mut phase = crate::timeline::span("send: capacity and pressure");
    let on = sized();
    let original = send_capacity(needed, on)?;
    let capacity = if stage54_tight_send() { tight_capacity(needed,on)? } else { original };
    // Under pressure, prefer an already-committed large buffer to a new
    // allocation. Otherwise keep large classes available for large sends.
    let max = if !on || crate::residency::pressured() { u64::MAX } else { capacity.saturating_mul(2) };
    let note = |m: Memory, reused: bool| {
        if on {
            SIZED_STATS[0].fetch_add(needed, Ordering::Relaxed);
            SIZED_STATS[1].fetch_add(m.size, Ordering::Relaxed);
            SIZED_STATS[if reused { 3 } else { 2 }].fetch_add(1, Ordering::Relaxed);
        }
        m
    };
    phase.next("send: spare upload lookup");
    if let Some(m) = take_spare(needed, max) { return Some(note(m, true)); }
    phase.next("send: allocate upload resource");
    let mapped = if on_card() { host.mapped_card_buffer(capacity, false) } else { None };
    let allocation = match mapped {
        Some(made) => Some(made),
        None if writeback() => host.writeback_upload_buffer(capacity).or_else(|| host.upload_buffer(capacity)),
        None => host.upload_buffer(capacity),
    };
    let Some((buffer, data)) = allocation else {
        phase.next("send: fallback spare lookup");
        return take_spare(needed, u64::MAX).map(|m| note(m, true));
    };
    name(&buffer, || "bytes a submission sends up".into());
    // SAFETY: a live upload/card buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    if stage54_tight_send() && capacity < original {
        STAGE54_TIGHT[0].fetch_add(1,Ordering::Relaxed);
        STAGE54_TIGHT[1].fetch_add(original-capacity,Ordering::Relaxed);
        STAGE54_TIGHT[2].fetch_max(original-capacity,Ordering::Relaxed);
    }
    if on {
        let live = SEND_LIVE.fetch_add(capacity, Ordering::Relaxed) + capacity;
        SEND_PEAK.fetch_max(live, Ordering::Relaxed);
    }
    Some(note(Memory { buffer, data: data as usize, gpu, size: capacity, returned_ms: 0 }, false))
}

pub(super) fn log_sized(frames: f64) {
    if !sized() { return; }
    let [required, assigned, made, hits] = SIZED_STATS.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    tracing::info!(required_mib_per_frame = required as f64 / frames / (1 << 20) as f64,
        assigned_mib_per_frame = assigned as f64 / frames / (1 << 20) as f64,
        made, hits, live_mib = SEND_LIVE.load(Ordering::Relaxed) >> 20,
        peak_mib = SEND_PEAK.load(Ordering::Relaxed) >> 20, "stage7 submission send storage");
    if stage54_tight_send() {
        let [allocations,avoided,max_avoided]=STAGE54_TIGHT.each_ref().map(|v|v.load(Ordering::Relaxed));
        tracing::info!(allocations,capacity_mib_avoided=avoided>>20,max_mib_avoided=max_avoided>>20,
            "stage54 tighter send allocation classes (cumulative, not resident bytes)");
    }
}

/// The submission has run.
pub(super) fn adaptive() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_SEND_ADAPTIVE"))
}

static ADAPT_RELEASED: AtomicU64 = AtomicU64::new(0);

// Keep recently returned buffers available for the next burst. Only an
// emergency commitment shortage overrides the idle-age protection.
fn adaptive_policy(pressure: bool, commit: u64, normal: u64) -> (u64, u64, u64) {
    if commit < 512 << 20 { (64 << 20, 0, 128 << 20) }
    else if pressure { (normal.min(256 << 20), 15_000, 64 << 20) }
    else { (normal.min(512 << 20), 60_000, 64 << 20) }
}

pub(super) fn trim_adaptive() {
    if !adaptive() { return; }
    let now = crate::host::coarse_ms();
    let pressure = if on_card() {
        host().and_then(|h| h.video_memory()).is_some_and(|[budget, used, ..]| budget != 0 && used >= budget.saturating_sub(512 << 20))
    } else { crate::residency::pressured() };
    let commit = if on_card() { u64::MAX } else if crate::residency::physical_critical() { 0 }
        else { crate::residency::commit_headroom() };
    let (target, age, batch) = adaptive_policy(pressure, commit, kept());
    let (dead, remaining) = {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        let mut total: u64 = spare.iter().map(|m| m.size).sum();
        spare.sort_by_key(|m| (m.returned_ms, std::cmp::Reverse(m.size)));
        let mut dead = Vec::new();
        let mut bytes = 0u64;
        while total > target && bytes < batch && spare.first().is_some_and(|m| now.saturating_sub(m.returned_ms) >= age) {
            // The first completed buffer is indivisible. Do not add another
            // buffer that would overshoot the periodic trim byte budget.
            if crate::idle_release::incremental() && !dead.is_empty()
                && bytes.saturating_add(spare[0].size) > batch { break; }
            let m = spare.remove(0);
            total -= m.size;
            bytes += m.size;
            dead.push(m);
        }
        (dead, total)
    };
    let bytes = dead.iter().map(|m| m.size).sum::<u64>();
    if bytes != 0 {
        let total = ADAPT_RELEASED.fetch_add(bytes, Ordering::Relaxed) + bytes;
        tracing::info!(released_mib = bytes >> 20, remaining_mib = remaining >> 20,
            released_total_mib = total >> 20, target_mib = target >> 20, "stage8 adaptive send cache");
    }
    if crate::idle_release::incremental() {
        for buffer in dead {
            let size=buffer.size;
            crate::idle_release::release_single(buffer,size);
        }
    } else { crate::idle_release::release(dead, bytes); }
}

pub(super) fn give_back(mut memory: Memory) {
    memory.returned_ms = crate::host::coarse_ms();
    let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
    spare.push(memory);
    if adaptive() {
        // Hard normal cache ceiling; pressure trimming is done only by the
        // once-per-second sweep. Oldest entries leave first.
        spare.sort_by_key(|m| (m.returned_ms, std::cmp::Reverse(m.size)));
        let dead = trim_to(&mut spare, kept());
        drop(spare);
        drop(dead);
        return;
    }
    spare.sort_by_key(|m| std::cmp::Reverse(m.size));
    let limit = if crate::residency::trim_speculative() && crate::residency::pressured() { 64 << 20 } else { kept() };
    let dead = trim_to(&mut spare, limit);
    drop(spare);
    drop(dead);
}

// Every entry here was returned by a completed CardPlan, not an in-flight send.
fn trim_to(spare: &mut Vec<Memory>, limit: u64) -> Vec<Memory> {
    let mut total = spare.iter().map(|m| m.size).sum::<u64>();
    let mut n = 0;
    for m in spare.iter() {
        if total <= limit { break; }
        total -= m.size;
        n += 1;
    }
    spare.drain(..n).collect()
}

pub(super) fn trim_spare() {
    if adaptive() { return; }
    let dead = {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        // swap_remove on checkout can disturb size order.
        spare.sort_by_key(|m| std::cmp::Reverse(m.size));
        trim_to(&mut spare, 64 << 20)
    };
    let bytes = dead.iter().map(|m| m.size).sum::<u64>();
    if bytes != 0 { tracing::info!(mib = bytes >> 20, "unused submission send buffers released under pressure"); }
    crate::idle_release::release(dead, bytes);
}

/// Since the last frame-rate line: bytes copied, runs copied, words stored,
/// microseconds of taking them out of the CPU sides.
pub(super) static STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// One copy's sends: ranges copied (offset in the copy, in the memory,
/// bytes), and its pairs (where in the memory, how many).
struct Copy {
    runs: Vec<(usize, u64, usize)>,
    pairs: (u64, u32),
}

/// Where a submission's bytes are taken to.
pub(super) struct Own {
    memory: Memory,
    copies: Vec<Copy>,
}

/// Runs whose pairs are one piece of work.
const RUNS_AT_A_TIME: usize = 4096;

/// Target byte size per parallel copy task into upload memory.
const COPY_TASK_BYTES: usize = 128 << 10;
/// Minimum total long-run copy bytes to parallelize when there is no scatter work.
const PARALLEL_COPY_MIN_BYTES: u64 = 256 << 10;
/// Minimum copy length to bypass L3 cache with non-temporal AVX2 streaming
/// stores when writing into CPU-cached (`VICTORY_SEND_WB=1`) upload memory.
const STREAM_COPY_MIN_BYTES: usize = 4096;

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn stream_copy_avx2(src: *const u8, dst: *mut u8, len: usize) {
    use std::arch::x86_64::*;
    let mut off = 0usize;
    let mis = (dst as usize) & 31;
    if mis != 0 {
        let head = (32 - mis).min(len);
        // SAFETY: caller guarantees valid non-overlapping `src` and `dst` of `len` bytes.
        unsafe { std::ptr::copy_nonoverlapping(src, dst, head) };
        off = head;
    }
    while off + 128 <= len {
        // SAFETY: `off + 128 <= len` and `dst.add(off)` is 32-byte aligned.
        unsafe {
            let v0 = _mm256_loadu_si256(src.add(off).cast());
            let v1 = _mm256_loadu_si256(src.add(off + 32).cast());
            let v2 = _mm256_loadu_si256(src.add(off + 64).cast());
            let v3 = _mm256_loadu_si256(src.add(off + 96).cast());
            _mm256_stream_si256(dst.add(off).cast(), v0);
            _mm256_stream_si256(dst.add(off + 32).cast(), v1);
            _mm256_stream_si256(dst.add(off + 64).cast(), v2);
            _mm256_stream_si256(dst.add(off + 96).cast(), v3);
        }
        off += 128;
    }
    while off + 32 <= len {
        // SAFETY: `off + 32 <= len` and `dst.add(off)` is 32-byte aligned.
        unsafe {
            let v = _mm256_loadu_si256(src.add(off).cast());
            _mm256_stream_si256(dst.add(off).cast(), v);
        }
        off += 32;
    }
    if off < len {
        // SAFETY: remaining tail within `len`.
        unsafe { std::ptr::copy_nonoverlapping(src.add(off), dst.add(off), len - off) };
    }
}

/// Copies `len` bytes from `src` to `dst`, bypassing cache via AVX2 streaming
/// stores when `stream && len >= STREAM_COPY_MIN_BYTES`. Returns whether
/// non-temporal stores were issued (requiring [`stream_fence`] afterwards).
unsafe fn copy_upload(src: *const u8, dst: *mut u8, len: usize, stream: bool) -> bool {
    #[cfg(target_arch = "x86_64")]
    if stream && len >= STREAM_COPY_MIN_BYTES {
        static HAS_AVX2: OnceLock<bool> = OnceLock::new();
        if *HAS_AVX2.get_or_init(|| std::arch::is_x86_feature_detected!("avx2")) {
            // SAFETY: AVX2 detected, non-overlapping slices of `len` bytes.
            unsafe { stream_copy_avx2(src, dst, len) };
            return true;
        }
    }
    // SAFETY: caller guarantees valid non-overlapping `src` and `dst` of `len` bytes.
    unsafe { std::ptr::copy_nonoverlapping(src, dst, len) };
    false
}

fn stream_fence() {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: orders prior non-temporal stores before GPU submission reads them.
    unsafe {
        std::arch::x86_64::_mm_sfence();
    }
}

/// Slices large copy runs into [`COPY_TASK_BYTES`] pieces and packs smaller runs
/// into contiguous task ranges `(piece_start, piece_end)` of ~[`COPY_TASK_BYTES`]
/// so parallel workers fill upload memory concurrently without fine-grained
/// claiming overhead.
fn pack_copy_tasks(moves: &[(usize, usize, usize)]) -> (Vec<(usize, usize, usize)>, Vec<(usize, usize)>) {
    let mut pieces = Vec::with_capacity(moves.len());
    let mut tasks = Vec::new();
    let mut task_start = 0usize;
    let mut task_bytes = 0usize;
    for &(mut from, mut to, mut len) in moves {
        while len > COPY_TASK_BYTES {
            if task_bytes > 0 {
                tasks.push((task_start, pieces.len()));
                task_start = pieces.len();
                task_bytes = 0;
            }
            pieces.push((from, to, COPY_TASK_BYTES));
            tasks.push((task_start, pieces.len()));
            task_start = pieces.len();
            from += COPY_TASK_BYTES;
            to += COPY_TASK_BYTES;
            len -= COPY_TASK_BYTES;
        }
        if len > 0 {
            if task_bytes > 0 && task_bytes + len > COPY_TASK_BYTES {
                tasks.push((task_start, pieces.len()));
                task_start = pieces.len();
                task_bytes = 0;
            }
            pieces.push((from, to, len));
            task_bytes += len;
        }
    }
    if task_start < pieces.len() {
        tasks.push((task_start, pieces.len()));
    }
    (pieces, tasks)
}

/// Takes what `dirty` sends up out of the CPU sides.
pub(super) fn take(host: &Host, dirty: &[(std::sync::Arc<Shadow>, Vec<(usize, usize)>)]) -> Option<Own> {
    let began = std::time::Instant::now();
    let mut phase = crate::timeline::span("send: prepare scatter pipeline");
    pass(host)?;
    phase.next("send: plan immutable upload");
    // Runs of whole words of the copy: only those are pairs. (A byte beside
    // them in a word may be the card's.)
    let short = |&(a, b): &(usize, usize)| short(a, b - a);
    let mut at = 0u64;
    let mut copies = Vec::with_capacity(dirty.len());
    let mut total_run_bytes = 0u64;
    let mut total_pair_words = 0u64;
    for (_, ranges) in dirty {
        let mut runs = Vec::new();
        let mut words = 0usize;
        for &(a, b) in ranges {
            let len = b - a;
            if short(&(a, b)) {
                words += len / 4;
            } else {
                runs.push((a, at, len));
                total_run_bytes += len as u64;
                at += (len as u64).next_multiple_of(32);
            }
        }
        total_pair_words += words as u64;
        copies.push(Copy { runs, pairs: (at, words as u32) });
        at += (words as u64 * 8).next_multiple_of(16);
    }
    if at == 0 {
        return None;
    }
    phase.next("send: acquire immutable upload");
    let memory = memory(host, at)?;
    phase.next("send: prepare upload jobs");
    let total_runs: usize = copies.iter().map(|c| c.runs.len()).sum();
    let mut moves: Vec<(usize, usize, usize)> = Vec::with_capacity(total_runs);
    let mut work: Vec<(usize, &[(usize, usize)], usize)> = Vec::new();
    for ((shadow, ranges), copy) in dirty.iter().zip(&copies) {
        let from = shadow.card_data() as usize;
        moves.extend(copy.runs.iter().map(|&(a, to, n)| (from + a, memory.data + to as usize, n)));
        if copy.pairs.1 == 0 {
            continue;
        }
        // (80,000 runs of some words a frame: in pieces of work.)
        let mut to = memory.data + copy.pairs.0 as usize;
        for ranges in ranges.chunks(RUNS_AT_A_TIME) {
            let words: usize = ranges.iter().filter(|r| short(r)).map(|r| (r.1 - r.0) / 4).sum();
            if words > 0 {
                work.push((from, ranges, to));
                to += words * 8;
            }
        }
    }
    let run_scatter = |i: usize| {
        let (from, ranges, to) = work[i];
        let mut to = to as *mut [u32; 2];
        for &(a, b) in ranges.iter().filter(|r| short(r)) {
            for offset in (a..b).step_by(4) {
                // SAFETY: inside the copy's mapping (its CPU side, which
                // the thread that asked, and waits, alone writes in these
                // ranges) and inside the memory, which has room for every
                // pair, a piece of work's behind the last one's.
                unsafe {
                    let word = ((from + offset) as *const u32).read_unaligned();
                    to.write([offset as u32, word]);
                    to = to.add(1);
                }
            }
        }
    };
    phase.next("send: fill immutable upload");
    let stream = writeback() && !on_card();
    let parallelize_copies = !moves.is_empty() && (!work.is_empty() || total_run_bytes >= PARALLEL_COPY_MIN_BYTES);
    if parallelize_copies {
        let (copy_pieces, copy_tasks) = pack_copy_tasks(&moves);
        let n_scatter = work.len();
        let total_tasks = n_scatter + copy_tasks.len();
        let one = |i: usize| {
            if i < n_scatter {
                run_scatter(i);
            } else {
                let (lo, hi) = copy_tasks[i - n_scatter];
                let mut streamed = false;
                for &(from, to, len) in &copy_pieces[lo..hi] {
                    // SAFETY: disjoint non-overlapping destination slices in
                    // `memory.data` and read-only CPU-side source mappings.
                    streamed |= unsafe { copy_upload(from as *const u8, to as *mut u8, len, stream) };
                }
                if streamed {
                    stream_fence();
                }
            }
        };
        if total_tasks > 1 {
            let _stage = crate::timeline::span("under: packing upload copies and scatter words");
            crate::land::each_under(total_tasks, &one);
        } else if total_tasks == 1 {
            one(0);
        }
    } else {
        if !work.is_empty() {
            if work.len() > 1 {
                let _stage = crate::timeline::span("under: packing scatter words");
                crate::land::each_under(work.len(), &run_scatter);
            } else {
                run_scatter(0);
            }
        }
        let mut streamed = false;
        for &(from, to, len) in &moves {
            // SAFETY: inside the CPU-side mapping and `memory.data`.
            streamed |= unsafe { copy_upload(from as *const u8, to as *mut u8, len, stream) };
        }
        if streamed {
            stream_fence();
        }
    }
    STATS[0].fetch_add(total_run_bytes, Ordering::Relaxed);
    STATS[1].fetch_add(moves.len() as u64, Ordering::Relaxed);
    STATS[2].fetch_add(total_pair_words, Ordering::Relaxed);
    STATS[3].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    Some(Own { memory, copies })
}

impl Own {
    /// Records the sends into `list`; the copies that `looked` says are in
    /// `COPY_DEST`, the others in the common state. Those with a "before" are
    /// left readable by compute shaders.
    ///
    /// # Safety
    /// An open list of ours, whose compute state is set anew behind this.
    pub(super) unsafe fn record(
        &self,
        host: &Host,
        list: &ID3D12GraphicsCommandList,
        dirty: &[(std::sync::Arc<Shadow>, Vec<(usize, usize)>)],
        looked: impl Fn(&Shadow) -> bool,
    ) {
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let dest = D3D12_RESOURCE_STATE_COPY_DEST;
        let (mut first, mut last) = (Vec::new(), Vec::new());
        for ((shadow, _), copy) in dirty.iter().zip(&self.copies) {
            for &(a, from, n) in &copy.runs {
                // SAFETY: the caller's; live buffers, ranges inside them.
                unsafe { list.CopyBufferRegion(&shadow.buffer, a as u64, &self.memory.buffer, from, n as u64) };
            }
            let mut state = (looked(shadow) || !copy.runs.is_empty()).then_some(dest);
            if copy.pairs.1 > 0 {
                if let Some(was) = state {
                    first.push(transition(&shadow.buffer, was, write));
                }
                state = Some(write);
            }
            let hashed = shadow.card_has_before();
            if let Some(was) = state
                && hashed
                && (!copy.runs.is_empty() || copy.pairs.1 > 0)
            {
                last.push(transition(&shadow.buffer, was, read));
            }
        }
        // SAFETY: the caller's; live objects.
        unsafe {
            if !first.is_empty() {
                list.ResourceBarrier(&first);
            }
            if let Some(pass) = pass(host)
                && self.copies.iter().any(|c| c.pairs.1 > 0)
            {
                list.SetComputeRootSignature(&pass.root);
                list.SetPipelineState(&pass.pso);
                list.SetComputeRootShaderResourceView(1, self.memory.gpu);
                for ((shadow, _), copy) in dirty.iter().zip(&self.copies).filter(|(_, c)| c.pairs.1 > 0) {
                    list.SetComputeRootUnorderedAccessView(2, shadow.buffer_gpu());
                    const MOST: u32 = 64 * D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
                    let (at, words) = copy.pairs;
                    let mut done = 0;
                    while done < words {
                        let n = (words - done).min(MOST);
                        let constants = [at as u32 + done * 8, n];
                        list.SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
                        list.Dispatch(n.div_ceil(64), 1, 1);
                        done += n;
                    }
                }
            }
            if !last.is_empty() {
                list.ResourceBarrier(&last);
            }
        }
    }

    /// The memory, to be kept until the submission has run.
    pub(super) fn memory(self) -> Memory {
        self.memory
    }
}

#[cfg(test)]
mod tests {
    use super::{COPY_TASK_BYTES, copy_upload, pack_copy_tasks, send_capacity, stream_fence};

    /// Send memory grows by doubles to 256 MiB, then by 256 MiB.
    #[test]
    fn send_memory_grows_by_steps_past_256_mib() {
        const MIB: u64 = 1 << 20;
        assert_eq!(send_capacity(0, false), Some(8 * MIB));
        assert_eq!(send_capacity(9 * MIB, false), Some(16 * MIB));
        assert_eq!(send_capacity(256 * MIB, false), Some(256 * MIB));
        assert_eq!(send_capacity(257 * MIB, false), Some(512 * MIB));
        assert_eq!(send_capacity(1025 * MIB, false), Some(1280 * MIB));
    }

    #[test]
    fn stage54_tight_send_capacity() {
        const MIB:u64=1<<20;
        use super::tight_capacity;
        for i in 0..2048u64 {
            let bytes=i*MIB+1;
            let tight=tight_capacity(bytes,true).unwrap();
            assert!(tight>=bytes && tight<=send_capacity(bytes,true).unwrap());
            assert_eq!(tight%(64<<10),0);
        }
        assert_eq!(tight_capacity(257*MIB,true),Some(320*MIB));
        assert_eq!(tight_capacity(65*MIB,true),Some(80*MIB));
        assert_eq!(tight_capacity(u64::MAX,true),None);
    }

    #[test]
    fn stage8_cache_policy_preserves_recent_buffers_except_emergency() {
        use super::adaptive_policy;
        assert_eq!(adaptive_policy(true, 1024 << 20, 768 << 20), (256 << 20, 15_000, 64 << 20));
        assert_eq!(adaptive_policy(true, 400 << 20, 768 << 20), (64 << 20, 0, 128 << 20));
        assert_eq!(adaptive_policy(false, u64::MAX, 256 << 20), (256 << 20, 60_000, 64 << 20));
    }

    #[test]
    fn stream_copy_handles_unaligned_dst_src_and_tails() {
        let sizes = [0usize, 1, 31, 32, 127, 4096, 4096 + 17, 16384 + 131];
        let max_len = *sizes.iter().max().unwrap();
        let src_buf: Vec<u8> = (0..(max_len + 64)).map(|i| ((i * 131 + 17) & 0xff) as u8).collect();
        for src_mis in [0usize, 1, 15, 16, 31] {
            for dst_mis in [0usize, 1, 16, 31] {
                for &len in &sizes {
                    let guard = 64usize;
                    let mut dst_buf = vec![0xA5u8; len + guard * 2 + 64];
                    let base = dst_buf.as_ptr() as usize;
                    let aligned_off = (32 - (base & 31)) & 31;
                    let dst_start = aligned_off + guard + dst_mis;
                    // SAFETY: disjoint non-overlapping slices within `src_buf` and `dst_buf`.
                    let used_stream = unsafe {
                        copy_upload(
                            src_buf.as_ptr().add(src_mis),
                            dst_buf.as_mut_ptr().add(dst_start),
                            len,
                            true,
                        )
                    };
                    if used_stream {
                        stream_fence();
                    }
                    assert_eq!(
                        &dst_buf[dst_start..dst_start + len],
                        &src_buf[src_mis..src_mis + len],
                        "mismatch for src_mis={src_mis} dst_mis={dst_mis} len={len}"
                    );
                    assert!(
                        dst_buf[..dst_start].iter().all(|&b| b == 0xA5),
                        "prefix clobbered for dst_mis={dst_mis} len={len}"
                    );
                    assert!(
                        dst_buf[dst_start + len..].iter().all(|&b| b == 0xA5),
                        "suffix clobbered for dst_mis={dst_mis} len={len}"
                    );
                }
            }
        }
    }

    #[test]
    fn pack_copy_tasks_splits_large_and_groups_small() {
        let moves = vec![
            (0x1000, 0x2000, 4096),
            (0x3000, 0x4000, 8192),
            (0x10_0000, 0x20_0000, COPY_TASK_BYTES * 2 + 5000),
            (0x90_0000, 0xa0_0000, 1024),
        ];
        let (pieces, tasks) = pack_copy_tasks(&moves);
        assert!(tasks.len() >= 3);
        let mut covered = 0usize;
        let mut reconstructed = Vec::new();
        for &(lo, hi) in &tasks {
            assert!(lo < hi);
            assert_eq!(lo, covered);
            covered = hi;
            for &p in &pieces[lo..hi] {
                reconstructed.push(p);
            }
        }
        assert_eq!(covered, pieces.len());
        let expected_bytes: usize = moves.iter().map(|m| m.2).sum();
        let actual_bytes: usize = reconstructed.iter().map(|m| m.2).sum();
        assert_eq!(actual_bytes, expected_bytes);
        // Verify contiguous reconstruction of the large split move
        assert_eq!(reconstructed[2], (0x10_0000, 0x20_0000, COPY_TASK_BYTES));
        assert_eq!(reconstructed[3], (0x10_0000 + COPY_TASK_BYTES, 0x20_0000 + COPY_TASK_BYTES, COPY_TASK_BYTES));
        assert_eq!(reconstructed[4], (0x10_0000 + COPY_TASK_BYTES * 2, 0x20_0000 + COPY_TASK_BYTES * 2, 5000));
    }
}

#[cfg(test)]
mod stage7_send_tests {
    use super::send_capacity;
    #[test]
    fn send_classes_hold_the_exact_request() {
        assert_eq!(send_capacity(1, false), Some(8 << 20));
        assert_eq!(send_capacity(1, true), Some(64 << 10));
        assert_eq!(send_capacity(65537, true), Some(128 << 10));
        assert_eq!(send_capacity(9 << 20, true), Some(16 << 20));
        assert_eq!(send_capacity(u64::MAX, true), None);
    }
}
