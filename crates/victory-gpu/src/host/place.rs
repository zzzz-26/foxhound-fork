//! The title's buffer copies, done on the card at their place in the list
//! (`VICTORY_COPIES_IN_PLACE`, on by default; `0`: all at submission, on the
//! CPU, as before).
//!
//! A buffer copy was done in title memory when its list was submitted, before
//! any draw of the submission ran, and the host copies refreshed after it.
//! That is another order than the list's: draws ahead of the copy read what
//! it put; of two copies to the same bytes with a draw behind each, both
//! draws read the second; a source that a dispatch of the same submission
//! writes first was read as it was before it; and a destination the
//! submissions in the air still read changed under them (where its host copy
//! has one side only, `crate::shadow::card_all`).
//!
//! Now the list copies, in the destination's host copy: out of the source's
//! host copy where shaders write that one, else out of upload memory of the
//! list that takes the source's bytes when the list is submitted (a source
//! shaders never wrote is the title's CPU's, or a copy's put there earlier in
//! the submission). What is written there is a shader's write from then on:
//! the bytes are declared, and what the card made of them is put into title
//! memory before the title is told of the submission.
//!
//! Title memory takes the copy at submission as well, as it did: fills of
//! upload memory, textures and host copies that lie over the same bytes read
//! it there. The reference of the destination's host copy takes the same
//! bytes ([`Shadow::placed_copy`]), so what the landing finds is what the card
//! made of them afterwards (a counter copied to zero and counted up; a source
//! that a shader wrote in between), and nothing is sent up over it. Where
//! flights in the air may write the source or the destination this is left to
//! the landing: what they wrote is not in title memory yet, and what they
//! will put there must not stand over this copy's bytes. If a step of the
//! submission reads the destination on the CPU, it waits for them instead
//! ([`Placed::waits`]).
//!
//! Copies to memory that has no host copy yet are done as before: nothing on
//! the card has read or written it. So are those of more than 8 MiB out of
//! memory shaders do not write (streaming).

use super::*;
use crate::shadow::Shadow;

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_COPIES_IN_PLACE").is_none_or(|v| v != "0"))
}

pub(super) fn ordered_on() -> bool {
    if crate::heapfeed::restrict_submission()||crate::wc65::native_on(){return false;}
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_CARD_STEPS_NATIVE"))
}
pub(super) fn stage34_native_versions() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE34_NATIVE_VERSIONS"))
}
// A native snapshot is consumed on the same GPU list, not by a CPU fill.
// Keep the CPU-publication contract unchanged elsewhere.
fn stage36_native_provenance() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE36_NATIVE_PROVENANCE"))
}
fn stage38_native_range_reuse() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE38_NATIVE_RANGE_REUSE"))
}
// Count existing exact reuse separately from the new compatible search.
static STAGE38_NATIVE_REUSE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static STAGE36_NATIVE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static STAGE35_REJECT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static NATIVE_VERSIONS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static ORDERED: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
pub(super) fn log_ordered() {
    if deferred_mirror_on() {
        let [candidates, eligible, skipped, bytes] = MIRRORS.each_ref().map(|n|n.swap(0, Ordering::Relaxed));
        tracing::info!(candidates,eligible,skipped,bytes,"stage14 deferred GPU mirrors");
    }
    if !ordered_on() { return; }
    if stage34_native_versions() {
        let [eligible, reused, bytes] = NATIVE_VERSIONS.each_ref().map(|n| n.load(Ordering::Relaxed));
        tracing::info!(eligible, reused, bytes, "stage34 native buffer versions (cumulative)");
        if crate::shadow::stage35_ownership_on() {
            let [misses, unknown, source, range] = STAGE35_REJECT.each_ref().map(|n| n.load(Ordering::Relaxed));
            tracing::info!(misses, unknown, source, range, "stage35 native version admission (cumulative; exclusive rejection reasons)");
        }
    }
    if stage36_native_provenance() {
        let [legacy, gpu_only, refused, hits] = STAGE36_NATIVE.each_ref().map(|n| n.load(Ordering::Relaxed));
        tracing::info!(legacy, gpu_only, refused, hits, "stage36 native snapshot domain (cumulative)");
    }
    if stage38_native_range_reuse() {
        let [exact_hits, compatible_hits, compatible_bytes] =
            STAGE38_NATIVE_REUSE.each_ref().map(|n| n.load(Ordering::Relaxed));
        tracing::info!(exact_hits, compatible_hits, compatible_bytes,
            "stage38 native immutable reuse (cumulative; exact hits are preexisting)");
    }
    let [candidates, copies, bytes, local, nonlocal, reused] = ORDERED.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    tracing::info!(candidates, copies, bytes, local, nonlocal, reused, "stage14 native constant copies");
    if pool_on() || barriers_on() {
        let [pool_hits, returned, not_reusable, trimmed, barriers_omitted] = NATIVE_STATS.each_ref().map(|n| n.swap(0,Ordering::Relaxed));
        let idle = NATIVE_POOL.lock().unwrap_or_else(|e|e.into_inner()).len();
        tracing::info!(pool_hits,returned,not_reusable,trimmed,barriers_omitted,idle,"stage15 native constant arenas");
        if quarantine_on() {
            let [queued,recovered,discarded] = NATIVE_RETRY.each_ref().map(|n|n.swap(0,Ordering::Relaxed));
            let pending = NATIVE_PENDING.lock().unwrap_or_else(|e|e.into_inner()).len();
            tracing::info!(queued,recovered,discarded,pending,"stage16 native arena quarantine");
        }
    }
}

