//! Textures shaders write that the title's own code then reads on the CPU.
//! On the console the CPU and the GPU share memory, so what a compute pass
//! stores into a texture is in title memory for the CPU to read. Here it stays
//! in the texture's host copy. The title's water is one: its wave passes write
//! a 256x256 height map (R32_FLOAT) and a displacement map (R32G32_FLOAT), and
//! its CPU code samples both, which is what floating objects rest on; it read memory
//! nothing had written (run rw1, `VICTORY_READ_WATCH=1`: about 30 places in
//! the title read those two kinds), and floating objects sank.
//!
//! For textures of the kinds in `VICTORY_TEXTURE_BACK` (comma-separated
//! `<width>x<height>f<format>`; unset or `1`: the four water formats found by
//! the upstream trace; `0`: none), a list in which shaders write one copies it
//! into a read-back buffer of ours when it closes, and once the list has run
//! the texels are tiled into the texture's title memory in the console's
//! layout, as the console's GPU would have left them.
//!
//! shortcut: by kind, not by texture: textures of those kinds the title never
//! reads are copied back too (about a megabyte per such list). The copy shows
//! what the list's last write left; a title read in between sees the frame
//! before, as it would before the console's GPU has run.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;

use crate::object::This;

/// The kinds copied back: (width, height, format).
fn kinds() -> &'static [(u64, u32, u32)] {
    static KINDS: OnceLock<Vec<(u64, u32, u32)>> = OnceLock::new();
    KINDS.get_or_init(|| {
        const DEFAULT: &str = "256x256f41,256x256f16,64x64f16,128x128f36";
        let list = match std::env::var("VICTORY_TEXTURE_BACK").as_deref() {
            Ok("1") | Err(_) => DEFAULT.to_owned(),
            Ok(spec) => spec.to_owned(),
        };
        let kinds: Vec<(u64, u32, u32)> = list
            .split(',')
            .filter_map(|k| {
                let (size, format) = k.trim().split_once('f')?;
                let (w, h) = size.split_once('x')?;
                Some((w.parse().ok()?, h.parse().ok()?, format.parse().ok()?))
            })
            .collect();
        if !kinds.is_empty() {
            tracing::info!(?kinds, "textures of these kinds that shaders write are copied back into title memory (VICTORY_TEXTURE_BACK)");
        }
        kinds
    })
}

/// Whether title texture `resource` is of a kind copied back.
pub(crate) fn wanted(resource: This) -> bool {
    let kinds = kinds();
    !kinds.is_empty()
        && crate::resource::texture_kind(resource).is_some_and(|k| kinds.contains(&k))
}

/// An outstanding write to a specific allocation. Mapping and resource
/// changes invalidate only the writes that could touch the replaced memory.
pub(crate) struct Ticket {
    owner: usize,
    tiled: bool,
    at: usize,
    end: usize,
    valid: AtomicBool,
    index_key: Option<TicketKey>,
    /// Held while a copy of it lands ([`land`]); an invalidation waits for
    /// it, so that nothing lands in memory after it was found changed.
    busy: Mutex<()>,
}

/// Whether landing copies back takes one lock per texture and lands only
/// the latest copy of each texture of a list (`VICTORY_READBACK_LATEST`, on
/// unless `=0`: every copy, under the one lock of all textures, as before).
/// After VIctory-xmem 9f573f8e (lobomfz, GPL-3.0-or-later, as this).
fn latest_only() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_READBACK_LATEST").is_none_or(|v| v != "0"))
}

// Length classes provide an exact lower bound on the start of any
// interval which can overlap a mapping change. A one-page remap no longer
// upgrades every outstanding Weak (twice, on unmap and map). Large tickets
// stay in their own classes; no page-by-page index or unbounded duplication.
// The owner index also makes resource destruction proportional to that owner.
type TicketKey = (u32, usize, u64); // ceil(log2(length)), start, unique id
fn ticket_class(len: usize) -> u32 { usize::BITS - len.saturating_sub(1).leading_zeros() }
fn class_limit(class: u32) -> usize { 1usize.checked_shl(class).unwrap_or(usize::MAX) }

