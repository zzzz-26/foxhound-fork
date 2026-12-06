//! Tiles for windows (`VICTORY_WINDOWS_TILED=1`, off): a pool of 64 KiB
//! tiles of memory per kind, to be mapped into the pages of reserved
//! buffers as they are used, and a start-up probe of both kinds
//! (`VICTORY_TILED_PROBE=1`, off).
//!
//! A window of title memory is one run of GPU addresses. Made as a reserved
//! buffer ([`reserved_buffer`]) it takes no memory until a page of it is
//! given a tile ([`take`], [`map`]); a page never given one reads zeros on a
//! card of tiled resources tier 2 or more ([`usable`]).
//!
//! Two kinds of tiles, as the two kinds of one-sided windows:
//! - [`Kind::Plain`]: system memory the CPU maps write-back
//!   (`D3D12_HEAP_TYPE_CUSTOM`, `D3D12_CPU_PAGE_PROPERTY_WRITE_BACK`,
//!   `D3D12_MEMORY_POOL_L0`), as `Host::shared_buffer`: the CPU may read it
//!   back at full speed.
//! - [`Kind::Mapped`]: the card's memory the CPU maps through a resizable
//!   BAR (`D3D12_HEAP_TYPE_GPU_UPLOAD`), as `Host::mapped_card_buffer`. The
//!   CPU should only write it: a read crosses the bus a few bytes at a time.
//!
//! Each kind keeps a list of heaps of 64 MiB (1024 tiles; [`heap_tiles`]) that hold only
//! buffers, with a bit a tile for the free ones. One placed buffer lies
//! over each whole heap and is mapped once: the CPU writes a tile through
//! it ([`Tile::cpu`]), the card reads the tile through the reserved buffer
//! it is mapped into.
//!
//! The rules:
//! - A page is mapped ([`map`]) before `ExecuteCommandLists` of any list
//!   that reads it. The mapping goes to the host's direct queue, the one
//!   the lists run on, so queue order puts it ahead of every such list.
//!   (Another queue would need a fence between the two.)
//! - A tile taken again is zeroed before it is handed out, else the last
//!   owner's bytes would show; a new heap is zero already.
//! - Runtime window tiles go back through [`queue_return`], which keeps
//!   the resource and physical tile until a direct-queue fence after the
//!   unmap completes. Offline probes may use [`give_back`] only after
//!   explicitly waiting for their unmaps. One empty heap per kind is kept.
//! - Never for memory opened in place (`crate::inplace`, a shadow's
//!   `place`): mapping tiles into a heap opened on title memory removed the
//!   device. Only heaps of our own are given out as tiles.
//!
//! - Windows ask for their mappings with [`queue_map`], from any thread
//!   (the threads that refresh a submission's copies among them); they are
//!   issued only by [`map_pending`], which the thread that submits calls
//!   under the submission lock right before it sends lists to the queue.
//!   Mappings issued from other threads while lists were recorded or sent
//!   removed the device elsewhere. The CPU may write a tile before its
//!   mapping is issued (it writes through the heap's own buffer); the card
//!   reads it only through lists sent after [`map_pending`].
//!
//! Nothing here runs unless asked for: the pool is used by windows only
//! with `VICTORY_WINDOWS_TILED=1` (`crate::shadow::windows_tiled`), and the
//! probe runs only with `VICTORY_TILED_PROBE=1`.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

use crate::host::host;

/// The card's tile, and a page of a tiled window: 64 KiB.
pub(crate) const TILE: u64 = 64 << 10;

/// Tiles in the largest heap of a pool (64 MiB): the size of a heap's bitmaps.
const MOST_TILES: u32 = 1024;

/// Words of a heap's bitmaps (a bit a tile).
const WORDS: usize = MOST_TILES as usize / 64;

/// Tiles in one heap of a pool: `VICTORY_TILE_HEAP_MB` (64 by default; held
/// to 4..=64 and rounded down to a multiple of 4, so a heap's tiles fill
/// whole words of its bitmaps). Smaller heaps empty, and are given back,
/// sooner when windows go, at the cost of more heaps and more calls that
/// make them. After an observation of the XCL project (given back on
/// unload, against big heaps that stay); our implementation. Read once.
fn heap_tiles() -> u32 {
    static TILES: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *TILES.get_or_init(|| {
        let mb = std::env::var("VICTORY_TILE_HEAP_MB").ok().and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(64).clamp(4, 64) / 4 * 4;
        if mb != 64 {
            tracing::info!(mb, "tiles of windows: heaps of {mb} MiB (VICTORY_TILE_HEAP_MB)");
        }
        mb * (1 << 20) / TILE as u32
    })
}

/// The bytes of one heap of a pool ([`heap_tiles`]).
fn heap_bytes() -> u64 {
    u64::from(heap_tiles()) * TILE
}

/// A new heap's free bits: its [`heap_tiles`] tiles, whole words.
fn free_bits() -> [u64; WORDS] {
    let mut free = [0; WORDS];
    free[..heap_tiles() as usize / 64].fill(u64::MAX);
    free
}

/// Which memory a tile is of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    /// System memory the CPU maps write-back.
    Plain,
    /// The card's memory the CPU maps (`D3D12_HEAP_TYPE_GPU_UPLOAD`).
    Mapped,
}

impl Kind {
    const ALL: [Kind; 2] = [Kind::Plain, Kind::Mapped];

    fn index(self) -> usize {
        match self {
            Kind::Plain => 0,
            Kind::Mapped => 1,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Kind::Plain => "plain",
            Kind::Mapped => "mapped",
        }
    }

    /// The heap properties of this kind's heaps.
    fn properties(self) -> D3D12_HEAP_PROPERTIES {
        match self {
            Kind::Plain => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
            Kind::Mapped => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_GPU_UPLOAD,
                ..Default::default()
            },
        }
    }
}

/// What the host card offers: its tiled resources tier, and whether it has
/// card memory the CPU maps (`Host::mapped_card_memory`).
#[derive(Clone, Copy)]
struct Support {
    tier: i32,
    upload: bool,
}

/// [`Support`], asked once; `None` without a host card.
fn support() -> Option<Support> {
    static SUPPORT: OnceLock<Option<Support>> = OnceLock::new();
    *SUPPORT.get_or_init(|| {
        let host = host()?;
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        // SAFETY: a plain query into a struct of its own size.
        let asked = unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS,
                (&raw mut options).cast(),
                size_of_val(&options) as u32,
            )
        };
        let tier = if asked.is_ok() { options.TiledResourcesTier.0 } else { 0 };
        Some(Support {
            tier,
            upload: host.mapped_card_memory(),
        })
    })
}

/// Whether tiles of `kind` can be had and used, decided once from the host
/// card: tiled resources tier 2 or more for both kinds (a page without a
/// tile reads zeros), and card memory the CPU maps for [`Kind::Mapped`]
/// (`D3D12_FEATURE_D3D12_OPTIONS16.GPUUploadHeapSupported`).
pub(crate) fn usable(kind: Kind) -> bool {
    support().is_some_and(|s| s.tier >= D3D12_TILED_RESOURCES_TIER_2.0 && (kind == Kind::Plain || s.upload))
}

/// Per kind, since the start or now: tiles mapped (calls of [`map`] with
/// a tile of the kind), tiles taken, tiles given back (free again), heaps
/// now, heaps made, heaps released.
static KIND_STATS: [[AtomicU64; 6]; 2] = [const { [const { AtomicU64::new(0) }; 6] }; 2];

/// Since the start: calls of `UpdateTileMappings`, their microseconds, the
/// longest of them, those of them that unmapped a page, tiles that could
/// not be had (no heap could be made), and the pages the calls named.
static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// One heap of a pool.
struct Heap {
    heap: ID3D12Heap,
    /// The placed buffer over the whole heap, mapped once; kept so that its
    /// mapping lives as long as the heap.
    buffer: ID3D12Resource,
    /// The start of that mapping.
    cpu: *mut u8,
    /// A bit a tile: set while the tile is free.
    free: [u64; WORDS],
    /// A bit a tile: set once the tile has been taken (it is no longer the
    /// zeros a new heap holds).
    used: [u64; WORDS],
    /// Tiles taken and not back yet.
    taken: u32,
}

// SAFETY: a heap and a buffer of the device (free-threaded objects) and the
// address of the buffer's mapping, which lives as long as the buffer; the
// bitmaps are plain numbers behind the pool's lock.
unsafe impl Send for Heap {}