// Private list-owned scratch. Every CBV has a distinct aligned slice and
// is filled at its actual position on the native GPU list. No CPU Fill
// or all-submission prelude is emitted for these bytes.
const CONSTANT_ARENA: u64 = 64 << 10;
const CONSTANT_ARENAS: usize = 4;
// Like the existing list-upload pool, but these buffers are GPU-written
// and returned only when the Deferred recording has gone away. They start
// and end an executed list in COMMON. Never recycle a live descriptor.
static NATIVE_POOL: Mutex<Vec<(ID3D12Resource,bool)>> = Mutex::new(Vec::new());
static NATIVE_STATS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
// A released list may still have descriptor references in the normal
// retirement queue. Never reuse until those references disappear.
static NATIVE_PENDING: Mutex<std::collections::VecDeque<(ID3D12Resource,bool)>> = Mutex::new(std::collections::VecDeque::new());
static NATIVE_RETRY: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
fn quarantine_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_NATIVE_ARENA_QUARANTINE"))
}
fn retry_native() -> Option<(ID3D12Resource,bool)> {
    if !quarantine_on() { return None; }
    let mut pending = NATIVE_PENDING.lock().unwrap_or_else(|e|e.into_inner());
    for _ in 0..pending.len().min(32) {
        let item = pending.pop_front()?;
        if references(&item.0) == 1 {
            NATIVE_RETRY[1].fetch_add(1,Ordering::Relaxed);
            NATIVE_STATS[0].fetch_add(1,Ordering::Relaxed);
            return Some(item);
        }
        pending.push_back(item);
    }
    None
}
fn pool_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_NATIVE_ARENA_POOL"))
}
fn barriers_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_NATIVE_COPY_BARRIERS"))
}
fn take_native() -> Option<(ID3D12Resource,bool)> {
    if !pool_on() { return None; }
    let mut pool = NATIVE_POOL.lock().unwrap_or_else(|e|e.into_inner());
    if let Some(at) = pool.iter().rposition(|(_,local)| *local).or_else(|| pool.len().checked_sub(1)) {
        NATIVE_STATS[0].fetch_add(1,Ordering::Relaxed);
        return Some(pool.swap_remove(at));
    }
    drop(pool);
    retry_native()
}
pub(super) fn give_native(arenas: Vec<(ID3D12Resource,u64,bool)>) {
    if !pool_on() || arenas.is_empty() || crate::residency::commit_headroom() < 384 << 20 { return; }
    let limit = if crate::residency::pressured() { 32 } else { 128 };
    let mut dropped = Vec::new();
    {
        let mut pool = NATIVE_POOL.lock().unwrap_or_else(|e|e.into_inner());
        for (buffer,_,local) in arenas {
            if pool.len() < limit && references(&buffer) == 1 {
                pool.push((buffer,local));
                NATIVE_STATS[1].fetch_add(1,Ordering::Relaxed);
            } else {
                dropped.push((buffer,local));
                NATIVE_STATS[2].fetch_add(1,Ordering::Relaxed);
            }
        }
    }
    if quarantine_on() {
        let limit = if crate::residency::pressured() { 256 } else { 512 };
        let mut pending = NATIVE_PENDING.lock().unwrap_or_else(|e|e.into_inner());
        for buffer in dropped.drain(..) {
            // `dropped` retains the location bit below. No extra COM refs.
            if pending.len() < limit {
                pending.push_back(buffer);
                NATIVE_RETRY[0].fetch_add(1,Ordering::Relaxed);
            } else {
                NATIVE_RETRY[2].fetch_add(1,Ordering::Relaxed);
            }
        }
    }
    drop(dropped);
}
pub(super) fn trim_native() {
    if !pool_on() { return; }
    let gone = {
        let mut pool = NATIVE_POOL.lock().unwrap_or_else(|e|e.into_inner());
        std::mem::take(&mut *pool)
    };
    NATIVE_STATS[3].fetch_add(gone.len() as u64,Ordering::Relaxed);
    let bytes = gone.len() as u64 * CONSTANT_ARENA;
    crate::idle_release::release(gone, bytes);
    if quarantine_on() {
        let cap = if crate::residency::commit_headroom() < 384 << 20 { 0 } else { 256 };
        let mut pending = NATIVE_PENDING.lock().unwrap_or_else(|e|e.into_inner());
        let n = pending.len().saturating_sub(cap);
        let gone: Vec<_> = pending.drain(..n).collect();
        drop(pending);
        NATIVE_RETRY[2].fetch_add(n as u64,Ordering::Relaxed);
        drop(gone);
    }
}
fn constant_read_state() -> D3D12_RESOURCE_STATES {
    D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE
        | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
}
fn contained(start: usize, end: usize, at: usize, len: usize) -> bool {
    len != 0 && start <= at && at.checked_add(len).is_some_and(|last| last <= end)
}