#[derive(Clone, Copy)]
enum Invalidation { Owner(usize), TextureAt(usize), Range(usize, usize) }
impl Invalidation {
    fn matches(self, t: &Ticket) -> bool {
        match self {
            Self::Owner(owner) => t.owner == owner,
            Self::TextureAt(at) => t.tiled && t.at == at,
            Self::Range(at, end) => at < t.end && t.at < end,
        }
    }
}
struct TicketIndex {
    sizes: BTreeMap<u32, BTreeMap<(usize, u64), Weak<Ticket>>>,
    owners: BTreeMap<usize, BTreeSet<TicketKey>>,
}
impl TicketIndex {
    const fn new() -> Self { Self { sizes: BTreeMap::new(), owners: BTreeMap::new() } }
    fn insert(&mut self, key: TicketKey, owner: usize, weak: Weak<Ticket>) {
        self.sizes.entry(key.0).or_default().insert((key.1, key.2), weak);
        self.owners.entry(owner).or_default().insert(key);
    }
    fn remove(&mut self, key: TicketKey, owner: usize) {
        if let Some(group) = self.sizes.get_mut(&key.0) {
            group.remove(&(key.1, key.2));
            if group.is_empty() { self.sizes.remove(&key.0); }
        }
        if let Some(group) = self.owners.get_mut(&owner) {
            group.remove(&key);
            if group.is_empty() { self.owners.remove(&owner); }
        }
    }
    fn get(&self, key: TicketKey) -> Option<&Weak<Ticket>> {
        self.sizes.get(&key.0)?.get(&(key.1, key.2))
    }
    fn candidates(&self, which: Invalidation, mut visit: impl FnMut(&Weak<Ticket>)) {
        match which {
            Invalidation::Owner(owner) => {
                if let Some(keys) = self.owners.get(&owner) {
                    for &key in keys { if let Some(weak) = self.get(key) { visit(weak); } }
                }
            }
            Invalidation::TextureAt(at) => {
                for group in self.sizes.values() {
                    for (_, weak) in group.range((at, 0)..=(at, u64::MAX)) { visit(weak); }
                }
            }
            Invalidation::Range(at, end) => {
                // With zero length preserve the old strict overlap predicate:
                // a ticket spanning the point can still be invalidated.
                for (&class, group) in &self.sizes {
                    let first = at.saturating_sub(class_limit(class).saturating_sub(1));
                    if first < end {
                        for (_, weak) in group.range((first, 0)..(end, 0)) { visit(weak); }
                    }
                }
            }
        }
    }
}
struct Tickets { old: Vec<Weak<Ticket>>, index: TicketIndex }
static TICKETS: Mutex<Tickets> = Mutex::new(Tickets { old: Vec::new(), index: TicketIndex::new() });
// A final Arc can be dropped by an invalidator while TICKETS is locked.
// Never take that mutex in Drop. Queue removals separately and drain on
// the next registry operation; lock order is TICKETS -> RETIRED only.
static RETIRED: Mutex<Vec<(TicketKey, usize)>> = Mutex::new(Vec::new());
static NEXT_TICKET: AtomicU64 = AtomicU64::new(1);
static LIVE: AtomicUsize = AtomicUsize::new(0);
static LINEAR: AtomicUsize = AtomicUsize::new(0);
fn stage40_ticket_index() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE40_TICKET_INDEX"))
}
fn reap(index: &mut TicketIndex) {
    let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
    for (key, owner) in retired.drain(..) { index.remove(key, owner); }
}
fn track(owner: usize, at: usize, end: usize, tiled: bool) -> Arc<Ticket> {
    let index_key = stage40_ticket_index().then(|| (ticket_class(end.saturating_sub(at)), at,
        NEXT_TICKET.fetch_add(1, Ordering::Relaxed)));
    let ticket = Arc::new(Ticket { owner, tiled, at, end, valid: AtomicBool::new(true), busy: Mutex::new(()), index_key });
    let mut tickets = TICKETS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(key) = index_key {
        reap(&mut tickets.index);
        tickets.index.insert(key, owner, Arc::downgrade(&ticket));
    } else {
        tickets.old.retain(|weak| weak.strong_count() != 0);
        tickets.old.push(Arc::downgrade(&ticket));
    }
    LIVE.fetch_add(1, Ordering::Release);
    if !tiled { LINEAR.fetch_add(1, Ordering::Release); }
    ticket
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if let Some(key) = self.index_key {
            RETIRED.lock().unwrap_or_else(|e| e.into_inner()).push((key, self.owner));
        }
        if !self.tiled { LINEAR.fetch_sub(1, Ordering::Release); }
        LIVE.fetch_sub(1, Ordering::Release);
    }
}

impl Ticket {
    #[cfg(test)]
    pub(crate) fn test_linear(at: usize, len: usize) -> Arc<Self> {
        track(at, at, at + len, false)
    }
    /// Register a checked guest destination while the mapping that supplied
    /// its address is held. An address reused later cannot revive this ticket.
    pub(crate) fn linear(owner: This, offset: u64, len: usize) -> Option<Arc<Self>> {
        let _mapping = crate::watch::title_memory_reading();
        let (base, size) = crate::resource::buffer_bytes(owner)?;
        if offset.checked_add(len as u64)? > size || len == 0 || base.is_null() { return None; }
        let at = (base as usize).checked_add(usize::try_from(offset).ok()?)?;
        Some(track(owner as usize, at, at.checked_add(len)?, false))
    }

    pub(crate) fn range(&self) -> (usize, usize) { (self.at, self.end) }
    pub(crate) fn valid(&self) -> bool { self.valid.load(Ordering::Acquire) }

    /// No GPU wait here. The caller already observed completion. Serialize
    /// only this publication with destruction and the existing mapping gate.
    pub(crate) fn publish(&self, write: impl FnOnce()) -> bool {
        if !self.valid.load(Ordering::Acquire) { return false; }
        let _mapping = crate::watch::title_memory_reading();
        let _busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        if !self.valid.load(Ordering::Acquire) { return false; }
        write();
        true
    }
}

fn invalidate(which: Invalidation) {
    if !tracking() { return; }
    let mut hit = Vec::new();
    let mut examined = 0u64;
    {
        let mut tickets = TICKETS.lock().unwrap_or_else(|e| e.into_inner());
        let mut visit = |weak: &Weak<Ticket>| {
            examined += 1;
            let Some(ticket) = weak.upgrade() else { return false; };
            if which.matches(&ticket) {
                // Do not skip already invalid tickets: the first invalidator
                // might still be waiting for their in-progress publication.
                ticket.valid.store(false, Ordering::Release);
                hit.push(ticket);
            }
            true
        };
        if stage40_ticket_index() {
            reap(&mut tickets.index);
            tickets.index.candidates(which, |weak| { visit(weak); });
        } else {
            tickets.old.retain(|weak| visit(weak));
        }
    }
    if stage40_ticket_index() {
        static CALLS: AtomicU64 = AtomicU64::new(0);
        static SCANNED: AtomicU64 = AtomicU64::new(0);
        static HIT: AtomicU64 = AtomicU64::new(0);
        SCANNED.fetch_add(examined, Ordering::Relaxed);
        HIT.fetch_add(hit.len() as u64, Ordering::Relaxed);
        let calls = CALLS.fetch_add(1, Ordering::Relaxed) + 1;
        if calls.is_power_of_two() {
            tracing::info!(calls, candidates = SCANNED.load(Ordering::Relaxed),
                hits = HIT.load(Ordering::Relaxed), live = LIVE.load(Ordering::Relaxed),
                "stage40 indexed publication invalidations (cumulative)");
        }
    }
    // Never hold the registry while waiting for a publication. Preserve
    // both the old invalidation and the old busy-lock lifetime guarantee.
    for ticket in hit { drop(ticket.busy.lock().unwrap_or_else(|e| e.into_inner())); }
}