impl Heap {
    /// The first free tile, if any.
    fn first_free(&self) -> Option<u32> {
        let word = self.free.iter().position(|&w| w != 0)?;
        Some(word as u32 * 64 + self.free[word].trailing_zeros())
    }
}

/// The heaps of one kind by place; a place is empty after its heap was
/// released (a tile names its heap by place).
struct Pool {
    heaps: Vec<Option<Heap>>,
}

/// One pool per kind, by [`Kind::index`].
static POOLS: [Mutex<Pool>; 2] = [const { Mutex::new(Pool { heaps: Vec::new() }) }; 2];

fn pool(kind: Kind) -> std::sync::MutexGuard<'static, Pool> {
    POOLS[kind.index()].lock().unwrap_or_else(|e| e.into_inner())
}

/// One tile taken from a pool: its heap, its place in the pool, its place
/// in the heap, and its 64 KiB through the mapping of the heap's buffer.
/// Goes back with [`give_back`]; a tile only dropped keeps its heap from
/// being released.
pub(crate) struct Tile {
    pub(crate) kind: Kind,
    pub(crate) heap: ID3D12Heap,
    pub(crate) heap_index: usize,
    pub(crate) tile_index: u32,
    pub(crate) cpu: *mut u8,
    /// Handed to [`give_back`] (see the `Drop`).
    returned: bool,
}

// SAFETY: a heap of the device (a free-threaded object) and the address of
// 64 KiB of a mapping that lives while the heap is in the pool, which it is
// while this tile is out; who writes through it is the owner's business.
unsafe impl Send for Tile {}
// SAFETY: as above; the tile itself is never changed through `&Tile`.
unsafe impl Sync for Tile {}

/// A tile dropped without [`give_back`] is a leak (its heap is never
/// released): said once, and a debug build stops.
impl Drop for Tile {
    fn drop(&mut self) {
        if !self.returned {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("a tile of a window was dropped without being given back: its heap is kept for the run"));
            debug_assert!(self.returned, "a tile dropped without give_back");
        }
    }
}

impl Tile {
    /// The tile's 64 KiB, through the mapping of its heap's buffer.
    pub(crate) fn cpu(&self) -> *mut u8 {
        self.cpu
    }
}

/// A new heap of `kind`, resident and mapped into the card's address
/// space, with its buffer placed over it and mapped; `None` if any of that
/// fails.
fn make_heap(device: &ID3D12Device, kind: Kind) -> Option<Heap> {
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: heap_bytes(),
        Properties: kind.properties(),
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | crate::host::not_resident(),
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain heap creation, then the residency waits every new heap
    // of ours gets; the out pointer is ours.
    let made = unsafe { device.CreateHeap(&raw const desc, &raw mut heap) }.and_then(|()| {
        let h = heap.as_ref().ok_or_else(windows::core::Error::empty)?;
        crate::host::resident(device, h)?;
        crate::host::mapped(device)?;
        Ok(())
    });
    if let Err(e) = made {
        tracing::warn!(error = %e, kind = kind.name(), "no heap for tiles of windows");
        return None;
    }
    let heap = heap?;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: heap_bytes(),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut buffer: Option<ID3D12Resource> = None;
    let mut data = std::ptr::null_mut();
    // SAFETY: a buffer over the whole of a live heap of ours, from offset 0
    // (64 KiB aligned) to its end; mapped once, the out pointers are ours.
    let made = unsafe {
        device
            .CreatePlacedResource(&heap, 0, &raw const desc, D3D12_RESOURCE_STATE_COMMON, None, &raw mut buffer)
            .and_then(|()| {
                let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                b.Map(0, None, Some(&mut data))
            })
    };
    if let Err(e) = made {
        tracing::warn!(error = %e, kind = kind.name(), "no buffer over a heap for tiles of windows");
        return None;
    }
    if data.is_null() {
        return None;
    }
    let stats = &KIND_STATS[kind.index()];
    stats[3].fetch_add(1, Ordering::Relaxed);
    stats[4].fetch_add(1, Ordering::Relaxed);
    Some(Heap {
        heap,
        buffer: buffer?,
        cpu: data.cast(),
        free: free_bits(),
        used: [0; WORDS],
        taken: 0,
    })
}

fn stage51_pack() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE51_TILE_PACK"))
}
fn stage51_runs() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE51_TILE_RUNS"))
}
fn stage51_trim() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE51_TILE_TRIM"))
}
// transactions, chunks, tiles, redundant new heaps discarded, region entries saved, pressure trims
static STAGE51: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

// Best fit for the entire remaining request; if it cannot fit in one
// existing heap, fill the largest available hole first. No live relocation.
fn stage51_select(free: impl Iterator<Item=(usize,u32)>, need: u32) -> Option<usize> {
    free.filter(|&(_,n)| n != 0).min_by_key(|&(i,n)| {
        if n >= need { (0,n,i) } else { (1,u32::MAX-n,i) }
    }).map(|(i,_)| i)
}

fn stage51_release_heap(kind: Kind, h: Heap) {
    let stats = &KIND_STATS[kind.index()];
    stats[3].fetch_sub(1,Ordering::Relaxed);
    stats[5].fetch_add(1,Ordering::Relaxed);
    // Only never-published heaps or heaps with no outstanding tiles reach
    // here after the mapping fence. No new submission can acquire them.
    drop((h.buffer,h.heap));
}

/// All-or-nothing admission. Reserve a batch under one pool lock per heap,
/// not one lock and full heap search per page. Unpublished tiles may be
/// rolled back immediately. The caller still owns publication ordering.
pub(crate) fn reserve_tiles(kind: Kind, n: usize) -> Option<Vec<Tile>> {
    if !stage51_pack() { return stage45_reserve_all(n,|| take(kind),return_unpublished); }
    if !usable(kind) { return None; }
    let host = host()?;
    let mut out = Vec::new();
    out.try_reserve_exact(n).ok()?;
    let stats = &KIND_STATS[kind.index()];
    STAGE51[0].fetch_add(1,Ordering::Relaxed);
    let mut fresh: Option<Heap> = None;
    while out.len() < n {
        let need = (n-out.len()).min(heap_tiles() as usize) as u32;
        let mut p = pool(kind);
        let found = stage51_select(p.heaps.iter().enumerate().filter_map(|(i,h)|
            h.as_ref().map(|h|(i,heap_tiles()-h.taken))),need);
        let index = match (found,fresh.take()) {
            (Some(i),Some(h)) => {
                // Another thread made space while creation was in flight.
                // Use existing capacity first; retain the fresh heap only
                // until this transaction is satisfied or needs it.
                fresh=Some(h);
                i
            }
            (Some(i),None) => i,
            (None,Some(h)) => {
                if let Some(i)=p.heaps.iter().position(Option::is_none) { p.heaps[i]=Some(h); i }
                else { p.heaps.push(Some(h)); p.heaps.len()-1 }
            }
            (None,None) => {
                drop(p);
                match make_heap(&host.device,kind) {
                    Some(h) => { fresh=Some(h); continue; }
                    None => {
                        STATS[4].fetch_add(1,Ordering::Relaxed);
                        for tile in out { return_unpublished(tile); }
                        return None;
                    }
                }
            }
        };
        let h=p.heaps[index].as_mut().expect("selected live heap");
        let count=need.min(heap_tiles()-h.taken);
        // Prefer a contiguous free run when one can hold this chunk.
        let first = stage51_free_run(&h.free,count);
        let begin=out.len();
        let mut reused=[0u64;WORDS];
        for k in 0..count {
            let tile_index=first.map_or_else(||h.first_free().expect("free tile"),|at|at+k);
            let (word,bit)=(tile_index as usize/64,1u64<<(tile_index%64));
            h.free[word]&=!bit;
            if h.used[word]&bit!=0 { reused[word]|=bit; }
            h.used[word]|=bit;
            h.taken+=1;
            out.push(Tile {kind,heap:h.heap.clone(),heap_index:index,tile_index,
                cpu:unsafe {h.cpu.add(tile_index as usize*TILE as usize)},returned:false});
        }
        drop(p);
        stats[1].fetch_add(count as u64,Ordering::Relaxed);
        STAGE51[1].fetch_add(1,Ordering::Relaxed);
        STAGE51[2].fetch_add(count as u64,Ordering::Relaxed);
        // Exclusively reserved and not published; no GPU user can see this.
        for tile in &out[begin..] {
            let i=tile.tile_index;
            if reused[i as usize/64]&(1u64<<(i%64))!=0 {
                unsafe {std::ptr::write_bytes(tile.cpu,0,TILE as usize)};
            }
        }
    }
    if let Some(h)=fresh {
        STAGE51[3].fetch_add(1,Ordering::Relaxed);
        stage51_release_heap(kind,h);
    }
    Some(out)
}