impl HostList {
    pub(crate) fn ordered_constant(&self, address: u64, len: u64) -> Option<(ID3D12Resource, u64)> {
        if !ordered_on() || len == 0 || len > CONSTANT_ARENA { return None; }
        let at = usize::try_from(address).ok()?;
        let bytes = usize::try_from(len).ok()?;
        let mut d = self.deferred();
        let (_, _, from) = d.ordered_placed.iter().rev().find(|(a,b,_)| contained(*a,*b,at,bytes))?;
        let from = from.clone();
        if from.in_place() || from.left(address) < len { return None; }
        ORDERED[0].fetch_add(1, Ordering::Relaxed);
        if let Some(&(i,offset)) = d.ordered_filled.get(&(at,bytes)) {
            let b = &d.ordered_constants[i].0;
            ORDERED[5].fetch_add(1, Ordering::Relaxed);
            if stage38_native_range_reuse() { STAGE38_NATIVE_REUSE[0].fetch_add(1, Ordering::Relaxed); }
            return Some((b.clone(),unsafe { b.GetGPUVirtualAddress() } + offset));
        }
        let versions_on = stage34_native_versions();
        let legacy_source = versions_on && !d.forward_unknown && from.forward_source_ok();
        let native_source = legacy_source || (versions_on && !d.forward_unknown && stage36_native_provenance() && from.native_snapshot_source_ok());
        if versions_on && !d.forward_unknown && stage36_native_provenance() {
            let category = if legacy_source { 0 } else if native_source { 1 } else { 2 };
            STAGE36_NATIVE[category].fetch_add(1, Ordering::Relaxed);
        }
        let version_range = if versions_on && native_source {
            buffer_versions::Range::new(from.id(), from.buffer.as_raw() as usize, at, bytes)
        } else { None };
        if versions_on && version_range.is_none() && crate::shadow::stage35_ownership_on() {
            STAGE35_REJECT[0].fetch_add(1, Ordering::Relaxed);
            if d.forward_unknown { STAGE35_REJECT[1].fetch_add(1, Ordering::Relaxed); }
            else if !native_source { STAGE35_REJECT[2].fetch_add(1, Ordering::Relaxed); }
            else if version_range.is_none() { STAGE35_REJECT[3].fetch_add(1, Ordering::Relaxed); }
        }
        if let Some(range) = version_range {
            NATIVE_VERSIONS[0].fetch_add(1, Ordering::Relaxed);
            let original = d.ordered_versions.read(range, 1, true);
            let snapshot = original.or_else(|| {
                if stage38_native_range_reuse() { d.ordered_versions.read_native_compatible(range) }
                else { None }
            });
            if let Some(s) = snapshot
                && let Some((b, used, _)) = d.ordered_constants.get(s.place)
                && s.capacity as u64 <= *used
            {
                // The arena belongs to this recording and is append-only.
                // The original copy/barrier is earlier in this same list.
                // Replaying the recording recreates the snapshot in order.
                if original.is_none() {
                    STAGE38_NATIVE_REUSE[1].fetch_add(1, Ordering::Relaxed);
                    STAGE38_NATIVE_REUSE[2].fetch_add(len, Ordering::Relaxed);
                }
                NATIVE_VERSIONS[1].fetch_add(1, Ordering::Relaxed);
                if stage36_native_provenance() && !legacy_source { STAGE36_NATIVE[3].fetch_add(1, Ordering::Relaxed); }
                NATIVE_VERSIONS[2].fetch_add(len, Ordering::Relaxed);
                return Some((b.clone(), unsafe { b.GetGPUVirtualAddress() } + s.offset as u64));
            }
        }
        let host = host()?;
        let padded = len.next_multiple_of(256);
        let found = d.ordered_constants.iter().position(|(_, used, _)| *used + padded <= CONSTANT_ARENA);
        let i = match found {
            Some(i) => i,
            None => {
                if d.ordered_constants.len() >= CONSTANT_ARENAS { return None; }
                let (buffer,local) = if let Some(old) = take_native() { old } else {
                    use crate::memory_admission::GrowthKind;
                    let local = crate::residency::reserve_growth(GrowthKind::Local, CONSTANT_ARENA, true)
                        .and_then(|p| p.make(|| host.uav_buffer(CONSTANT_ARENA)));
                    let (buffer,local) = if let Some(b) = local {
                        ORDERED[3].fetch_add(1, Ordering::Relaxed); (b,true)
                    } else {
                        let b = crate::residency::reserve_growth(GrowthKind::Nonlocal, CONSTANT_ARENA, true)?
                            .make(|| host.shared_buffer_now(CONSTANT_ARENA).map(|(b,_)| b))?;
                        ORDERED[4].fetch_add(1, Ordering::Relaxed); (b,false)
                    };
                    name(&buffer, || "ordered constant arena".into());
                    (buffer,local)
                };
                d.ordered_constants.push((buffer,0,local));
                d.ordered_constants.len() - 1
            }
        };
        let (buffer, used, _) = &mut d.ordered_constants[i];
        let offset = *used;
        let before = if offset == 0 { D3D12_RESOURCE_STATE_COMMON } else { constant_read_state() };
        // Same source ordering convention as place_copy. Scratch is never
        // aliased with a title resource, and its explicit transitions match
        // the last use; close restores COMMON for list replay.
        unsafe {
            // The recorded placed producer already emitted a global barrier
            // after its write. Its ownership proof is invalidated on later
            // overlapping writes. The private destination still transitions
            // explicitly from its own last state. On the enhanced-barrier
            // path another global drain here orders no additional writes.
            if barriers_on() && enhanced_barriers(host) && self.list.cast::<ID3D12GraphicsCommandList7>().is_ok() {
                NATIVE_STATS[4].fetch_add(1,Ordering::Relaxed);
            } else { wait_for_all(host, &self.list); }
            self.list.ResourceBarrier(&[transition(buffer, before, D3D12_RESOURCE_STATE_COPY_DEST)]);
            self.list.CopyBufferRegion(&*buffer, offset, &from.buffer, from.offset(address), len);
            self.list.ResourceBarrier(&[transition(buffer, D3D12_RESOURCE_STATE_COPY_DEST, constant_read_state())]);
        }
        *used += padded;
        let gpu = unsafe { buffer.GetGPUVirtualAddress() } + offset;
        ORDERED[1].fetch_add(1, Ordering::Relaxed);
        ORDERED[2].fetch_add(len, Ordering::Relaxed);
        let result = (buffer.clone(),gpu);
        if let Some(range) = version_range {
            d.ordered_versions.remember(range, buffer_versions::Snapshot {
                place: i, offset: offset as usize, capacity: (offset + len) as usize,
            }, 0);
        }
        if d.ordered_filled.len() < 1024 { d.ordered_filled.insert((at,bytes),(i,offset)); }
        Some(result)
    }