pub(crate) fn released(owner: usize) { invalidate(Invalidation::Owner(owner)); }
pub(crate) fn tracks_linear() -> bool { LINEAR.load(Ordering::Acquire) != 0 }
pub(crate) fn replaced(at: usize) { invalidate(Invalidation::TextureAt(at)); }
pub(crate) fn remapped(at: usize, len: usize) {
    invalidate(Invalidation::Range(at, at.saturating_add(len)));
}

#[test]
fn stage40_ticket_index_matches_full_overlap_and_owner_scan() {
    let base = 0x1234_0000usize;
    let tickets = [track(11, base, base+1, false),
        track(12, base+3, base+8193, true),
        track(11, base-0x100000, base+16, false),
        track(13, base+65536, base+65536+64, true),
        track(12, base+3, base+4, false)];
    let mut index = TicketIndex::new();
    let mut keys = Vec::new();
    for (id, t) in tickets.iter().enumerate() {
        let key = (ticket_class(t.end-t.at), t.at, id as u64);
        index.insert(key, t.owner, Arc::downgrade(t));
        keys.push(key);
    }
    let addresses = [base-0x100001, base-1, base, base+1, base+3,
        base+16, base+8193, base+65536, base+65536+64, usize::MAX];
    let check = |index: &TicketIndex, which: Invalidation, live: &[Arc<Ticket>]| {
        let mut found = Vec::new();
        index.candidates(which, |w| {
            if let Some(t) = w.upgrade().filter(|t| which.matches(t)) {
                found.push(Arc::as_ptr(&t) as usize);
            }
        });
        let mut expected: Vec<_> = live.iter().filter(|t| which.matches(t))
            .map(|t| Arc::as_ptr(t) as usize).collect();
        found.sort_unstable(); expected.sort_unstable();
        assert_eq!(found, expected);
    };
    for at in addresses {
        for len in [0usize, 1, 4, 16, 65536, usize::MAX] {
            check(&index, Invalidation::Range(at, at.saturating_add(len)), &tickets);
        }
        check(&index, Invalidation::TextureAt(at), &tickets);
    }
    check(&index, Invalidation::Owner(11), &tickets);
    index.remove(keys[0], tickets[0].owner);
    check(&index, Invalidation::Owner(11), &tickets[1..]);
    check(&index, Invalidation::Range(base, base+1), &tickets[1..]);
}

/// Called inside the mapping transition after a successful VirtualFree.
/// A failed free leaves the producer's publication valid.
pub(crate) fn tracking() -> bool { LIVE.load(Ordering::Acquire) != 0 }

pub(crate) struct Target {
    pub(crate) copy: Arc<crate::resource::HostTexture>,
    layout: victory_formats::texture::Layout,
    ticket: Arc<Ticket>,
}

impl Target {
    pub(crate) fn new(resource: This) -> Option<Self> {
        // Keep the host copy independently of the title's resource lifetime.
        let copy = crate::resource::host_copy(resource)?;
        let _mapping = crate::watch::title_memory_reading();
        let (layout, at, size) = crate::resource::title_texture(resource)?;
        let end = at.checked_add(size).filter(|&end| at != 0 && end > at)?;
        let ticket = track(resource as usize, at, end, true);
        Some(Self { copy, layout, ticket })
    }

    pub(crate) fn owner(&self) -> usize { self.ticket.owner }
}

/// The readback resources and the allocation the pixels belong to.
pub(crate) struct Back {
    buffer: ID3D12Resource,
    /// Its bytes, the size it goes back to the pool by ([`read_back_pool`]).
    size: u64,
    footprints: Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
    rows: Vec<u32>,
    mips: u32,
    layout: victory_formats::texture::Layout,
    ticket: Arc<Ticket>,
    overwrite: Overwrite,
}

/// Whether read-back buffers of textures copied back are kept for the next copy of the same size
/// (`VICTORY_READBACK_POOL=1`, on by default; `0`: one made for each copy and let go, as before;
/// `ab`: by turns every 20 seconds, said in the log).
///
/// Why: making one (`CreateCommittedResource`, a kernel allocation) at each list's close was some 3 %
/// of the list threads' busy time in the world, ~10 copies a frame of the same few sizes (RTX 4070,
/// Ryzen 5 5600X, Series S, 2026-11-30). A buffer goes back when its `Back` is let go: with the list's
/// deferred steps at its reset, after the list has run and [`land`] has read it. Kept (`ab`, 25
/// neighbouring 20 s windows): the list threads' translating 12.5 ms a frame less in all (24 of 25),
/// the frame median 0.85 ms less (23 of 25).
fn read_back_pool() -> bool {
    static MODE: OnceLock<u8> = OnceLock::new();
    let mode = *MODE.get_or_init(|| match std::env::var("VICTORY_READBACK_POOL").ok().as_deref().map(str::trim) {
        Some("0") => 0,
        Some("ab") => {
            tracing::info!("read-back buffers of textures copied back kept by turns, 20 seconds each (VICTORY_READBACK_POOL=ab)");
            2
        }
        _ => 1,
    });
    if mode != 2 {
        return mode == 1;
    }
    static STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(2);
    let unix_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let on = (unix_ms / 20_000).is_multiple_of(2);
    if STATE.swap(u8::from(on), Ordering::Relaxed) != u8::from(on) {
        tracing::info!("readback-pool switch {unix_ms} {}", if on { "on" } else { "off" });
    }
    on
}

/// Read-back buffers let go, by size ([`read_back_pool`]).
struct Kept(ID3D12Resource);

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Kept {}

static POOL: Mutex<Vec<(u64, Kept)>> = Mutex::new(Vec::new());

/// The bytes of the buffers in [`POOL`] now (changed under its lock): memory of the PC that no list
/// holds, for the lines that say where the PC's memory is.
static POOL_BYTES: AtomicU64 = AtomicU64::new(0);