fn stage51_free_run(free:&[u64;WORDS], count:u32)->Option<u32> {
    if count==0 {return None;}
    if count==1 {
        let word=free.iter().position(|&w|w!=0)?;
        return Some(word as u32*64+free[word].trailing_zeros());
    }
    let mut run=0;
    for (word,&bits) in free.iter().enumerate() {
        if bits==0 {run=0;continue;}
        if bits==u64::MAX {
            run+=64;
            if run>=count {return Some((word as u32+1)*64-run);}
            continue;
        }
        for bit in 0..64 {
            if bits&(1u64<<bit)!=0 {run+=1;if run>=count {return Some(word as u32*64+bit+1-run);}}
            else {run=0;}
        }
    }
    None
}

/// A tile of `kind`: the first free one of the pool's heaps, or the first
/// of a new heap if none is free. Its 64 KiB are zeros: a tile taken
/// before is zeroed through its mapping, a new heap's are zeros already.
/// `None` if the kind is not [`usable`] or no heap could be made (counted
/// as a tile that could not be had).
pub(crate) fn take(kind: Kind) -> Option<Tile> {
    if !usable(kind) {
        return None;
    }
    let host = host()?;
    let stats = &KIND_STATS[kind.index()];
    // A new heap is made outside the pool's lock (its creation and residency
    // wait are slow, and others take tiles meanwhile), then put in.
    let mut fresh: Option<Heap> = None;
    let (tile, reused) = loop {
        let mut pool = pool(kind);
        let found = pool.heaps.iter().position(|h| h.as_ref().is_some_and(|h| h.taken < heap_tiles()));
        let index = match (found, fresh.take()) {
            // A heap made meanwhile is put in all the same (a spare, given
            // back by the one-spare rule once tiles come back).
            (found, Some(made)) => {
                let at = match pool.heaps.iter().position(Option::is_none) {
                    Some(at) => {
                        pool.heaps[at] = Some(made);
                        at
                    }
                    None => {
                        pool.heaps.push(Some(made));
                        pool.heaps.len() - 1
                    }
                };
                found.unwrap_or(at)
            }
            (Some(index), None) => index,
            (None, None) => {
                drop(pool);
                let Some(made) = make_heap(&host.device, kind) else {
                    STATS[4].fetch_add(1, Ordering::Relaxed);
                    return None;
                };
                fresh = Some(made);
                continue;
            }
        };
        let h = pool.heaps[index].as_mut()?;
        let tile_index = h.first_free()?;
        let (word, bit) = (tile_index as usize / 64, 1u64 << (tile_index % 64));
        h.free[word] &= !bit;
        let reused = h.used[word] & bit != 0;
        h.used[word] |= bit;
        h.taken += 1;
        // SAFETY: `tile_index` is below `heap_tiles()` (only those bits are free): the tile lies inside
        // the mapping of the heap's buffer.
        let cpu = unsafe { h.cpu.add(tile_index as usize * TILE as usize) };
        let tile = Tile {
            kind,
            heap: h.heap.clone(),
            heap_index: index,
            tile_index,
            cpu,
            returned: false,
        };
        break (tile, reused);
    };
    if reused {
        // SAFETY: the tile's 64 KiB of a live mapping, ours alone now (it
        // came back only after every submission that might read it had
        // finished: `give_back`).
        unsafe { std::ptr::write_bytes(tile.cpu, 0, TILE as usize) };
    }
    stats[1].fetch_add(1, Ordering::Relaxed);
    Some(tile)
}

// Transactional reservation: never publish a partial set of mappings.
// Used by both the standalone probes and the Stage 50 shadow admission path.
pub(crate) fn stage45_reserve_all<T>(n: usize, mut take: impl FnMut() -> Option<T>, mut rollback: impl FnMut(T)) -> Option<Vec<T>> {
    let mut out = Vec::new();
    out.try_reserve_exact(n).ok()?;
    for _ in 0..n {
        match take() {
            Some(item) => out.push(item),
            None => {
                for item in out { rollback(item); }
                return None;
            }
        }
    }
    Some(out)
}
#[test]
fn stage45_reserve_all_rolls_back() {
    for fail_at in 0..=8 {
        let mut taken = 0;
        let mut returned = Vec::new();
        let result = stage45_reserve_all(8, || {
            if taken == fail_at { return None; }
            let i = taken; taken += 1; Some(i)
        }, |i| returned.push(i));
        if fail_at == 8 { assert_eq!(result, Some((0..8).collect())); assert!(returned.is_empty()); }
        else { assert!(result.is_none()); assert_eq!(returned, (0..fail_at).collect::<Vec<_>>()); }
    }
}

/// A tile on its way back to its pool: it is put back when this is dropped,
/// which `host::retire` does once every submission begun so far has
/// finished.
struct Returned(Tile);

impl Drop for Returned {
    fn drop(&mut self) {
        put_back(&self.0);
    }
}

/// Gives `tile` back to its pool, once every submission begun so far has
/// finished (`host::retire`): until then a list in the air may still read
/// it through a page it was mapped into. The caller has unmapped that page
/// first ([`map`] with no tile), or let go of the reserved buffer.
pub(crate) fn give_back(mut tile: Tile) {
    tile.returned = true;
    crate::host::retire(Returned(tile));
}

/// Puts `tile` back now: its bit is set free again, and its heap goes back
/// to the system if it is empty while another heap of the kind is empty
/// too (one spare is kept), after the submissions that might use it
/// (`host::retire`).
fn put_back(tile: &Tile) {
    let kind = tile.kind;
    let stats = &KIND_STATS[kind.index()];
    let released = {
        let mut pool = pool(kind);
        let Some(Some(h)) = pool.heaps.get_mut(tile.heap_index) else {
            return;
        };
        if h.heap.as_raw() != tile.heap.as_raw() || tile.tile_index >= heap_tiles() {
            return;
        }
        let (word, bit) = (tile.tile_index as usize / 64, 1u64 << (tile.tile_index % 64));
        if h.free[word] & bit != 0 {
            return;
        }
        h.free[word] |= bit;
        h.taken -= 1;
        stats[2].fetch_add(1, Ordering::Relaxed);
        let empty = h.taken == 0;
        let spare = pool
            .heaps
            .iter()
            .enumerate()
            .any(|(i, other)| i != tile.heap_index && other.as_ref().is_some_and(|o| o.taken == 0));
        if empty && spare { pool.heaps[tile.heap_index].take() } else { None }
    };
    if let Some(h) = released {
        stats[3].fetch_sub(1, Ordering::Relaxed);
        stats[5].fetch_add(1, Ordering::Relaxed);
        // (Outside the pool's lock: the drop may come at once.)
        crate::host::retire((h.buffer, h.heap));
    }
}