    pub(super) fn ordered_constants_common(&self) {
        if !ordered_on() { return; }
        let d = self.deferred();
        if d.ordered_constants.is_empty() { return; }
        let barriers: Vec<_> = d.ordered_constants.iter().map(|(b,_,_)|
            transition(b,constant_read_state(),D3D12_RESOURCE_STATE_COMMON)).collect();
        unsafe { self.list.ResourceBarrier(&barriers); }
    }
}

/// The most bytes copied out of memory shaders do not write.
const MOST: usize = 8 << 20;

/// Since the last frame-rate line: copies at their place, their bytes, those
/// out of a host copy, and texture copies out of one.
pub(super) static STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// What the CPU does at submission for a copy at its place in a list.
pub(super) struct Placed {
    pub(super) dst: usize,
    pub(super) src: usize,
    pub(super) len: usize,
    /// The destination's host copy.
    pub(super) shadow: std::sync::Arc<Shadow>,
    /// Upload memory the list copies from, to be given the source's bytes.
    from: Option<usize>,
    // The actual resource named by the placed GPU copy. Retain its identity
    // for source-forwarding proofs, rather than resolving the address again.
    pub(super) source: Option<std::sync::Arc<Shadow>>,
}

impl Placed {
    /// The placed GPU copy uses an upload snapshot of CPU title memory.
    pub(super) fn cpu_source(&self) -> bool { self.from.is_some() }