/// The bytes of read-back buffers kept for the next copy ([`read_back_pool`]).
pub(crate) fn pool_bytes() -> u64 {
    POOL_BYTES.load(Ordering::Relaxed)
}

// Keep a small exact-size working set instead of dropping all completed
// readbacks on every pressure sweep. The old path remains selectable.
fn stage39_readback_warm() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE39_READBACK_WARM"))
}
const WARM_BYTES: u64 = 8 << 20;
static WARM_STATS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
fn warm_limit(pressured: bool, critical: bool) -> u64 {
    if critical { 0 } else if pressured { WARM_BYTES } else { u64::MAX }
}

/// Pressure maintenance: free oldest idle buffers down to the bounded
/// warm working set, or all of them on critical commit. No in-flight
/// resources are touched. Release COM references outside the pool lock.
pub(crate) fn trim_pool() {
    let limit = if stage39_readback_warm() {
        warm_limit(true, crate::residency::critical_commit())
    } else { 0 };
    let gone = {
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        let mut bytes = POOL_BYTES.load(Ordering::Relaxed);
        let mut count = 0;
        while count < pool.len() && bytes > limit {
            bytes = bytes.saturating_sub(pool[count].0);
            count += 1;
        }
        if count == 0 { return; }
        POOL_BYTES.store(bytes, Ordering::Relaxed);
        pool.drain(..count).collect::<Vec<_>>()
    };
    let bytes = gone.iter().map(|(bytes, _)| *bytes).sum();
    crate::idle_release::release(gone, bytes);
}

/// The most buffers kept.
const POOL_MOST: usize = 64;

/// A read-back buffer of `size` bytes: one kept, else a new one.
fn read_back_buffer(host: &crate::host::Host, size: u64) -> Option<ID3D12Resource> {
    if read_back_pool() {
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = pool.iter().position(|(s, _)| *s == size) {
            POOL_BYTES.fetch_sub(size, Ordering::Relaxed);
            if stage39_readback_warm() { WARM_STATS[0].fetch_add(1, Ordering::Relaxed); }
            return Some(if stage39_readback_warm() { pool.remove(i).1.0 } else { pool.swap_remove(i).1.0 });
        }
    }
    if stage39_readback_warm() {
        let misses = WARM_STATS[1].fetch_add(1, Ordering::Relaxed) + 1;
        if misses == 1 || misses.is_multiple_of(1024) {
            tracing::info!(hits = WARM_STATS[0].load(Ordering::Relaxed), misses,
                kept = WARM_STATS[2].load(Ordering::Relaxed), bytes = pool_bytes(),
                "stage39 readback pool (cumulative)");
        }
    }
    host.read_back_buffer(size)
}

impl Drop for Back {
    fn drop(&mut self) {
        if !read_back_pool() { return; }
        let warm = stage39_readback_warm();
        let pressured = crate::residency::pressured();
        let limit = if warm { warm_limit(pressured, crate::residency::critical_commit()) }
            else if pressured { 0 } else { u64::MAX };
        if limit == 0 { return; }
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        if pool.len() < POOL_MOST && POOL_BYTES.load(Ordering::Relaxed).saturating_add(self.size) <= limit {
            pool.push((self.size, Kept(self.buffer.clone())));
            POOL_BYTES.fetch_add(self.size, Ordering::Relaxed);
            if warm { WARM_STATS[2].fetch_add(1, Ordering::Relaxed); }
        }
    }
}

impl Back {
    pub(crate) fn range(&self) -> (usize, usize) {
        (self.ticket.at, self.ticket.end)
    }
}

// The proof is made from the actual D3D12 footprint at recording time.
// The ticket is still checked and the destination queried at publication.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Overwrite { Preserve, Full, Linear }

fn stage38_full_overwrite() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE38_FULL_OVERWRITE"))
}
fn stage38_linear_publish() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE38_LINEAR_PUBLISH"))
}
static STAGE38_OVERWRITE: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

fn overwrite(layout: &victory_formats::texture::Layout, size: usize,
    footprints: &[D3D12_PLACED_SUBRESOURCE_FOOTPRINT], rows: &[u32], row_bytes: &[u64],
) -> Overwrite {
    let ([footprint], [rows], [row_bytes]) = (footprints, rows, row_bytes) else { return Overwrite::Preserve };
    let f = footprint.Footprint;
    let d = &layout.desc;
    let bytes = u64::from(d.width) * u64::from(d.element_bytes);
    if layout.size != size as u64 || !layout.full_overwrite_2d()
        || f.Width != d.width || f.Height != d.height || f.Depth != 1
        || *rows != d.height || *row_bytes != bytes || u64::from(f.RowPitch) < bytes
    { return Overwrite::Preserve; }
    if d.swizzle == victory_formats::texture::Swizzle::LINEAR && u64::from(f.RowPitch) == bytes {
        Overwrite::Linear
    } else { Overwrite::Full }
}

// Do not convert the old failed-read/no-publication case into a partial
// write. Only take the fast path for fully committed, ordinary readable
// and writable mappings. Soft/lazy views and guarded pages retain the
// original read_into path. This runs under the existing mapping gate and
// ticket lock; the final copy still uses copy_mapped and watch notifications.
fn overwrite_destination(at: usize, len: usize) -> bool {
    use windows_sys::Win32::System::Memory::{VirtualQuery, MEMORY_BASIC_INFORMATION,
        MEM_COMMIT, PAGE_READWRITE, PAGE_WRITECOPY, PAGE_EXECUTE_READWRITE,
        PAGE_EXECUTE_WRITECOPY, PAGE_NOCACHE, PAGE_WRITECOMBINE};
    if len == 0 || !crate::watch::soft_runs(at, len).is_empty() { return false; }
    let Some(end) = at.checked_add(len) else { return false; };
    let mut p = at;
    while p < end {
        // SAFETY: VirtualQuery writes a plain structure and never touches p.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let queried = unsafe { VirtualQuery(p as *const _, &mut info, std::mem::size_of_val(&info)) };
        if queried == 0 || info.State != MEM_COMMIT
            || !matches!(info.Protect & !(PAGE_NOCACHE | PAGE_WRITECOMBINE),
                PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY)
        { return false; }
        let Some(next) = (info.BaseAddress as usize).checked_add(info.RegionSize) else { return false; };
        if next <= p || info.BaseAddress as usize > p { return false; }
        p = next;
    }
    true
}