/// Maps page `page` of the reserved buffer `resource` to `tile`, or, with
/// no tile, unmaps it (`D3D12_TILE_RANGE_FLAG_NULL`: the page reads zeros
/// again): one `UpdateTileMappings` of one tile on the host's direct queue,
/// the queue the lists run on.
///
/// To be called before `ExecuteCommandLists` of any list that reads the
/// page: queue order then puts the mapping ahead of every reader. A list
/// already sent sees the page as it was. Each call is timed for [`line`].
pub(crate) fn map(resource: &ID3D12Resource, page: u32, tile: Option<&Tile>) {
    let Some(host) = host() else {
        return;
    };
    let queue = host.queue();
    let at = D3D12_TILED_RESOURCE_COORDINATE {
        X: page,
        Y: 0,
        Z: 0,
        Subresource: 0,
    };
    let size = D3D12_TILE_REGION_SIZE {
        NumTiles: 1,
        ..Default::default()
    };
    let (flags, start) = match tile {
        Some(tile) => (D3D12_TILE_RANGE_FLAG_NONE, tile.tile_index),
        None => (D3D12_TILE_RANGE_FLAG_NULL, 0),
    };
    let count = 1u32;
    let began = std::time::Instant::now();
    // SAFETY: a live reserved buffer and, if given, a live heap of ours
    // (the tile holds it); one region of one tile at page `page`, one range
    // of one tile, in values that live through the call. With the null flag
    // the heap may be absent.
    unsafe {
        queue.UpdateTileMappings(
            resource,
            1,
            Some(&raw const at),
            Some(&raw const size),
            tile.map(|t| &t.heap),
            1,
            Some(&raw const flags),
            Some(&raw const start),
            Some(&raw const count),
            D3D12_TILE_MAPPING_FLAG_NONE,
        );
    }
    let us = began.elapsed().as_micros() as u64;
    crate::host::tiles_mapped_on(queue);
    STATS[0].fetch_add(1, Ordering::Relaxed);
    STATS[1].fetch_add(us, Ordering::Relaxed);
    STATS[2].fetch_max(us, Ordering::Relaxed);
    STATS[5].fetch_add(1, Ordering::Relaxed);
    match tile {
        Some(tile) => {
            KIND_STATS[tile.kind.index()][0].fetch_add(1, Ordering::Relaxed);
        }
        None => {
            STATS[3].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The mappings asked for and not issued yet ([`queue_map`]): the reserved
/// buffer, its page, and the tile's heap, its place in the heap and its
/// kind (none: the page is unmapped).
struct Pending(
    Vec<(ID3D12Resource, u32, Option<(ID3D12Heap, u32, Kind)>)>,
    Vec<(ID3D12Resource, Tile)>,
);

// SAFETY: buffers and heaps of the device (free-threaded objects), touched
// only behind the lock of `PENDING`.
unsafe impl Send for Pending {}

static PENDING: Mutex<Pending> = Mutex::new(Pending(Vec::new(), Vec::new()));

// The reserved resource and the physical tile must survive the actual
// queue unmap, not just the submission that last held the Shadow. A fence
// in the mapping queue's own order proves that it is no longer aliased.
struct MappingRetirement {
    fence: ID3D12Fence,
    next: u64,
    batches: std::collections::VecDeque<(u64, Vec<(ID3D12Resource, Tile)>)>,
}
// SAFETY: free-threaded D3D12 objects, accessed under the mutex.
unsafe impl Send for MappingRetirement {}
static MAPPING_RETIRE: Mutex<Option<MappingRetirement>> = Mutex::new(None);
static STAGE50_RETIRED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Return a reservation that was never published, or whose mapping fence
/// has completed. The caller must prove there are no remaining GPU users.
pub(crate) fn return_unpublished(mut tile: Tile) {
    tile.returned = true;
    put_back(&tile);
}

/// Queue all of one transaction's new mappings together. The caller still
/// owns each Tile and only publishes its CPU pointer after this succeeds.
pub(crate) fn queue_maps<'a>(resource: &ID3D12Resource, pages: impl IntoIterator<Item = (u32, &'a Tile)>) {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    pending.0.extend(pages.into_iter().map(|(page,tile)|
        (resource.clone(),page,Some((tile.heap.clone(),tile.tile_index,tile.kind)))));
}

/// A dying shadow must unmap even when no descriptor seems to hold it:
/// a not-yet-issued map request may still hold its resource. Enqueue the
/// unmap and its physical ownership together under the same lock.
pub(crate) fn queue_return(resource: &ID3D12Resource, page: u32, tile: Tile) {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    pending.0.push((resource.clone(),page,None));
    pending.1.push((resource.clone(),tile));
    STAGE50_RETIRED[0].fetch_add(1, Ordering::Relaxed);
}

fn poll_mapping_retire() {
    let done = {
        let mut state = MAPPING_RETIRE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(state) = state.as_mut() else { return; };
        let completed = unsafe { state.fence.GetCompletedValue() };
        if completed == u64::MAX { crate::host::fail(format_args!("sparse mapping retirement fence removed")); }
        let mut done = Vec::new();
        while state.batches.front().is_some_and(|(n,_)| *n <= completed) {
            done.extend(state.batches.pop_front().unwrap().1);
        }
        done
    };
    let had_returns = !done.is_empty();
    for (_resource,tile) in done {
        // The mapping fence, not a CPU-side submission counter, proves that
        // older direct-queue users and the unmap have finished.
        return_unpublished(tile);
        STAGE50_RETIRED[2].fetch_add(1,Ordering::Relaxed);
    }
    if had_returns && stage51_trim() && crate::residency::critical_commit() {
        for kind in Kind::ALL {
            let empty = {
                let mut p=pool(kind);
                p.heaps.iter_mut().filter_map(|slot| {
                    if slot.as_ref().is_some_and(|h|h.taken==0) {slot.take()} else {None}
                }).collect::<Vec<_>>()
            };
            for h in empty {
                STAGE51[5].fetch_add(1,Ordering::Relaxed);
                stage51_release_heap(kind,h);
            }
        }
    }
}

fn fence_mapping_returns(host: &crate::host::Host, returned: Vec<(ID3D12Resource, Tile)>) {
    if returned.is_empty() { return; }
    let mut state = MAPPING_RETIRE.lock().unwrap_or_else(|e| e.into_inner());
    let state = state.get_or_insert_with(|| {
        let fence: ID3D12Fence = unsafe { host.device.CreateFence(0,D3D12_FENCE_FLAG_NONE) }
            .unwrap_or_else(|e| crate::host::fail(format_args!("sparse mapping retirement fence: {e}")));
        MappingRetirement { fence, next: 0, batches: Default::default() }
    });
    state.next += 1;
    let n = state.next;
    // Keep the objects owned even if the driver refuses the signal.
    STAGE50_RETIRED[1].fetch_add(returned.len() as u64, Ordering::Relaxed);
    state.batches.push_back((n,returned));
    unsafe { host.queue().Signal(&state.fence,n) }
        .unwrap_or_else(|e| crate::host::fail(format_args!("sparse mapping retirement signal: {e}")));
}

pub(crate) fn stage50_retire_stats() -> [u64;3] {
    STAGE50_RETIRED.each_ref().map(|n|n.load(Ordering::Relaxed))
}

/// Asks for page `page` of the reserved buffer `resource` to be mapped to
/// `tile` or, with no tile, unmapped. May be called from any thread (the
/// threads that refresh a submission's copies, the one that drops a
/// window): nothing reaches the card here. [`map_pending`] issues it, on
/// the thread that submits, before the next lists go to the queue; the
/// buffer and the heap are held until then. Asked for twice for one page
/// before that, the last asking wins.
pub(crate) fn queue_map(resource: &ID3D12Resource, page: u32, tile: Option<&Tile>) {
    let to = tile.map(|t| (t.heap.clone(), t.tile_index, t.kind));
    PENDING.lock().unwrap_or_else(|e| e.into_inner()).0.push((resource.clone(), page, to));
}

/// One `UpdateTileMappings` of [`map_pending`]: the heap its tiles lie in
/// and their kind (none if it only unmaps), and per page named its flag and
/// its tile's place in the heap; how many of the pages it unmaps.
struct Call {
    heap: Option<ID3D12Heap>,
    kind: Option<Kind>,
    pages: Vec<u32>,
    flags: Vec<D3D12_TILE_RANGE_FLAGS>,
    starts: Vec<u32>,
    unmaps: u32,
}

/// Issues the mappings [`queue_map`] asked for, on the host's direct queue,
/// the queue the lists run on: per reserved buffer one `UpdateTileMappings`
/// for each heap its new tiles lie in (nearly always one, as a call names
/// one heap) with all of those pages in it, and the pages it unmaps in the
/// first of them. Each call is timed and counted as [`map`] does, with the
/// pages it named.
///
/// Called only by the thread that submits, under the submission lock, right
/// before the lists of a submission go to the queue, and before a
/// submission is handed to the thread that sends it: queue order then puts
/// every mapping ahead of the lists that read its page.
pub(crate) fn map_pending() {
    #[cfg(debug_assertions)]
    debug_assert!(crate::host::submitting_here(), "tile mappings issued outside the preparing of a submission");
    flush_pending();
}

fn flush_pending() {
    poll_mapping_retire();
    let Some(host) = host() else { return; };
    let Pending(pending,returned) = {
        let mut p = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::replace(&mut *p,Pending(Vec::new(),Vec::new()))
    };
    if pending.is_empty() { return; }
    // Older published lists must actually reach the direct queue before a
    // new mapping or unmapping. GPU completion is not needed here: queue
    // order provides it, and the retirement fence is signalled afterwards.
    crate::host::wait_sent();
    let queue = host.queue();
    // By buffer, in the order first asked for, then by page: the last
    // asking for a page wins (a page mapped and unmapped again is unmapped).
    type Pages = std::collections::BTreeMap<u32, Option<(ID3D12Heap, u32, Kind)>>;
    let mut buffers: Vec<(ID3D12Resource, Pages)> = Vec::new();
    let mut place: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    for (resource, page, to) in pending {
        let at = *place.entry(resource.as_raw() as usize).or_insert_with(|| {
            buffers.push((resource.clone(), Pages::new()));
            buffers.len() - 1
        });
        buffers[at].1.insert(page, to);
    }
    for (resource, pages) in buffers {
        let mut calls: Vec<Call> = Vec::new();
        let mut unmapped: Vec<u32> = Vec::new();
        for (page, to) in pages {
            let Some((heap, tile_index, kind)) = to else {
                unmapped.push(page);
                continue;
            };
            let at = match calls.iter().position(|c| c.heap.as_ref().is_some_and(|h| h.as_raw() == heap.as_raw())) {
                Some(at) => at,
                None => {
                    calls.push(Call {
                        heap: Some(heap),
                        kind: Some(kind),
                        pages: Vec::new(),
                        flags: Vec::new(),
                        starts: Vec::new(),
                        unmaps: 0,
                    });
                    calls.len() - 1
                }
            };
            let call = &mut calls[at];
            call.pages.push(page);
            call.flags.push(D3D12_TILE_RANGE_FLAG_NONE);
            call.starts.push(tile_index);
        }
        if !unmapped.is_empty() {
            if calls.is_empty() {
                calls.push(Call {
                    heap: None,
                    kind: None,
                    pages: Vec::new(),
                    flags: Vec::new(),
                    starts: Vec::new(),
                    unmaps: 0,
                });
            }
            let first = &mut calls[0];
            for page in unmapped {
                first.pages.push(page);
                first.flags.push(D3D12_TILE_RANGE_FLAG_NULL);
                first.starts.push(0);
                first.unmaps += 1;
            }
        }
        for call in &calls {
            issue(queue, &resource, call);
        }
    }
    fence_mapping_returns(host,returned);
}

// Preserve input order and last-wins semantics; only consecutive virtual
// pages AND consecutive physical tiles (or consecutive nulls) merge.
fn stage51_mapping_runs(pages:&[u32],flags:&[D3D12_TILE_RANGE_FLAGS],starts:&[u32],merge:bool)
    -> Vec<(u32,D3D12_TILE_RANGE_FLAGS,u32,u32)> {
    let mut out:Vec<(u32,D3D12_TILE_RANGE_FLAGS,u32,u32)>=Vec::with_capacity(pages.len());
    for ((&page,&flag),&start) in pages.iter().zip(flags).zip(starts) {
        if merge {
            if let Some((p,f,s,count))=out.last_mut() {
                if *f==flag && p.checked_add(*count)==Some(page) &&
                    (flag==D3D12_TILE_RANGE_FLAG_NULL ||
                     (flag==D3D12_TILE_RANGE_FLAG_NONE && s.checked_add(*count)==Some(start))) {
                    *count+=1;continue;
                }
            }
        }
        out.push((page,flag,start,1));
    }
    out
}

/// One call of [`map_pending`]: each page named is a region of one tile and
/// a range of one tile.
fn issue(queue: &ID3D12CommandQueue, resource: &ID3D12Resource, call: &Call) {
    let n = call.pages.len();
    if n == 0 {
        return;
    }
    let (coordinates,sizes,flags,starts,counts) = if stage51_runs() {
        let runs=stage51_mapping_runs(&call.pages,&call.flags,&call.starts,true);
        let coordinates:Vec<_>=runs.iter().map(|&(page,_,_,_)|D3D12_TILED_RESOURCE_COORDINATE {
            X:page,Y:0,Z:0,Subresource:0,
        }).collect();
        let sizes:Vec<_>=runs.iter().map(|&(_,_,_,count)|D3D12_TILE_REGION_SIZE {
            NumTiles:count,..Default::default()
        }).collect();
        let flags:Vec<_>=runs.iter().map(|&(_,flag,_,_)|flag).collect();
        let starts:Vec<_>=runs.iter().map(|&(_,_,start,_)|start).collect();
        let counts:Vec<_>=runs.iter().map(|&(_,_,_,count)|count).collect();
        STAGE51[4].fetch_add((n-runs.len()) as u64,Ordering::Relaxed);
        (coordinates,sizes,std::borrow::Cow::Owned(flags),std::borrow::Cow::Owned(starts),counts)
    } else {
        let coordinates:Vec<_>=call.pages.iter().map(|&page|D3D12_TILED_RESOURCE_COORDINATE {
            X:page,Y:0,Z:0,Subresource:0,
        }).collect();
        let sizes=vec![D3D12_TILE_REGION_SIZE{NumTiles:1,..Default::default()};n];
        (coordinates,sizes,std::borrow::Cow::Borrowed(call.flags.as_slice()),
            std::borrow::Cow::Borrowed(call.starts.as_slice()),vec![1u32;n])
    };
    let entries=coordinates.len() as u32;
    let began = std::time::Instant::now();
    // SAFETY: a live reserved buffer (held by the caller) and, if given, a
    // live heap of ours (held by the call); `entries` contiguous regions at
    // pages of the buffer, and matching physical ranges, in arrays of `entries`
    // entries that live through the call. A range with the null flag names
    // no tile of the heap, and a call of such ranges alone names no heap.
    unsafe {
        queue.UpdateTileMappings(
            resource,
            entries,
            Some(coordinates.as_ptr()),
            Some(sizes.as_ptr()),
            call.heap.as_ref(),
            entries,
            Some(flags.as_ptr()),
            Some(starts.as_ptr()),
            Some(counts.as_ptr()),
            D3D12_TILE_MAPPING_FLAG_NONE,
        );
    }
    let us = began.elapsed().as_micros() as u64;
    crate::host::tiles_mapped_on(queue);
    STATS[0].fetch_add(1, Ordering::Relaxed);
    STATS[1].fetch_add(us, Ordering::Relaxed);
    STATS[2].fetch_max(us, Ordering::Relaxed);
    STATS[5].fetch_add(n as u64, Ordering::Relaxed);
    if call.unmaps > 0 {
        STATS[3].fetch_add(1, Ordering::Relaxed);
    }
    if let Some(kind) = call.kind {
        KIND_STATS[kind.index()][0].fetch_add(n as u64 - u64::from(call.unmaps), Ordering::Relaxed);
    }
}

/// A reserved buffer of `len` bytes (a multiple of [`TILE`]) that shaders
/// may read and write, in the common state, without memory: its pages read
/// zeros until they are given tiles ([`map`]). `None` if `len` is not such
/// a multiple or the device refuses.
pub(crate) fn reserved_buffer(len: u64) -> Option<ID3D12Resource> {
    if len == 0 || !len.is_multiple_of(TILE) {
        return None;
    }
    let host = host()?;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: len,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a buffer; a buffer has no clear value; the
    // out pointer is ours.
    let asked = unsafe {
        host.device
            .CreateReservedResource(&raw const desc, D3D12_RESOURCE_STATE_COMMON, None, &raw mut made)
    };
    match asked {
        Ok(()) => made,
        Err(e) => {
            tracing::warn!(error = %e, len, "no reserved buffer for a tiled window");
            None
        }
    }
}

/// The tiles in one line: per kind, tiles mapped, taken, given back, out
/// now, heaps now (made, released); the calls of `UpdateTileMappings`, the
/// pages they named and how many a call, microseconds a call and the
/// longest; tiles that could not be had.
pub(crate) fn line() -> String {
    let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
    let mut kinds = Vec::with_capacity(2);
    for kind in Kind::ALL {
        let s = &KIND_STATS[kind.index()];
        let (taken, back) = (get(&s[1]), get(&s[2]));
        kinds.push(format!(
            "{}: {} mapped, {} taken, {} given back, {} out ({} MB), {} heaps ({} made, {} released)",
            kind.name(),
            get(&s[0]),
            taken,
            back,
            taken.saturating_sub(back),
            (taken.saturating_sub(back) * TILE) >> 20,
            get(&s[3]),
            get(&s[4]),
            get(&s[5]),
        ));
    }
    let mut occupancy=Vec::new();
    if stage51_pack() || stage51_runs() || stage51_trim() {
        for kind in Kind::ALL {
            let p=pool(kind);
            let mut heaps=0u64;let mut taken=0u64;let mut empty=0u64;let mut partial=0u64;
            for h in p.heaps.iter().flatten() {
                heaps+=1;taken+=u64::from(h.taken);
                if h.taken==0 {empty+=1;} else if h.taken<heap_tiles(){partial+=1;}
            }
            occupancy.push(format!("{} capacity={}MiB occupied={}MiB free={}MiB empty={} partial={}",
                kind.name(),heaps*heap_bytes()>>20,taken*TILE>>20,(heaps*u64::from(heap_tiles())-taken)*TILE>>20,empty,partial));
        }
        tracing::info!(transactions=get(&STAGE51[0]),chunks=get(&STAGE51[1]),pages=get(&STAGE51[2]),
            redundant_heaps=get(&STAGE51[3]),mapping_entries_omitted=get(&STAGE51[4]),pressure_trims=get(&STAGE51[5]),
            occupancy=%occupancy.join("; "),"stage51 tile packing (cumulative; occupancy live)");
    }
    let calls = get(&STATS[0]);
    let a_call = |v: u64| if calls == 0 { 0.0 } else { v as f64 / calls as f64 };
    format!(
        "tiles of windows: {}; UpdateTileMappings: {} calls ({} unmapping), {} pages ({:.1} a call), {:.1} us a call, the longest {} us; tiles that could not be had: {}",
        kinds.join("; "),
        calls,
        get(&STATS[3]),
        get(&STATS[5]),
        a_call(get(&STATS[5])),
        a_call(get(&STATS[1])),
        get(&STATS[2]),
        get(&STATS[4]),
    )
}

/// Whether the probe is asked for (`VICTORY_TILED_PROBE=1`; off by default).
fn probe_wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TILED_PROBE").is_some_and(|v| v == "1"))
}