    /// Whether flights that write `written` are waited for.
    pub(super) fn waits(&self, written: &[(usize, usize)]) -> Waits {
        waits_for(self.dst, self.src, self.len, self.from.is_some(), written)
    }

    /// At submission, in the order of the steps: the list's upload memory
    /// takes the source's bytes and, if `free` (no flight in the air may write
    /// source or destination), title memory at the destination does. Gives
    /// (published title bytes, retained private snapshot), if requested.
    pub(super) fn prepare(&self, free: bool, capture: bool) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
        if !free && self.from.is_none() {
            return (None, None);
        }
        let mut bytes = vec![0u8; self.len];
        // (What is not there reads as zeros, as any copy's source.)
        copy_mapped(bytes.as_mut_ptr(), self.src as *const u8, self.len, false);
        if let Some(to) = self.from {
            // SAFETY: the list's own upload memory of that many bytes.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to as *mut u8, self.len) };
        }
        if !free {
            // The exact CPU bytes just written to this copy's private upload
            // source. A later constant fill may consume this snapshot at
            // its original deferred position, without reading VRAM or WC.
            return (None, capture.then_some(bytes));
        }
        copy_mapped(self.dst as *mut u8, bytes.as_ptr(), self.len, true);
        crate::watch::wrote(self.dst, self.len);
        // Title memory that is not all there was left alone.
        let mut there = vec![0u8; self.len];
        // If the flight has landed by preparation time, the original
        // CPU path is valid again. Do not redirect a fill in that case,
        // even if the destination mapping failed or changed.
        ((read_into(self.dst as *const u8, &mut there) && there == bytes).then_some(bytes), None)
    }
}

/// Whether a copy waits for flights before its submission is prepared: not;
/// yes, as it takes a source on the CPU that they may write; or only if
/// another step of the submission reads its destination on the CPU.
/// [`Placed::waits`] of a copy of `len` bytes from `src` to `dst`, through upload memory if
/// `uploads`.
pub(super) fn waits_for(dst: usize, src: usize, len: usize, uploads: bool, written: &[(usize, usize)]) -> Waits {
    let source = touches(written, src, src + len);
    if source && uploads {
        return Waits::Yes;
    }
    match source || touches(written, dst, dst + len) {
        true => Waits::ForReaders,
        false => Waits::No,
    }
}