// Stage 39: a bounded per-page metadata query, not a walk to the end of
// the allocation. Never cache protection across remaps or VirtualProtect.
// A nonresident/unknown page is NOT proof of absence: the caller falls back
// to the original preservation read, with its existing soft-view semantics.
fn stage39_readback_pages() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE39_READBACK_PAGES"))
}

// PSAPI_WORKING_SET_EX_BLOCK: Valid at bit 0, Win32Protection at bits
// 4..15 (11 bits), Bad at bit 31. Only trust protection when Valid is set.
// Do not admit PAGE_GUARD, NOACCESS, read-only or unknown protection.
fn writable_working_set_page(flags: usize) -> bool {
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, PAGE_WRITECOPY,
        PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_NOCACHE, PAGE_WRITECOMBINE};
    let protect = ((flags >> 4) & 0x7ff) as u32;
    flags & 1 != 0 && flags & (1usize << 31) == 0
        && matches!(protect & !(PAGE_NOCACHE | PAGE_WRITECOMBINE),
            PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY)
}

fn overwrite_destination_pages(at: usize, len: usize) -> bool {
    use windows_sys::Win32::System::ProcessStatus::{K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    const PAGE: usize = 4096;
    // Bound the work done under the mapping gate. Large textures and soft
    // views retain the preservation path rather than walking many pages.
    const MAX_PAGES: usize = 512;
    let Some(end) = at.checked_add(len) else { return false; };
    if at == 0 || len == 0 { return false; }
    let last_byte = end - 1;
    let (first, last) = (at / PAGE, last_byte / PAGE);
    let pages = last - first + 1;
    if pages > MAX_PAGES || !crate::watch::soft_runs(at, len).is_empty() { return false; }
    // Same bounded query used by texture::readable, but require writable
    // protection, not just residency. Called under the ticket and mapping
    // locks; the final publication still uses the fault-contained copy.
    let mut info: [PSAPI_WORKING_SET_EX_INFORMATION; 256] = unsafe { std::mem::zeroed() };
    for start in (0..pages).step_by(info.len()) {
        let n = (pages - start).min(info.len());
        for (i, entry) in info[..n].iter_mut().enumerate() {
            entry.VirtualAddress = ((first + start + i) * PAGE) as *mut _;
            entry.VirtualAttributes.Flags = 0;
        }
        // SAFETY: n initialized entries, a bounded buffer, our own process.
        let ok = unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), info.as_mut_ptr().cast(),
            (n * std::mem::size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32) } != 0;
        if !ok || info[..n].iter().any(|entry| !writable_working_set_page(unsafe { entry.VirtualAttributes.Flags })) {
            return false;
        }
    }
    true
}

static STAGE39_PAGES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
fn overwrite_destination_fast(at: usize, len: usize) -> bool {
    if !stage39_readback_pages() { return overwrite_destination(at, len); }
    let proven = overwrite_destination_pages(at, len);
    STAGE39_PAGES[if proven { 1 } else { 2 }].fetch_add(1, Ordering::Relaxed);
    let n = STAGE39_PAGES[0].fetch_add(1, Ordering::Relaxed) + 1;
    if n == 1 || n.is_multiple_of(1024) {
        tracing::info!(attempts = n, proven = STAGE39_PAGES[1].load(Ordering::Relaxed),
            preservation_fallbacks = STAGE39_PAGES[2].load(Ordering::Relaxed),
            "stage39 bounded readback page proof (cumulative)");
    }
    proven
}

fn overwrite_log(size: usize, full: bool, linear: bool) {
    if !stage38_full_overwrite() { return; }
    let n = STAGE38_OVERWRITE[0].fetch_add(1, Ordering::Relaxed) + 1;
    if full {
        STAGE38_OVERWRITE[1].fetch_add(1, Ordering::Relaxed);
        STAGE38_OVERWRITE[2].fetch_add(size as u64, Ordering::Relaxed);
        if linear {
            STAGE38_OVERWRITE[3].fetch_add(1, Ordering::Relaxed);
            STAGE38_OVERWRITE[4].fetch_add(size as u64, Ordering::Relaxed);
        }
    }
    if n == 1 || n.is_multiple_of(1024) {
        let [published, full, old_bytes_skipped, linear, scratch_bytes_skipped] =
            STAGE38_OVERWRITE.each_ref().map(|v| v.load(Ordering::Relaxed));
        tracing::info!(published, full, old_bytes_skipped, linear, scratch_bytes_skipped,
            "stage38 texture overwrite (cumulative publication attempts and bytes)");
    }
}

/// Records a host copy from a texture already in COPY_SOURCE.
pub(crate) fn record(list: &ID3D12GraphicsCommandList, target: Target) -> Option<Back> {
    if !target.ticket.valid.load(Ordering::Acquire) {
        return None;
    }
    let host = crate::host::host()?;
    let texture = &target.copy.texture;
    // SAFETY: a live texture kept through the command list's state tracking.
    let desc = unsafe { texture.GetDesc() };
    let mips = u32::from(desc.MipLevels.max(1));
    let subresources = mips * u32::from(desc.DepthOrArraySize.max(1));
    let n = subresources as usize;
    let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); n];
    let mut rows = vec![0u32; n];
    let mut row_bytes = [0u64; 1];
    let query_overwrite = n == 1 && stage38_full_overwrite();
    let mut total = 0u64;
    // SAFETY: out arrays of `n` entries.
    unsafe {
        host.device.GetCopyableFootprints(
            &desc,
            0,
            subresources,
            0,
            Some(footprints.as_mut_ptr()),
            Some(rows.as_mut_ptr()),
            query_overwrite.then(|| row_bytes.as_mut_ptr()),
            Some(&mut total),
        )
    };
    // The last footprint's advertised extent can omit row-end padding.
    // The tiler reads a pitched slice, so the mapped buffer must include it.
    for (footprint, &rows) in footprints.iter().zip(&rows) {
        let format = footprint.Footprint;
        let pitched = u64::from(format.RowPitch)
            .checked_mul(u64::from(rows))?
            .checked_mul(u64::from(format.Depth))?;
        total = total.max(footprint.Offset.checked_add(pitched)?);
    }
    let buffer = read_back_buffer(host, total)?;
    for (i, footprint) in footprints.iter().enumerate() {
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(&buffer) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: i as u32 },
        };
        // SAFETY: an open list; the texture is in the copy-source state.
        unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
    }
    let overwrite = if query_overwrite {
        overwrite(&target.layout, target.ticket.end - target.ticket.at, &footprints, &rows, &row_bytes)
    } else { Overwrite::Preserve };
    Some(Back { buffer, size: total, footprints, rows, mips, layout: target.layout, ticket: target.ticket, overwrite })
}