/// The start-up probe (`VICTORY_TILED_PROBE=1`), once: for each kind, a line
/// of whether it is usable, and for each usable kind whether a tile mapped
/// into a reserved buffer shows what the CPU wrote and the pages without a
/// tile read zeros. Called by the thread that submits, at the sweep before
/// a submission (`host::sweep`), when the host card and queue exist and the
/// submission lock is held. A failure is logged and the start goes on.
pub(crate) fn probe_once() {
    if !probe_wanted() {
        return;
    }
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.load(Ordering::Relaxed) {
        return;
    }
    // (Without a host card yet, tried again at the next sweep.)
    let Some(host) = crate::host::host_made() else {
        return;
    };
    if DONE.swap(true, Ordering::Relaxed) {
        return;
    }
    let support = support();
    for kind in Kind::ALL {
        tracing::info!(
            "tiled windows: kind={} usable={} tiled_resources_tier={} gpu_upload={}",
            kind.name(),
            usable(kind),
            support.map_or(0, |s| s.tier),
            support.is_some_and(|s| s.upload)
        );
    }
    for kind in Kind::ALL {
        if !usable(kind) {
            continue;
        }
        match probe_kind(host, kind) {
            Ok((pattern, zeros, map_us)) => tracing::info!(
                "tiled windows probe: kind={} usable=true pattern={} zeros={} map_us={map_us}",
                kind.name(),
                if pattern { "ok" } else { "wrong" },
                if zeros { "ok" } else { "wrong" },
            ),
            Err(why) => tracing::warn!("tiled windows probe: kind={} usable=true failed: {why}", kind.name()),
        }
    }
    // SAFETY: a plain query of the device.
    if let Err(e) = unsafe { host.device.GetDeviceRemovedReason() } {
        tracing::warn!(error = %e, "tiled windows probe: the device is removed");
    }
    tracing::info!("tiled windows probe: {}", line());
}