pub(super) enum Waits {
    No,
    ForReaders,
    Yes,
}

pub(super) fn deferred_mirror_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_DEFER_GPU_MIRRORS"))
}
static MIRRORS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

// The GPU destination is authoritative until its normal landing. Never
// defer an early CPU publication that another CPU consumer or alias in this
// submission may require. Unknown callbacks veto the optimization.
#[derive(Default)]
pub(super) struct MirrorPlan {
    allowed: std::collections::HashSet<(usize,usize)>,
}
impl MirrorPlan {
    pub(super) fn for_runs(runs: &[&HostList]) -> Self {
        if !deferred_mirror_on() || !runs.iter().any(|list| list.deferred().has_gpu_placed) { return Self::default(); }
        let mut candidates = Vec::new();
        let mut cpu = Vec::new();
        let mut aliases = Vec::new();
        let mut placed = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for list in runs {
            let key = *list as *const HostList as usize;
            let d = list.deferred();
            if !seen.insert(key) || d.forward_unknown { return Self::default(); }
            cpu.extend(d.forward_unbacked.iter().copied());
            for (i,step) in d.copies.iter().enumerate() {
                match step {
                    &Step::Copy(dst,src,n) => { cpu.push((src,src.saturating_add(n))); cpu.push((dst,dst.saturating_add(n))); }
                    &Step::Fill(_,src,n) => cpu.push((src,src.saturating_add(n))),
                    Step::Texture(s) => { let (at,n) = s.memory(); cpu.push((at,at.saturating_add(n))); }
                    &Step::Plane((at,n),_) => cpu.push((at,at.saturating_add(n))),
                    Step::Host(_,r) => cpu.push(*r),
                    Step::Run(_) => return Self::default(),
                    Step::Refresh(s,at,n) | Step::GpuWrite(s,at,n) => aliases.push((*at,at.saturating_add(*n),std::sync::Arc::as_ptr(s) as usize)),
                    Step::Placed(p) => {
                        let end = p.dst.saturating_add(p.len);
                        cpu.push((p.src,p.src.saturating_add(p.len)));
                        placed.push((p.dst,end,key,i));
                        if p.cpu_source() { cpu.push((p.dst,end)); }
                        else if p.shadow.forward_source_ok() && p.len != 0 {
                            candidates.push((p.dst,end,std::sync::Arc::as_ptr(&p.shadow) as usize,key,i));
                        }
                    }
                }
            }
        }
        if candidates.is_empty() || candidates.len() > 256 { return Self::default(); }
        let mut joined = Vec::new(); join_ranges(&mut joined,cpu);
        let mut out = Self::default();
        for (a,b,owner,key,i) in candidates {
            MIRRORS[0].fetch_add(1, Ordering::Relaxed);
            if touches(&joined,a,b) || aliases.iter().any(|&(lo,hi,s)| s != owner && lo < b && a < hi)
                || placed.iter().any(|&(lo,hi,k,j)| (k,j)!=(key,i) && lo<b && a<hi) { continue; }
            out.allowed.insert((key,i));
            MIRRORS[1].fetch_add(1, Ordering::Relaxed);
        }
        out
    }
    pub(super) fn skips(&self, list: &HostList, i: usize, len: usize) -> bool {
        if self.allowed.contains(&(list as *const HostList as usize,i)) {
            MIRRORS[2].fetch_add(1, Ordering::Relaxed);
            MIRRORS[3].fetch_add(len as u64, Ordering::Relaxed);
            true
        } else { false }
    }
}