/// Once a list has run: its copies back land, the latest of each texture
/// alone ([`latest_only`]; an earlier one would only be written over).
pub(crate) fn land_all(backs: &[Back]) {
    static SKIPPED: AtomicU64 = AtomicU64::new(0);
    if !latest_only() {
        for back in backs {
            land(back);
        }
        return;
    }
    let key = |back: &Back| (back.ticket.owner, back.ticket.at, back.ticket.end);
    let indexed = crate::host::stage24b_readback() && backs.len() >= 8;
    let selected = indexed.then(|| latest_indices(backs.iter().map(key), backs.len()));
    for (i, back) in backs.iter().enumerate() {
        if selected.as_ref().map_or_else(|| backs[i + 1..].iter().any(|later| key(later) == key(back)), |keep| !keep[i]) {
            let n = SKIPPED.fetch_add(1, Ordering::Relaxed) + 1;
            if n == 1 || n.is_power_of_two() {
                tracing::info!(skipped = n, "texture readbacks left out for a later copy of the same texture in the list (VICTORY_READBACK_LATEST)");
            }
            continue;
        }
        land(back);
    }
}

fn latest_indices<K: Eq + std::hash::Hash>(keys: impl DoubleEndedIterator<Item = K>, len: usize) -> Vec<bool> {
    let mut seen = std::collections::HashSet::with_capacity(len);
    let mut keep = vec![false; len];
    for (i, key) in keys.rev().enumerate() { keep[len - i - 1] = seen.insert(key); }
    keep
}

thread_local! {
    // Bounded per-thread storage; no sharing or retaining large transient textures.
    static TILE_SCRATCH: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

// An invalid ticket is never made valid again. This can reject an already
// invalid readback before it enters the shared mapping queue. A positive
// check cannot authorize a write; land_with still checks under both locks.
fn stage31_stale_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_STAGE31_READBACK_STALE_FAST").is_some_and(|v| v == "1"))
}

fn stage31_already_invalid(ticket: &Ticket) -> bool {
    !ticket.valid.load(Ordering::Acquire)
}

/// Once the list has run, tile its texels back into the same title allocation.
pub(crate) fn land(back: &Back) {
    if stage31_stale_fast() && stage31_already_invalid(&back.ticket) {
        static SKIPPED: AtomicU64 = AtomicU64::new(0);
        let skipped = SKIPPED.fetch_add(1, Ordering::Relaxed) + 1;
        if skipped.is_power_of_two() {
            tracing::info!(skipped, "stage31 stale readbacks rejected before mapping gate (cumulative)");
        }
        return;
    }
    if crate::host::stage24b_readback() && back.range().1.saturating_sub(back.range().0) <= 2 << 20 {
        let used = TILE_SCRATCH.with(|scratch| {
            let Ok(mut scratch) = scratch.try_borrow_mut() else { return false };
            land_with(back, &mut scratch);
            if scratch.capacity() > 2 << 20 || crate::residency::critical_commit() { *scratch = Vec::new(); }
            true
        });
        if used { return; }
    }
    land_with(back, &mut Vec::new());
}