/// The word the probe writes at word `i` of its tile: never zero.
fn pattern(i: usize) -> u32 {
    (i as u32).wrapping_mul(0x9E37_79B9) | 1
}

/// The probe of one kind: a reserved buffer of four tiles, one tile taken,
/// a pattern written through its mapping, the tile mapped at page 1 (pages
/// 0, 2 and 3 left without), the buffer copied to a read-back buffer by a
/// list on the host's queue and waited for. Returns whether page 1 holds
/// the pattern, whether the other pages read zeros, and the microseconds
/// of the mapping.
fn probe_kind(host: &crate::host::Host, kind: Kind) -> Result<(bool, bool, u64), String> {
    const PAGES: u64 = 4;
    let len = PAGES * TILE;
    let buffer = reserved_buffer(len).ok_or("no reserved buffer")?;
    let tile = take(kind).ok_or("no tile")?;
    let words = TILE as usize / 4;
    // SAFETY: the tile's 64 KiB of a live mapping, ours alone, 64 KiB
    // aligned; written only.
    unsafe {
        let to = tile.cpu().cast::<u32>();
        for i in 0..words {
            to.add(i).write_volatile(pattern(i));
        }
    }
    crate::host::wait_sent();
    let began = std::time::Instant::now();
    map(&buffer, 1, Some(&tile));
    let map_us = began.elapsed().as_micros() as u64;
    let looked = (|| -> Result<(bool, bool), String> {
        let back = host.read_back_buffer(len).ok_or("no read-back buffer")?;
        crate::host::upcheck::run(host, |list| {
            // SAFETY: an open list; both buffers live until it has run (the
            // run waits for it).
            unsafe { list.CopyBufferRegion(&back, 0, &buffer, 0, len) };
        })
        .ok_or("the copy could not be run")?;
        let mut data = std::ptr::null_mut();
        let range = D3D12_RANGE {
            Begin: 0,
            End: len as usize,
        };
        // SAFETY: a read-back buffer the card has finished writing (the run
        // waited for it); mapped for reading the whole of it.
        unsafe { back.Map(0, Some(&raw const range), Some(&mut data)) }.map_err(|e| format!("no mapping of the read-back: {e}"))?;
        if data.is_null() {
            return Err("no mapping of the read-back".into());
        }
        // SAFETY: the mapping holds `len` bytes, 4-aligned, until the Unmap.
        let read = unsafe { std::slice::from_raw_parts(data.cast::<u32>(), len as usize / 4) };
        let pattern_ok = read[words..2 * words].iter().enumerate().all(|(i, &w)| w == pattern(i));
        let zeros_ok = read[..words].iter().chain(&read[2 * words..]).all(|&w| w == 0);
        let nothing = D3D12_RANGE { Begin: 0, End: 0 };
        // SAFETY: mapped above; nothing written.
        unsafe { back.Unmap(0, Some(&raw const nothing)) };
        Ok((pattern_ok, zeros_ok))
    })();
    map(&buffer, 1, None);
    fence_mapping_returns(host,vec![(buffer,tile)]);
    crate::host::upcheck::run(host, |_| {}).ok_or("unmap fence could not be waited for")?;
    poll_mapping_retire();
    looked.map(|(pattern_ok, zeros_ok)| (pattern_ok, zeros_ok, map_us))
}