/// Whether a step of `runs` reads one of `ranges` on the CPU.
pub(super) fn read_by(runs: &[&HostList], mut ranges: Vec<(usize, usize)>) -> bool {
    join_ranges(&mut ranges, []);
    runs.iter().any(|list| {
        list.deferred().copies.iter().any(|step| match step {
            &Step::Copy(_, src, len) | &Step::Fill(_, src, len) => touches(&ranges, src, src + len),
            Step::Texture(staging) => {
                let (at, len) = staging.memory();
                touches(&ranges, at, at + len)
            }
            &Step::Plane((at, len), _) => touches(&ranges, at, at.saturating_add(len)),
            Step::Host(_, (from, to)) => touches(&ranges, *from, *to),
            Step::Placed(p) => p.from.is_some() && touches(&ranges, p.src, p.src + p.len),
            _ => false,
        })
    })
}

/// Everything recorded so far is done, and seen, before what follows.
///
/// # Safety
/// An open list.
fn enhanced_barriers(host: &Host) -> bool {
    static ENHANCED: OnceLock<bool> = OnceLock::new();
    *ENHANCED.get_or_init(|| {
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        // SAFETY: a feature structure of its size.
        let known = unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS12,
                (&raw mut o).cast(),
                size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32,
            )
        };
        known.is_ok() && o.EnhancedBarriersSupported.as_bool()
    })
}

unsafe fn wait_for_all(host: &Host, list: &ID3D12GraphicsCommandList) {
    // SAFETY: the caller's.
    unsafe {
        if enhanced_barriers(host) && let Ok(list) = list.cast::<ID3D12GraphicsCommandList7>() {
            let all = [D3D12_GLOBAL_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_ALL,
                SyncAfter: D3D12_BARRIER_SYNC_ALL,
                AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
            }];
            list.Barrier(&[D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_GLOBAL,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 {
                    pGlobalBarriers: all.as_ptr(),
                },
            }]);
            return;
        }
        let alias = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                    pResourceBefore: std::mem::ManuallyDrop::new(None),
                    pResourceAfter: std::mem::ManuallyDrop::new(None),
                }),
            },
        };
        let uav = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: std::mem::ManuallyDrop::new(None),
                }),
            },
        };
        list.ResourceBarrier(&[alias, uav]);
    }
}

/// The host copy of `[src, src + len)` if shaders write it: what it holds at
/// a place in a list is not what title memory holds at submission.
fn shaders_own(src: usize, len: usize) -> Option<std::sync::Arc<Shadow>> {
    crate::shadow::peek(src as u64, len as u64).filter(|s| s.written() && !s.in_place())
}