fn land_with(back: &Back, tiled: &mut Vec<u8>) {
    static COPIED: AtomicU64 = AtomicU64::new(0);
    static STALE: AtomicU64 = AtomicU64::new(0);
    let mut phase = crate::timeline::span("readback: acquire mapping gate");
    let _mapping = crate::watch::title_memory_reading();
    phase.next("readback: acquire allocation ticket");
    // This texture's lock alone (`latest_only`), or the lock of all, as before.
    let (_one, _all) = if latest_only() {
        (Some(back.ticket.busy.lock().unwrap_or_else(|e| e.into_inner())), None)
    } else {
        (None, Some(TICKETS.lock().unwrap_or_else(|e| e.into_inner())))
    };
    if !back.ticket.valid.load(Ordering::Acquire) {
        let skipped = STALE.fetch_add(1, Ordering::Relaxed) + 1;
        if skipped.is_power_of_two() {
            tracing::info!(skipped, "skipping texture readbacks whose title allocation changed");
        }
        return;
    }
    phase.next("readback: prepare preserved bytes");
    let (at, end) = back.range();
    let size = end - at;
    // Include the mapping-proof cost in the same timing bucket as the
    // old preservation read, so A/B comparisons do not hide query time.
    let (full, linear, ready) = if back.overwrite == Overwrite::Preserve {
        tiled.resize(size, 0);
        (false, false, crate::host::time_readback(0, || crate::host::read_into(at as *const u8, tiled)))
    } else {
        crate::host::time_readback(0, || {
            let full = overwrite_destination_fast(at, size);
            let linear = full && back.overwrite == Overwrite::Linear && stage38_linear_publish();
            if !linear { tiled.resize(size, 0); }
            let ready = full || crate::host::read_into(at as *const u8, tiled);
            (full, linear, ready)
        })
    };
    if !ready { return; }
    let no_write = D3D12_RANGE { Begin: 0, End: 0 };
    let written = if crate::host::stage24b_readback() { Some(&no_write as *const D3D12_RANGE) } else { None };
    phase.next("readback: map completed GPU buffer");
    let mut data = std::ptr::null_mut();
    // SAFETY: our read-back buffer, written by the list that has run.
    unsafe {
        if back.buffer.Map(0, None, Some(&mut data)).is_err() || data.is_null() {
            return;
        }
    }
    if linear {
        // The tight, one-plane linear footprint is already the exact guest
        // representation. Keep the readback mapped through publication and
        // avoid both the tiler and intermediate scratch. The recorded total
        // includes the full pitched footprint, including this range.
        let offset = back.footprints[0].Offset;
        if offset.checked_add(size as u64).is_none_or(|end| end > back.size) {
            unsafe { back.buffer.Unmap(0, written) };
            return;
        }
        phase.next("readback: write guest bytes");
        let source = unsafe { data.cast::<u8>().add(offset as usize) };
        crate::host::time_readback(2, || crate::host::copy_mapped(at as *mut u8, source, size, true));
        unsafe { back.buffer.Unmap(0, written) };
    } else {
        phase.next("readback: tile subresources");
        for (i, (footprint, &rows)) in back.footprints.iter().zip(&back.rows).enumerate() {
            let (mip, slice) = (i as u32 % back.mips, i as u32 / back.mips);
            let f = footprint.Footprint;
            let pitch = f.RowPitch as usize;
            let len = pitch * rows as usize * f.Depth as usize;
            // SAFETY: the subresource's part of the mapped buffer.
            let linear = unsafe { std::slice::from_raw_parts(data.cast::<u8>().add(footprint.Offset as usize), len) };
            if let Err(e) = crate::host::time_readback(1, || back.layout.tile(tiled, mip, slice, linear, pitch, pitch * rows as usize)) {
                // Counted, not said once: a texture that never lands is one the
                // title's CPU keeps reading stale, after every list that writes it.
                static UNTILED: AtomicU64 = AtomicU64::new(0);
                let failed = UNTILED.fetch_add(1, Ordering::Relaxed) + 1;
                if failed.is_power_of_two() {
                    let d = &back.layout.desc;
                    tracing::warn!(
                        ?e,
                        failed,
                        mip,
                        slice,
                        swizzle = d.swizzle.0,
                        width = d.width,
                        height = d.height,
                        element_bytes = d.element_bytes,
                        "a texture copied back could not be tiled; title memory keeps what it had"
                    );
                }
                // SAFETY: mapped above.
                unsafe { back.buffer.Unmap(0, written) };
                return;
            }
        }
        phase.next("readback: unmap completed GPU buffer");
        // SAFETY: mapped above.
        unsafe { back.buffer.Unmap(0, written) };
        phase.next("readback: write guest bytes");
        crate::host::time_readback(2, || crate::host::copy_mapped(at as *mut u8, tiled.as_ptr(), size, true));
    }
    overwrite_log(size, full, linear);
    phase.end();
    let copied = COPIED.fetch_add(1, Ordering::Relaxed) + 1;
    if copied == 1 || copied.is_multiple_of(128) {
        tracing::info!(copied, bytes = size, "texture readback landed");
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage39_working_set_requires_valid_writable_non_guarded_pages() {
        use windows_sys::Win32::System::Memory::*;
        let flags = |protection: u32| 1 | ((protection as usize) << 4);
        assert!(writable_working_set_page(flags(PAGE_READWRITE)));
        assert!(writable_working_set_page(flags(PAGE_READWRITE | PAGE_WRITECOMBINE)));
        assert!(writable_working_set_page(flags(PAGE_WRITECOPY)));
        assert!(!writable_working_set_page(flags(PAGE_READONLY)));
        assert!(!writable_working_set_page(flags(PAGE_READWRITE | PAGE_GUARD)));
        assert!(!writable_working_set_page(flags(PAGE_NOACCESS)));
        assert!(!writable_working_set_page(flags(PAGE_READWRITE) & !1));
        assert!(!writable_working_set_page(flags(PAGE_READWRITE) | (1usize << 31)));
        assert!(!overwrite_destination_pages(0, 4096));
        assert!(!overwrite_destination_pages(usize::MAX, 2));
        assert!(!overwrite_destination_pages(4096, 0));
        assert!(!overwrite_destination_pages(4096, (512 + 1) * 4096));
    }

    #[test]
    fn stage39_working_set_rejects_decommitted_and_protected_pages() {
        use windows_sys::Win32::System::Memory::*;
        // SAFETY: the allocation belongs exclusively to this test. Touch
        // both pages so the working-set query has a valid resident case.
        unsafe {
            let p = VirtualAlloc(std::ptr::null(), 8192, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
            assert!(!p.is_null());
            p.cast::<u8>().write_volatile(0x37);
            p.cast::<u8>().add(4096).write_volatile(0x38);
            // VirtualLock prevents a pressure-induced false negative in the
            // positive assertion. A failed lock still exercises rejections.
            let locked = VirtualLock(p, 8192) != 0;
            if locked {
                assert!(overwrite_destination_pages(p as usize + 17, 8192 - 17));
                assert_ne!(VirtualUnlock(p, 8192), 0);
            }
            let mut old = 0;
            assert_ne!(VirtualProtect(p.byte_add(4096), 4096, PAGE_READONLY, &mut old), 0);
            assert!(!overwrite_destination_pages(p as usize, 8192));
            assert_ne!(VirtualProtect(p.byte_add(4096), 4096, PAGE_READWRITE | PAGE_GUARD, &mut old), 0);
            assert!(!overwrite_destination_pages(p as usize, 8192));
            assert_ne!(VirtualProtect(p.byte_add(4096), 4096, PAGE_READWRITE, &mut old), 0);
            assert_ne!(VirtualFree(p.byte_add(4096), 4096, MEM_DECOMMIT), 0);
            assert!(!overwrite_destination_pages(p as usize, 8192));
            assert_ne!(VirtualFree(p, 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn stage39_readback_pool_limits_respect_commit_pressure() {
        assert_eq!(warm_limit(true, false), 8 << 20);
        assert_eq!(warm_limit(false, false), u64::MAX);
        assert_eq!(warm_limit(true, true), 0);
        assert_eq!(warm_limit(false, true), 0);
    }

    #[test]
    fn stage38_overwrite_requires_complete_host_footprint_and_allocation() {
        use victory_formats::texture::{Desc, Dimension, Layout, Swizzle};
        let layout = Layout::new(&Desc { dimension: Dimension::Tex2d, width: 64, height: 64,
            depth: 1, mips: 1, element_bytes: 4, block: 1, samples: 1, swizzle: Swizzle::LINEAR }).unwrap();
        let mut f = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        f.Footprint.Width = 64;
        f.Footprint.Height = 64;
        f.Footprint.Depth = 1;
        f.Footprint.RowPitch = 256;
        let size = layout.size as usize;
        assert!(overwrite(&layout, size, &[f], &[64], &[256]) == Overwrite::Linear);
        assert!(overwrite(&layout, size + 256, &[f], &[64], &[256]) == Overwrite::Preserve);
        assert!(overwrite(&layout, size, &[f], &[63], &[256]) == Overwrite::Preserve);
        assert!(overwrite(&layout, size, &[f], &[64], &[252]) == Overwrite::Preserve);
        assert!(overwrite(&layout, size, &[f,f], &[64,64], &[256,256]) == Overwrite::Preserve);
        f.Footprint.RowPitch = 512;
        assert!(overwrite(&layout, size, &[f], &[64], &[256]) == Overwrite::Full);
        f.Footprint.Depth = 2;
        assert!(overwrite(&layout, size, &[f], &[64], &[256]) == Overwrite::Preserve);
    }

    #[test]
    fn stage38_overwrite_refuses_guarded_and_decommitted_destination() {
        use windows_sys::Win32::System::Memory::*;
        // SAFETY: these pages belong exclusively to this test.
        unsafe {
            let p = VirtualAlloc(std::ptr::null(), 8192, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
            assert!(!p.is_null());
            assert!(overwrite_destination(p as usize, 8192));
            let mut old = 0;
            assert_ne!(VirtualProtect(p.byte_add(4096), 4096, PAGE_READWRITE | PAGE_GUARD, &mut old), 0);
            assert!(!overwrite_destination(p as usize, 8192));
            assert_ne!(VirtualProtect(p.byte_add(4096), 4096, PAGE_READWRITE, &mut old), 0);
            assert_ne!(VirtualFree(p.byte_add(4096), 4096, MEM_DECOMMIT), 0);
            assert!(!overwrite_destination(p as usize, 8192));
            assert_ne!(VirtualFree(p, 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn stage37_failed_free_preserves_linear_publication_and_recommit_rejects_old_bytes() {
        use windows_sys::Win32::System::Memory::*;
        // SAFETY: reserve, decommit and recommit a page of this test's own.
        unsafe {
            let p = VirtualAlloc(std::ptr::null(), 8192, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
            assert!(!p.is_null());
            let old = Ticket::test_linear(p as usize + 16, 4);
            let neighbor = Ticket::test_linear(p as usize + 4096, 4);
            // Another resource created over the same bytes does not destroy a live buffer.
            replaced(old.at);
            assert_eq!(crate::free_guest_pages(p as usize, 4096, || 0), 0);
            assert!(old.publish(|| p.cast::<u8>().add(16).write(0x47)));
            assert_ne!(crate::free_guest_pages(p as usize + 100, 1,
                || VirtualFree(p.byte_add(100), 1, MEM_DECOMMIT)), 0);
            assert_eq!(VirtualAlloc(p, 4096, MEM_COMMIT, PAGE_READWRITE), p);
            assert!(!old.publish(|| panic!("a previous allocation wrote into recommitted memory")));
            assert_eq!(p.cast::<u8>().add(16).read(), 0);
            let fresh = Ticket::test_linear(p as usize + 16, 4);
            assert!(fresh.publish(|| p.cast::<u8>().add(16).write(0x8a)));
            assert!(neighbor.valid());
            assert_ne!(crate::free_guest_pages(p as usize, 0, || VirtualFree(p, 0, MEM_RELEASE)), 0);
            assert!(!fresh.valid() && !neighbor.valid());
        }
    }

    #[test]
    fn stage31_early_stale_rejection_does_not_revalidate_a_ticket() {
        let ticket = track(1, 64, 128, true);
        assert!(!stage31_already_invalid(&ticket));
        ticket.valid.store(false, Ordering::Release);
        assert!(stage31_already_invalid(&ticket));
        assert!(stage31_already_invalid(&ticket));
    }

    #[test]
    fn stage24b_latest_indices_match_ordered_suffix_search() {
        for len in 0..128 {
            let keys: Vec<_> = (0..len).map(|i| (i * 13 + i / 7) % 19).collect();
            let expected: Vec<_> = (0..len).map(|i| !keys[i+1..].contains(&keys[i])).collect();
            assert_eq!(latest_indices(keys.iter().copied(), len), expected);
        }
    }

    #[test]
    fn only_readbacks_for_changed_allocations_are_invalidated() {
        let first = track(91, 0x1000, 0x2000, true);
        let next = track(92, 0x2000, 0x3000, true);
        let far = track(93, 0x4000, 0x5000, true);

        remapped(0x0f00, 0x200);
        assert!(!first.valid.load(Ordering::Acquire));
        assert!(next.valid.load(Ordering::Acquire));
        replaced(0x2000);
        assert!(!next.valid.load(Ordering::Acquire));
        assert!(far.valid.load(Ordering::Acquire));

        released(93);
        assert!(!far.valid.load(Ordering::Acquire));
        assert!(track(94, 0x2000, 0x3000, true).valid.load(Ordering::Acquire));
    }
}