// Offline only: establish sparse buffer mapping/readback support, actual
// heap charge and mapping overhead before enabling tiled windows in a title.
#[cfg(test)]
#[test]
#[ignore = "hardware sparse buffer probe; no game required"]
fn stage44_sparse_window_residency() {
    let host = host().expect("D3D12 host");
    const PAGES: u32 = 512;
    let len = u64::from(PAGES) * TILE;
    println!("STAGE44_SPARSE_HEADER,kind,stride,virtual_bytes,mapped_bytes,pool_heap_bytes,alloc_ms,map_ms,map_calls,verify_ms");
    let mut completed = 0;
    for kind in Kind::ALL {
        if !usable(kind) { println!("STAGE44_SPARSE_UNSUPPORTED,{}", kind.name()); continue; }
        // Separate density cases; the pool can reuse returned tiles only
        // through its normal lifetime rules. Report whole heap memory too.
        for stride in [16u32, 4, 2] {
            let Some(resource) = reserved_buffer(len) else { println!("STAGE44_SPARSE_UNSUPPORTED,{},reserved",kind.name()); break; };
            let began = std::time::Instant::now();
            let mut tiles = Vec::new();
            for page in (0..PAGES).step_by(stride as usize) {
                let Some(tile) = take(kind) else { break; };
                let byte = (page % 251 + 1) as u8;
                unsafe { std::ptr::write_bytes(tile.cpu(), byte, TILE as usize); }
                tiles.push((page,tile));
            }
            let alloc_ms = began.elapsed().as_secs_f64()*1000.0;
            if tiles.len() != PAGES.div_ceil(stride) as usize {
                for (_,tile) in tiles { give_back(tile); }
                println!("STAGE44_SPARSE_UNSUPPORTED,{},tile_allocation", kind.name());
                break;
            }
            let before = STATS[0].load(Ordering::Relaxed);
            let began = std::time::Instant::now();
            // Same heap-local batch representation as map_pending; this
            // isolated test owns the queue and has no title submissions.
            let mut calls: Vec<Call> = Vec::new();
            for (page,tile) in &tiles {
                let at = if let Some(i) = calls.iter().position(|c| c.heap.as_ref().is_some_and(|h|h.as_raw()==tile.heap.as_raw())) { i }
                    else { calls.push(Call { heap: Some(tile.heap.clone()),kind: Some(kind),pages: Vec::new(),flags: Vec::new(),starts: Vec::new(),unmaps: 0 }); calls.len()-1 };
                let c = &mut calls[at];
                c.pages.push(*page); c.flags.push(D3D12_TILE_RANGE_FLAG_NONE); c.starts.push(tile.tile_index);
            }
            for call in &calls { issue(host.queue(), &resource, call); }
            let map_ms = began.elapsed().as_secs_f64()*1000.0;
            let map_calls = STATS[0].load(Ordering::Relaxed)-before;
            let pool_bytes = KIND_STATS[kind.index()][3].load(Ordering::Relaxed)*heap_bytes();
            let began = std::time::Instant::now();
            let back = host.read_back_buffer(len).expect("sparse readback");
            crate::host::upcheck::run(host, |list| unsafe { list.CopyBufferRegion(&back,0,&resource,0,len); }).expect("sparse readback completed");
            let mut data = std::ptr::null_mut();
            unsafe {
                back.Map(0, Some(&D3D12_RANGE { Begin: 0, End: len as usize }), Some(&mut data)).unwrap();
                assert!(!data.is_null());
                let bytes = std::slice::from_raw_parts(data.cast::<u8>(), len as usize);
                for (page,chunk) in bytes.chunks_exact(TILE as usize).enumerate() {
                    let expected = if page % stride as usize == 0 { (page % 251 + 1) as u8 } else { 0 };
                    assert!(chunk.iter().all(|&b| b == expected), "sparse page {page}");
                }
                back.Unmap(0,Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            }
            println!("STAGE44_SPARSE,{},{stride},{len},{},{pool_bytes},{alloc_ms:.3},{map_ms:.3},{map_calls},{:.3}",kind.name(),tiles.len() as u64*TILE,began.elapsed().as_secs_f64()*1000.0);
            // Queue unmap before returning tiles; wait for this operation
            // explicitly, then use the normal retirement path.
            let unmaps = Call { heap: None, kind: None, pages: tiles.iter().map(|(p,_)|*p).collect(),
                flags: vec![D3D12_TILE_RANGE_FLAG_NULL;tiles.len()], starts: vec![0;tiles.len()],unmaps:tiles.len() as u32 };
            issue(host.queue(), &resource, &unmaps);
            crate::host::upcheck::run(host, |_| {}).expect("sparse unmap completed");
            for (_,tile) in tiles { give_back(tile); }
            completed+=1;
        }
    }
    if completed == 0 { println!("STAGE44_INCONCLUSIVE,no supported sparse window cases"); }
}


#[cfg(test)]
#[test]
#[ignore = "standalone shared sparse pool benchmark and GPU write/readback verification"]
fn stage45_sparse_many_windows() {
    let host = host().expect("D3D12 host");
    let kind = Kind::Plain;
    if !usable(kind) { println!("STAGE45_INCONCLUSIVE,plain tiled resources unsupported"); return; }
    const N: usize = 64;
    const PAGES: u32 = 64;
    const ACTIVE: usize = 8;
    let virtual_bytes = N as u64 * u64::from(PAGES) * TILE;
    let mut resources = Vec::new();
    for _ in 0..N {
        let Some(resource) = reserved_buffer(u64::from(PAGES)*TILE) else {
            println!("STAGE45_INCONCLUSIVE,reserved buffer creation refused"); return;
        };
        resources.push(resource);
    }
    let began = std::time::Instant::now();
    let Some(tiles) = stage45_reserve_all(N*ACTIVE, || take(kind), give_back) else {
        println!("STAGE45_INCONCLUSIVE,whole tile reservation refused"); return;
    };
    let alloc_ms = began.elapsed().as_secs_f64()*1000.0;
    let started = std::time::Instant::now();
    let before = STATS[0].load(Ordering::Relaxed);
    for (window,(resource,group)) in resources.iter().zip(tiles.chunks_exact(ACTIVE)).enumerate() {
        let mut calls: Vec<Call> = Vec::new();
        for (i,tile) in group.iter().enumerate() {
            let page = (i as u32)*8;
            let byte = ((window*ACTIVE+i)%251+1) as u8;
            unsafe { std::ptr::write_bytes(tile.cpu(),byte,TILE as usize); }
            let index = calls.iter().position(|c| c.heap.as_ref().is_some_and(|h| h.as_raw()==tile.heap.as_raw()));
            let at = if let Some(i) = index { i } else {
                calls.push(Call { heap: Some(tile.heap.clone()),kind: Some(kind),pages: Vec::new(),flags: Vec::new(),starts: Vec::new(),unmaps: 0 }); calls.len()-1
            };
            let c = &mut calls[at]; c.pages.push(page); c.flags.push(D3D12_TILE_RANGE_FLAG_NONE); c.starts.push(tile.tile_index);
        }
        for call in &calls { issue(host.queue(),resource,call); }
    }
    let map_ms = started.elapsed().as_secs_f64()*1000.0;
    let map_calls = STATS[0].load(Ordering::Relaxed)-before;
    let heap_bytes_now = KIND_STATS[kind.index()][3].load(Ordering::Relaxed)*heap_bytes();
    let (src,data) = host.upload_buffer(TILE).expect("upload");
    unsafe { std::ptr::write_bytes(data,0xd9,TILE as usize); }
    // Write one previously admitted tile per window on the GPU. A separate
    // fenced submission reads all populated pages plus one unmapped page.
    crate::host::upcheck::run(host, |list| unsafe {
        for resource in &resources { list.CopyBufferRegion(resource,0,&src,0,TILE); }
    }).expect("sparse writes completed");
    let bytes = N as u64 * (ACTIVE as u64+1) * TILE;
    let back = host.read_back_buffer(bytes).expect("readback");
    crate::host::upcheck::run(host, |list| unsafe {
        for (window,resource) in resources.iter().enumerate() {
            for i in 0..ACTIVE { list.CopyBufferRegion(&back,(window*(ACTIVE+1)+i) as u64*TILE,resource,i as u64*8*TILE,TILE); }
            list.CopyBufferRegion(&back,(window*(ACTIVE+1)+ACTIVE) as u64*TILE,resource,TILE,TILE);
        }
    }).expect("sparse reads completed");
    let mut ptr = std::ptr::null_mut();
    unsafe {
        back.Map(0,Some(&D3D12_RANGE { Begin: 0, End: bytes as usize }),Some(&mut ptr)).unwrap();
        assert!(!ptr.is_null());
        for (j,chunk) in std::slice::from_raw_parts(ptr.cast::<u8>(),bytes as usize).chunks_exact(TILE as usize).enumerate() {
            let window = j/(ACTIVE+1); let i = j%(ACTIVE+1);
            let expected = if i == 0 { 0xd9 } else if i == ACTIVE { 0 } else { ((window*ACTIVE+i)%251+1) as u8 };
            assert!(chunk.iter().all(|&b| b == expected),"window {window}, page {i}");
        }
        back.Unmap(0,Some(&D3D12_RANGE { Begin: 0, End: 0 }));
    }
    for (window,tile) in tiles.iter().step_by(ACTIVE).enumerate() {
        assert_eq!(unsafe { tile.cpu().read_volatile() },0xd9,"GPU-to-CPU tile {window}");
    }
    for resource in &resources {
        let call = Call { heap: None,kind: None,pages: (0..ACTIVE).map(|i| i as u32*8).collect(),flags: vec![D3D12_TILE_RANGE_FLAG_NULL;ACTIVE],starts: vec![0;ACTIVE],unmaps: ACTIVE as u32 };
        issue(host.queue(),resource,&call);
    }
    crate::host::upcheck::run(host, |_| {}).expect("all sparse unmaps completed");
    for tile in tiles { give_back(tile); }
    println!("STAGE45_SPARSE,windows={N},virtual_bytes={virtual_bytes},mapped_bytes={},pool_heap_bytes={heap_bytes_now},heap_granularity={},map_calls={map_calls},alloc_ms={alloc_ms:.3},map_ms={map_ms:.3},verified_bytes={bytes}",N as u64*ACTIVE as u64*TILE,heap_bytes());
}

#[cfg(test)]
pub(crate) fn stage50_test_flush() { flush_pending(); }
#[cfg(test)]
pub(crate) fn stage50_test_poll() { poll_mapping_retire(); }

// Sequential copy-only alias probe, not a production shared-owner path.
// A/B map one physical tile at distinct virtual offsets; explicit alias
// barriers and fences separate each access. Test both directions before
// considering a general shared physical page table.
#[test]
#[ignore = "hardware canonical tile alias probe"]
fn stage50_canonical_tile_alias() {
    let host=host().expect("D3D12 host");
    if !usable(Kind::Plain) { println!("STAGE50_INCONCLUSIVE,plain tiles unsupported"); return; }
    let a=reserved_buffer(4*TILE).expect("reserved A");
    let b=reserved_buffer(4*TILE).expect("reserved B");
    let tile=take(Kind::Plain).expect("one physical tile");
    unsafe { std::ptr::write_bytes(tile.cpu(),0x31,TILE as usize); }
    map(&a,1,Some(&tile));
    map(&b,2,Some(&tile));
    let back=host.read_back_buffer(3*TILE).expect("readback");
    let (src,data)=host.upload_buffer(TILE).expect("upload");
    unsafe { std::ptr::write_bytes(data,0x7e,TILE as usize); }
    let barrier=|| D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                pResourceBefore: std::mem::ManuallyDrop::new(None),
                pResourceAfter: std::mem::ManuallyDrop::new(None),
            }),
        },
    };
    crate::host::upcheck::run(host, |list| unsafe {
        list.ResourceBarrier(&[barrier()]);
        list.CopyBufferRegion(&back,0,&a,TILE,TILE);
    }).expect("initial alias read");
    crate::host::upcheck::run(host, |list| unsafe {
        list.ResourceBarrier(&[barrier()]);
        list.CopyBufferRegion(&b,2*TILE,&src,0,TILE);
    }).expect("alias B write");
    crate::host::upcheck::run(host, |list| unsafe {
        list.ResourceBarrier(&[barrier()]);
        list.CopyBufferRegion(&back,TILE,&a,TILE,TILE);
        list.ResourceBarrier(&[barrier()]);
        list.CopyBufferRegion(&back,2*TILE,&b,2*TILE,TILE);
    }).expect("alias reads after write");
    let mut ptr=std::ptr::null_mut();
    unsafe {
        back.Map(0,Some(&D3D12_RANGE { Begin:0,End:(3*TILE) as usize }),Some(&mut ptr)).unwrap();
        assert!(!ptr.is_null());
        for (i,chunk) in std::slice::from_raw_parts(ptr.cast::<u8>(),(3*TILE) as usize).chunks_exact(TILE as usize).enumerate() {
            assert!(chunk.iter().all(|&v|v==if i==0 {0x31} else {0x7e}),"alias read {i}");
        }
        back.Unmap(0,Some(&D3D12_RANGE {Begin:0,End:0}));
        assert_eq!(tile.cpu().read_volatile(),0x7e);
    }
    queue_map(&a,1,None);
    queue_return(&b,2,tile);
    flush_pending();
    crate::host::upcheck::run(host, |_| {}).expect("alias unmaps fenced");
    poll_mapping_retire();
    println!("STAGE50_ALIAS,virtual_bytes={},unique_backing_bytes={TILE},verified_bytes={}",8*TILE,3*TILE);
}