impl HostList {
    /// Copies `len` bytes of title memory at `src` to `dst`, at this place of
    /// the list (see the file). `false` if it is to be done at submission.
    pub(crate) fn place_copy(&self, dst: usize, src: usize, len: usize) -> bool {
        if crate::heapfeed::overlaps(dst as u64,len as u64) || crate::heapfeed::overlaps(src as u64,len as u64) {return false;}
        if !on() {
            return false;
        }
        let Some(host) = host() else {
            return false;
        };
        let Some(to) = crate::shadow::peek(dst as u64, len as u64).filter(|s| !s.in_place()) else {
            return false;
        };
        let own = shaders_own(src, len);
        let scratch = match &own {
            Some(_) => None,
            None if len <= MOST => match self.scratch_at(len as u64) {
                Some(scratch) => Some(scratch),
                None => return false,
            },
            None => return false,
        };
        let at = to.offset(dst as u64);
        // What the title's CPU wrote around and under it so far goes first.
        to.refresh(self, dst as u64, len as u64);
        // SAFETY (both): an open list; live buffers (the list holds the
        // copies and its scratch memory), ranges inside them.
        unsafe { wait_for_all(host, &self.list) };
        match (&own, &scratch) {
            (Some(from), _) => {
                from.refresh(self, src as u64, len as u64);
                let offset = from.offset(src as u64);
                if from.buffer.as_raw() == to.buffer.as_raw() {
                    let Some(between) = self.between(host, len as u64) else {
                        return false;
                    };
                    unsafe {
                        self.list.CopyBufferRegion(&between, 0, &from.buffer, offset, len as u64);
                        self.list.ResourceBarrier(&[transition(&between, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                        wait_for_all(host, &self.list);
                        self.list.CopyBufferRegion(&to.buffer, at, &between, 0, len as u64);
                    }
                } else {
                    unsafe { self.list.CopyBufferRegion(&to.buffer, at, &from.buffer, offset, len as u64) };
                }
                STATS[2].fetch_add(1, Ordering::Relaxed);
            }
            (None, Some((from, offset, _))) => unsafe {
                self.list.CopyBufferRegion(&to.buffer, at, from, *offset, len as u64);
            },
            (None, None) => return false,
        }
        unsafe { wait_for_all(host, &self.list) };
        STATS[0].fetch_add(1, Ordering::Relaxed);
        STATS[1].fetch_add(len as u64, Ordering::Relaxed);
        to.gpu_writes(self, dst as u64, len as u64);
        let mut deferred = self.deferred();
        deferred.placed_written(dst, len, to.clone());
        deferred.has_gpu_placed |= scratch.is_none();
        deferred.copies.push(Step::Placed(Placed {
            dst,
            src,
            len,
            shadow: to,
            from: scratch.map(|s| s.2 as usize),
            source: if super::card_steps::forward_on() { own } else { None },
        }));
        self.changed_something();
        true
    }

    /// For a copy of `[src, src + len)` into a texture: a buffer (readable by
    /// copies) that holds what shaders wrote there, at this place of the list.
    /// `None` where shaders do not write it.
    pub(crate) fn place_source(&self, src: usize, len: usize) -> Option<ID3D12Resource> {
        if crate::wc65::overlap(src as u64,len as u64){crate::wc65::stop("CPU constant source is native WC",src as u64,len as u64);}
        if crate::heapfeed::overlaps(src as u64,len as u64){crate::heapfeed::cpu_read(src as u64,len as u64);return None;}
        if !on() {
            return None;
        }
        let host = host()?;
        let from = shaders_own(src, len)?;
        let between = self.between(host, len as u64)?;
        from.refresh(self, src as u64, len as u64);
        STATS[3].fetch_add(1, Ordering::Relaxed);
        // SAFETY: an open list; live buffers, ranges inside them.
        unsafe {
            wait_for_all(host, &self.list);
            self.list.CopyBufferRegion(&between, 0, &from.buffer, from.offset(src as u64), len as u64);
            self.list.ResourceBarrier(&[transition(&between, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            wait_for_all(host, &self.list);
        }
        Some(between)
    }

    /// A buffer on the card for this recording alone.
    fn between(&self, host: &Host, len: u64) -> Option<ID3D12Resource> {
        let buffer = host.uav_buffer(len.next_multiple_of(1 << 16))?;
        name(&buffer, || "bytes between copies".into());
        self.keep(&buffer);
        Some(buffer)
    }
}

#[cfg(test)]
mod tests {
    /// What copies with two sides cost to make (ignored: a measurement for
    /// `VICTORY_CARD_ALL`): buffers of 64 KiB on the card and in the PC's
    /// memory.
    #[test]
    #[ignore]
    fn small_buffers_cost() {
        let Some(host) = super::host() else {
            return;
        };
        const N: usize = 1000;
        let used = || host.video_memory().map_or(0, |m| m[1] >> 20);
        let before = used();
        let t = std::time::Instant::now();
        let card: Vec<_> = (0..N).map(|_| host.uav_buffer(1 << 16)).collect();
        let card_us = t.elapsed().as_micros() as f64 / N as f64;
        let after = used();
        let t = std::time::Instant::now();
        let pc: Vec<_> = (0..N).map(|_| host.shared_buffer(1 << 16)).collect();
        let pc_us = t.elapsed().as_micros() as f64 / N as f64;
        println!(
            "{N} buffers of 64 KiB: on the card {card_us:.0} us each, {} MB of its memory; in the PC's memory {pc_us:.0} us each",
            after.saturating_sub(before)
        );
        drop((card, pc));
    }
}

#[cfg(test)]
#[test]
fn stage14_native_containment_rejects_partial_and_overflow() {
    assert!(contained(100, 300, 100, 200));
    assert!(contained(100, 300, 200, 100));
    assert!(!contained(100, 300, 200, 101));
    assert!(!contained(100, 300, 99, 20));
    assert!(!contained(100, usize::MAX, usize::MAX, 1));
    assert!(!contained(100, 300, 200, 0));
}