#[test]
fn stage51_tile_selection_and_runs() {
    assert_eq!(stage51_select([(0,0),(1,10),(2,4),(3,16)].into_iter(),4),Some(2));
    assert_eq!(stage51_select([(0,0),(1,10),(2,4),(3,16)].into_iter(),17),Some(3));
    assert_eq!(stage51_select([(0,0)].into_iter(),1),None);
    let mut bits=[0u64;WORDS];bits[0]=0xf000000000000000;bits[1]=15;
    assert_eq!(stage51_free_run(&bits,8),Some(60));
    assert_eq!(stage51_free_run(&bits,9),None);
    assert_eq!(stage51_free_run(&bits,1),Some(60));
    let f=D3D12_TILE_RANGE_FLAG_NONE;let z=D3D12_TILE_RANGE_FLAG_NULL;
    let p=[0,1,2,3,5,6,8,9,10];let flags=[f,f,f,f,z,z,f,f,f];let starts=[9,10,15,16,0,0,3,3,4];
    let runs=stage51_mapping_runs(&p,&flags,&starts,true);
    assert_eq!(runs,vec![(0,f,9,2),(2,f,15,2),(5,z,0,2),(8,f,3,1),(9,f,3,2)]);
    let expanded:Vec<_>=runs.iter().flat_map(|&(p,f,s,n)|(0..n).map(move|i|(p+i,f,if f==z {0}else{s+i}))).collect();
    assert_eq!(expanded,stage51_mapping_runs(&p,&flags,&starts,false).into_iter().map(|(p,f,s,_)|(p,f,s)).collect::<Vec<_>>());
}

#[test]
#[ignore = "hardware packed tile admission and contiguous runs"]
fn stage51_packed_tiles_gpu() {
    let host=host().expect("D3D12 host");let kind=Kind::Plain;
    if !usable(kind) {println!("STAGE51_INCONCLUSIVE,plain tiles unsupported");return;}
    let n=64usize;let resource=reserved_buffer(n as u64*TILE).expect("reserved buffer");
    let started=std::time::Instant::now();
    let tiles=reserve_tiles(kind,n).expect("packed transaction");
    let alloc_ms=started.elapsed().as_secs_f64()*1000.0;
    for (i,tile) in tiles.iter().enumerate() {unsafe {std::ptr::write_bytes(tile.cpu(),(i+1) as u8,TILE as usize)};}
    queue_maps(&resource,tiles.iter().enumerate().map(|(i,t)|(i as u32,t)));
    let before=STATS[0].load(Ordering::Relaxed);let saved=STAGE51[4].load(Ordering::Relaxed);
    flush_pending();
    let map_calls=STATS[0].load(Ordering::Relaxed)-before;
    let entries_saved=STAGE51[4].load(Ordering::Relaxed)-saved;
    let back=host.read_back_buffer(n as u64*TILE).expect("readback");
    crate::host::upcheck::run(host,|list|unsafe {list.CopyBufferRegion(&back,0,&resource,0,n as u64*TILE)}).expect("copy");
    let mut ptr=std::ptr::null_mut();
    unsafe {
        back.Map(0,None,Some(&mut ptr)).unwrap();
        for (i,bytes) in std::slice::from_raw_parts(ptr.cast::<u8>(),n*TILE as usize).chunks_exact(TILE as usize).enumerate() {
            assert!(bytes.iter().all(|&b|b==(i+1) as u8),"page {i}");
        }
        back.Unmap(0,Some(&D3D12_RANGE{Begin:0,End:0}));
    }
    for (i,tile) in tiles.into_iter().enumerate(){queue_return(&resource,i as u32,tile);}
    flush_pending();crate::host::upcheck::run(host,|_|{}).expect("unmap fence");poll_mapping_retire();
    println!("STAGE51_PACKED,pack={},runs={},tiles={n},alloc_ms={alloc_ms:.3},map_calls={map_calls},entries_saved={entries_saved},verified_bytes={}",stage51_pack(),stage51_runs(),n as u64*TILE);
    println!("{}",line());
}

#[test]
fn stage51_packing_preserves_capacity_and_fills_existing_heaps() {
    // Two holes, one large enough for the whole transaction: old first-fit
    // would use both heaps, best fit uses only one, preserving the small hole.
    let mut free=[3u32,9,5,0];
    let mut left=5u32;
    let mut chunks=0;
    while left!=0 {
        let at=stage51_select(free.iter().copied().enumerate(),left).unwrap();
        let n=free[at].min(left);free[at]-=n;left-=n;chunks+=1;
    }
    assert_eq!(chunks,1);assert_eq!(free,[3,9,0,0]);
    // A request bigger than all holes must not create a heap while space
    // remains, even when spanning several heaps is unavoidable.
    let mut left=12u32;
    while left!=0 {
        let at=stage51_select(free.iter().copied().enumerate(),left).unwrap();
        let n=free[at].min(left);free[at]-=n;left-=n;
    }
    assert_eq!(free,[0;4]);
}
