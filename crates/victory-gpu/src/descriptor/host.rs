//! Host descriptor heaps behind the title's shader-visible heaps (decision
//! 0007, step 3). Translated shaders index the heaps directly at the
//! title's descriptor positions, so each host heap keeps the title heap's
//! order: slot `i` is made from what the title wrote at slot `i`, when it
//! writes it (view creation and descriptor copies) and again when a draw
//! reads it through a table and finds the slot changed.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{VIEW_TAG, View, view_at};
use crate::host::host;

/// Bound dynamic raw views to their host buffer. Set VICTORY_RAW_VIEW_CLAMP=0
/// to use the requested range without querying the host width. From
/// fxceless/victory-fork pull request 1266 by lichenlang89 (dd5e8c9e), as
/// carried in CuteBooty/victory-8gb.
fn raw_view_clamp() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RAW_VIEW_CLAMP").is_none_or(|v| v != "0"))
}

/// A set of a heap's slots, a bit for each: no lock (a pass that went through
/// a set of 70,000 under its lock kept everyone who writes slots waiting for
/// 5 ms of a frame, timeline thin-6).
struct Slots(Vec<std::sync::atomic::AtomicU64>);

impl Slots {
    fn new(count: usize) -> Self {
        let mut bits = Vec::new();
        bits.resize_with(count.div_ceil(64), Default::default);
        Slots(bits)
    }

    fn put(&self, slot: u32) {
        if let Some(bits) = self.0.get(slot as usize / 64) {
            bits.fetch_or(1 << (slot % 64), std::sync::atomic::Ordering::AcqRel);
        }
    }

    /// Whether it is there.
    fn has(&self, slot: u32) -> bool {
        self.0.get(slot as usize / 64).is_some_and(|bits| {
            bits.load(std::sync::atomic::Ordering::Acquire) & 1 << (slot % 64) != 0
        })
    }

    /// Whether it was there.
    fn remove(&self, slot: u32) -> bool {
        use std::sync::atomic::Ordering::{AcqRel, Acquire};
        let bit = 1 << (slot % 64);
        self.0.get(slot as usize / 64).is_some_and(|bits| {
            bits.load(Acquire) & bit != 0 && bits.fetch_and(!bit, AcqRel) & bit != 0
        })
    }

    fn of(n: usize, mut bits: u64, out: &mut Vec<u32>, which: &impl Fn(u32) -> bool) {
        while bits != 0 {
            let slot = n as u32 * 64 + bits.trailing_zeros();
            bits &= bits - 1;
            if which(slot) {
                out.push(slot);
            }
        }
    }

    /// Those that `which` says, in order.
    fn all(&self, which: impl Fn(u32) -> bool) -> Vec<u32> {
        let mut out = Vec::new();
        for (n, bits) in self.0.iter().enumerate() {
            Self::of(n, bits.load(std::sync::atomic::Ordering::Acquire), &mut out, &which);
        }
        out
    }

    /// All of them, and none is left.
    fn take(&self) -> Vec<u32> {
        use std::sync::atomic::Ordering::{AcqRel, Acquire};
        let mut out = Vec::new();
        for (n, bits) in self.0.iter().enumerate() {
            if bits.load(Acquire) != 0 {
                Self::of(n, bits.swap(0, AcqRel), &mut out, &|_| true);
            }
        }
        out
    }
}

/// The record each slot of a heap was last made from, and a lock for every
/// few hundredth of the slots: whoever makes a slot holds its lock, and no
/// other.
///
/// One lock for the heap was what everything of a frame waited for once the
/// lists were translated by threads of ours: half of what those did, two
/// thirds of the heaps' records and half of the pass over the buffer views
/// (profile thin-2).
struct Made {
    keys: Vec<std::sync::atomic::AtomicU64>,
    locks: [Mutex<()>; Self::LOCKS],
}

impl Made {
    const LOCKS: usize = 512;

    fn new(count: usize) -> Self {
        let mut keys = Vec::new();
        keys.resize_with(count, Default::default);
        Made { keys, locks: [const { Mutex::new(()) }; Self::LOCKS] }
    }

    /// The lock slot `index` is made under. Neighbours have different ones.
    fn lock(&self, index: u32) -> std::sync::MutexGuard<'_, ()> {
        self.locks[index as usize % Self::LOCKS].lock().unwrap_or_else(|e| e.into_inner())
    }

    fn get(&self, index: u32) -> Option<u64> {
        Some(self.keys.get(index as usize)?.load(std::sync::atomic::Ordering::Acquire))
    }

    /// Under the slot's lock.
    fn set(&self, index: u32, key: u64) {
        if let Some(k) = self.keys.get(index as usize) {
            k.store(key, std::sync::atomic::Ordering::Release);
        }
    }
}

static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// `VICTORY_RELEASE_STALE_SLOTS=1` (off): host view slots made from a record
/// whose view is gone (the title released its resource) are made null in a
/// slow sweep, a window of slots a second, and the host resource each kept is
/// retired after the lists in flight. Without it such a slot keeps that card
/// memory until the title writes the slot again, which a slot it never uses
/// again never is: memory out of every counter of ours (#414). Read once.
pub(crate) fn release_stale_slots_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RELEASE_STALE_SLOTS").is_some_and(|v| v == "1"))
}

/// Since the start: slots made null by [`release_stale_slots_on`]'s sweep,
/// and the bytes their kept resources had.
pub(crate) static STALE_RELEASED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Whether a slot seen made from record key `seen` (a view record: its
/// generation part not 0) is to be made null, now that, under its lock, it
/// holds key `now`, whose view is `now_alive`: only if the slot was not
/// written again in between (the title's new write wins) and the view is
/// gone.
fn stale_release(seen: u64, now: u64, now_alive: bool) -> bool {
    seen != 0 && seen >> 32 != 0 && now == seen && !now_alive
}

pub(crate) struct HostHeap {
    /// Identity of this host heap instance, checked by [`release`] so a stale
    /// list resetting after a title heap was replaced at the same address does
    /// not free slots belonging to the new heap.
    id: u64,
    pub(crate) buffer_sweep: Mutex<crate::draw::BufferSweep>,
    /// Slots the texture pass beside the lists left to them
    /// (`crate::host::aside::textures_switch`).
    pub(crate) handed: Mutex<crate::host::aside::Handed>,
    pub(crate) buffer_frame: std::sync::atomic::AtomicU64,
    pub(crate) heap: ID3D12DescriptorHeap,
    cpu: usize,
    step: u32,
    /// Slots mirroring the title's; view heaps have `dynamic` more.
    count: u32,
    /// Dynamic slots past `count`: [`DYNAMIC`] in view heaps, none in
    /// sampler heaps. (Upstream falls back to 2^16 on a capped host heap;
    /// ours keeps 2^18 there: 2^16 and 2^17 both ran out in this title.)
    dynamic: u32,
    sampler: bool,
    /// Where the raw twins of the title's slots start
    /// (`victory_shader::emit::raw_views`; 0: there are none), and which of
    /// them are not null.
    raw: u32,
    twins: Vec<std::sync::atomic::AtomicBool>,
    /// When each slot was written last (with `crate::book`; else empty).
    #[cfg(feature = "diagnostics")]
    written: Vec<std::sync::atomic::AtomicU32>,
    /// The record (view index and generation) each slot was last made from.
    made: Made,
    /// The same for a slot whose descriptor is made and stays (else 0): what
    /// [`HostHeap::mirror`] asks first, without the lock. Changed under it.
    quick: Vec<std::sync::atomic::AtomicU64>,
    /// The records of the title's heap as the pass over records copied in
    /// as bytes last saw them ([`Copied::changes`]). Made on first
    /// use.
    copied: Mutex<Vec<u8>>,
    /// New ones of them that wait for a draw ([`HostHeap::copied_wait`]),
    /// by the frame they were found in.
    waiting: Mutex<std::collections::VecDeque<(u64, Vec<u32>)>>,
    /// The slots made from a texture whose memory was found away, with what
    /// they were made from and when that was
    /// ([`HostHeap::texture_slot_gone`]).
    away: Mutex<std::collections::HashMap<u32, (u64, u64)>>,
    /// The slots [`HostHeap::texture_slot_gone`] gave up as streamed out
    /// (shown a gray stand-in), until their memory is noted as mapped again:
    /// then they go first in the queue ([`HostHeap::texture_slots_remapped`]).
    gone_slots: Mutex<std::collections::HashSet<u32>>,
    /// The host resource each slot views, held while the slot does: shaders
    /// index heaps directly, so a slot the title has not rewritten since it
    /// released the resource may still be read, and a freed host resource
    /// read there is a GPU page fault (the console reads stale memory).
    ///
    /// A lock for each slot: one for the heap was what the recording threads
    /// waited for most (5.6 % of their time, profile waits-1: each descriptor
    /// made for a draw takes it, and lets go of what the slot held under it).
    kept: Box<[Mutex<Option<ID3D12Resource>>]>,
    /// Where the search for free dynamic slots starts, and which are taken
    /// (by lists not yet reset).
    next: Mutex<(u32, DynamicSlots)>,
    /// With [`view_split_adaptive`]: the title's high mark and the dynamic
    /// slots held back for it ([`HostHeap::title_reaches`]).
    split: Option<Split>,
    /// The title slots with a host counterpart: `count`, and with
    /// [`view_split_adaptive`] the dynamic slots given to the title since.
    /// What [`HostHeap::count`] answers.
    mirrored: std::sync::atomic::AtomicU32,
    /// How many dynamic slots are free (changed under `next`'s lock): with
    /// fewer than a table needs, the search is not made. Once the world
    /// had taken them all, every later table of the frame searched every
    /// slot before it was refused.
    free: std::sync::atomic::AtomicU32,
    /// The shortest table that found no run of free slots since slots were
    /// last given back (changed under `next`'s lock; `u32::MAX`: none).
    /// Until something is given back the free runs only shrink, so a table
    /// of that length or longer is refused without the search. Enough
    /// slots were free, but in pieces, and every such table walked the
    /// whole ring before it was refused: 0.33 ms each with 131,072 slots,
    /// 1.0 s of the recording threads in a frame that refused 3,143 (run
    /// 45), under the lock all of them need. (A free run that lies across
    /// the place the search starts from is seen by neither.)
    too_long: std::sync::atomic::AtomicU32,
    /// View heaps: the upload buffer of strides, format kinds and title
    /// addresses by slot (`victory_shader::emit::SLOT_STRIDES`), its GPU address
    /// and its mapping.
    strides: Option<(ID3D12Resource, u64, usize)>,
    /// Title slots holding buffer views. Such a view gets its host slot
    /// (and its memory a host copy) only when something reads it: a draw
    /// through a table, or [`HostHeap::buffer_slots`] for shaders that pick
    /// buffers from the whole heap.
    buffers: Slots,
    /// Of those and of the slots that left the set: the ones written since
    /// [`HostHeap::buffer_changes`] last took them.
    changed: Slots,
    /// Title slots holding a view of a texture the title may fill itself (a
    /// placed texture, a texture object), with the frame from which they
    /// are due: such a texture is uploaded when a draw reads it through a
    /// table; one a shader picks by a computed index is brought up to date
    /// from here ([`HostHeap::texture_slots_due`]).
    textures: Mutex<TextureQueue>,
    /// What `textures` holds, read without its lock ([`QueueMarks`]).
    marks: std::sync::Arc<QueueMarks>,
    /// Capacity hints for [`Due`] (`again`, `fresh`, `checked`), pre-allocated
    /// before taking `textures`'s lock so steady-state passes avoid reallocs
    /// inside the critical section.
    due_hints: [std::sync::atomic::AtomicUsize; 3],
    /// Per title slot, the frame (plus one; 0: never) in which a draw last
    /// read it through a table, or made a table it lies in (with
    /// [`TABLED_READ`] set if the draw read it). The draw that
    /// reads such a slot brings its texture up to date itself and the slot
    /// then leaves `textures`; a write of a slot that was a table's within
    /// the last [`TABLED_FRAMES`] frames is due only [`TABLED_GRACE`]
    /// frames later, by when its draw has read it. A title that builds a
    /// table per draw writes thousands of texture views a frame into slots
    /// only tables read (some 2,500 a frame in one
    /// measured scene, a few hundred textures over and over), and every
    /// one of them stood in the queue of textures picked by index, ahead
    /// of or behind the ones shaders do pick by index.
    tabled: Vec<std::sync::atomic::AtomicU32>,
    /// The title memory each placed texture view of this heap describes,
    /// by slot and by address ([`Spans`]): which slots a newer view of
    /// other memory there makes stale, and which to look at again when the
    /// runtime maps, unmaps or writes memory ([`remapped`]).
    placed: std::sync::Arc<Mutex<Spans>>,
    /// The slots that may be in `placed` (a slot noted there is put here
    /// under its lock, and taken out when it is forgotten there; a slot
    /// another's view made stale stays, which says only "may"): a write of
    /// any other view needs nothing of `placed` ([`spans_quick`]).
    spanned: Slots,
}

/// Since the last frame line: writes that left `placed` alone
/// ([`spans_quick`]), writes that took its lock.
pub(crate) static SPANS_QUICK: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Whether a slot's write of no placed texture view leaves `placed` alone
/// when the slot is not in it ([`HostHeap::spanned`]; `VICTORY_SPANS_QUICK=1`;
/// off by default: its lock is taken for every write, as before).
///
/// Ported from Belobug/VIctory-Belobug-AMD a284ca7 (on by default there).
/// Every record the pass over records copied as bytes mirrors went by that
/// one lock of the heap, from six threads, with the title's own threads and
/// the texture passes: 4 of the 16 ms a frame the submitting thread waited
/// for that pass were its threads waiting there (in one of their
/// timelines). What is done is the same: forgetting a slot that is not there does
/// nothing.
fn spans_quick() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_SPANS_QUICK") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SPANS_QUICK").is_some_and(|v| v != "0"))
}

/// The spans of every view heap made ([`HostHeap::placed`]), for the
/// texture code, which has no heap at hand ([`next_start`],
/// [`first_viewed`]).
static PLACED_SPANS: Mutex<Vec<std::sync::Weak<Mutex<Spans>>>> = Mutex::new(Vec::new());

/// Where the next texture placed inside `[start, end)` starts, past the
/// first bytes of the one at `start` ([`HEAD`]): what is there of the
/// texture at `start` ends there, whatever its full size. `None`: no view
/// in a slot shaders pick by index describes memory in that range.
pub(crate) fn next_start(start: u64, end: u64) -> Option<u64> {
    let heaps = PLACED_SPANS.lock().unwrap_or_else(|e| e.into_inner());
    heaps
        .iter()
        .filter_map(std::sync::Weak::upgrade)
        .filter_map(|spans| spans.lock().unwrap_or_else(|e| e.into_inner()).next_start(start, end))
        .min()
}

/// How many slots shaders pick by index hold a view of a placed texture
/// with bytes in title memory `[start, end)` now, over every view heap
/// ([`Spans::slots_holding`]): for the runtime's streaming lines, which ask
/// whether what a read put into pages lies under a texture's view.
pub(crate) fn slots_holding(start: u64, end: u64) -> usize {
    let heaps = PLACED_SPANS.lock().unwrap_or_else(|e| e.into_inner());
    heaps
        .iter()
        .filter_map(std::sync::Weak::upgrade)
        .map(|spans| spans.lock().unwrap_or_else(|e| e.into_inner()).slots_holding(start, end).len())
        .sum()
}

/// The lowest level that a view of the placed texture at `start` shows,
/// over the slots shaders pick by index that hold one now. The title
/// views a texture from the first level it holds. `None`: no such slot.
pub(crate) fn first_viewed(start: u64) -> Option<u32> {
    let heaps = PLACED_SPANS.lock().unwrap_or_else(|e| e.into_inner());
    heaps
        .iter()
        .filter_map(std::sync::Weak::upgrade)
        .filter_map(|spans| spans.lock().unwrap_or_else(|e| e.into_inner()).first_viewed(start))
        .min()
}

/// Levels on demand (`crate::tiles`): where the placed textures start
/// whose first level with memory changed since a texture pass last took
/// them ([`HostHeap::texture_views_remade`]).
static RESHOWN: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// The first level with memory of the placed texture at `start` changed:
/// its slots are made again at the next texture pass.
pub(crate) fn levels_changed(start: u64) {
    RESHOWN.lock().unwrap_or_else(|e| e.into_inner()).push(start);
}

/// [`levels_changed`] once the submissions begun so far (that of the list
/// whose step calls this among them) have run.
pub(crate) fn levels_changed_after(start: u64) {
    let after = crate::host::submissions().0;
    RESHOWN_AFTER.lock().unwrap_or_else(|e| e.into_inner()).push((after, start));
}

static RESHOWN_AFTER: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

/// Slots that show a placed texture from another level than the title's view
/// in them says now, and are made from that view when the upload it needs
/// has run ([`HostHeap::texture_slot_flip`]).
struct Flip {
    /// The submission to wait for.
    after: u64,
    /// The heap (its address), the slot, where its record is and which
    /// record it was.
    heap: usize,
    index: u32,
    handle: u64,
    key: u64,
    /// The frame it was asked in, of a slot that shows nothing of the
    /// texture until then ([`HostHeap::texture_slot_show_after`]).
    late: Option<u64>,
}

/// Whether a title slot shows a texture that is new to it only once the
/// submission with its upload has finished (`VICTORY_SHOW_AFTER=1`; off).
/// Shown at once, the lists already on the card read it by index while it is
/// made: all three losses whose report had the address book (n08, n11, n15)
/// were page faults in a texture made and shown in the last tenth of a
/// second.
pub(crate) fn show_after() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SHOW_AFTER").is_some_and(|v| v != "0"))
}

/// Whether a title slot that would show a texture made while submissions
/// begun before it may still run shows it only once those have finished
/// (`VICTORY_SHOW_NEW_LATER=1`; off: at once, as before). Also an A/B switch
/// in diag builds (`VICTORY_AB`).
///
/// Ported from Belobug/VIctory-Belobug-AMD 4cd2d13 and 91018a5, where it is
/// on by default: [`show_after`] leaves out slots made "at once" from a
/// draw's table, the texture pass's paths that are no upload of theirs, and
/// the heap's own look at buffer views; that fork's device losses with the
/// texture pool (steps-ab2, start-3, a user's play-1125-2107 without ray
/// tracing) were all page faults at the first byte of a texture in a block
/// made that millisecond, its slot changed "at once" while lists sent before
/// read that slot by index. `HostHeap::mirror` then holds such a slot on what
/// it showed (or the neutral texture) and flips it when every submission
/// begun before the texture was made has finished.
pub(crate) fn show_new_later() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_SHOW_NEW_LATER") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SHOW_NEW_LATER").is_some_and(|v| v == "1"))
}

/// Slots [`show_new_later`] holds back now: heap, slot, record. (A slot
/// held back is held once, not again at each draw that reads it.)
static NEW_PENDING: std::sync::LazyLock<Mutex<std::collections::HashSet<(usize, u32, u64)>>> =
    std::sync::LazyLock::new(Default::default);

/// Slots held back by [`show_new_later`] since the start.
pub(crate) static NEW_LATER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The submissions begun when the host texture `view` shows was made, if
/// one begun before that may still run (`crate::pool::begun_before`). The
/// host texture is made here if it is not yet, as [`make`] would.
fn begun_before(view: &View) -> Option<u64> {
    // (Resolved first: the texture made here, a moment ago, is the case.)
    let shader = match view {
        View::Placed(false, resource, _) if resource[0] != 1 => placed_texture(view)?,
        View::Shader(..) => view.clone(),
        _ => return None,
    };
    let View::Shader(resource, _) = shader else {
        return None;
    };
    let texture = crate::resource::host_resource(resource as crate::object::This)?;
    crate::pool::begun_before(texture)
}

/// Slots shown late ([`show_after`]), the frames they waited, the longest;
/// those that were given the neutral texture meanwhile; those not shown any
/// more when their time came.
static LATE: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// What a texture slot showed before its last write: its record (0: null or
/// the neutral texture), when (ms), and the submissions begun and finished.
#[cfg(feature = "diagnostics")]
static BEFORE: Mutex<std::collections::BTreeMap<u32, (u64, u64, (u64, u64), &'static str)>> =
    Mutex::new(std::collections::BTreeMap::new());

#[cfg(feature = "diagnostics")]
fn note_before(index: u32, was: u64, by: &'static str) {
    if crate::book::on() {
        let entry = (was, crate::host::now_ms(), crate::host::submissions(), by);
        BEFORE.lock().unwrap_or_else(|e| e.into_inner()).insert(index, entry);
    }
}

/// The kinds of texture a gray stand-in is made for, in the place of one
/// that is not there yet ([`neutral_of`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Neutral {
    /// 1x1, for 2D views and arrays.
    Flat,
    /// 1 texel wide, for 1D views and arrays.
    Line,
    /// 1x1x1, for 3D views.
    Volume,
    /// 1x1 with six faces, for cube views and cube arrays.
    Cube,
}

/// Whether 1D, 3D and cube views get a gray stand-in of their kind too, not
/// a null view (`VICTORY_NEUTRAL_ALL_KINDS`, on unless `=0`: as before, only
/// 2D views and arrays). A null view reads as zeros, so a cube or a volume a
/// material samples while its texture is not there yet (waiting, unmade, let
/// go) read black where a 2D one already read gray. After VIctory-NVIDIA
/// b4c33f1b (mikey, GPL-3.0-or-later, as this). Which black patches this
/// accounts for is not attributed; [`NEUTRAL_KINDS`] counts the slots.
pub(crate) fn neutral_all_kinds() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_NEUTRAL_ALL_KINDS").is_none_or(|v| v != "0"))
}

/// Since the start: slots shown a gray stand-in by [`neutral_for`], by kind
/// ([`Neutral`]: 2D, 1D, 3D, cube).
pub(crate) static NEUTRAL_KINDS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The 1x1 gray stand-in of 2D views ([`neutral_of`]).
fn neutral() -> Option<&'static ID3D12Resource> {
    neutral_of(Neutral::Flat)
}

/// The gray stand-in texture of `kind`, made once: colour 0x80, alpha a half
/// (`VICTORY_NEUTRAL_ALPHA`, 0 to 255; unset: 128, as in 0.8.2).
fn neutral_of(kind: Neutral) -> Option<&'static ID3D12Resource> {
    static TEXTURES: [std::sync::OnceLock<Option<ID3D12Resource>>; 4] = [const { std::sync::OnceLock::new() }; 4];
    TEXTURES[kind as usize].get_or_init(|| make_neutral(kind)).as_ref()
}

/// Makes the gray stand-in of `kind` ([`neutral_of`]): one level of
/// R8G8B8A8, every face of a cube filled.
fn make_neutral(kind: Neutral) -> Option<ID3D12Resource> {
    let (dimension, depth_or_array) = match kind {
        Neutral::Flat => (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 1u16),
        Neutral::Line => (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 1),
        Neutral::Volume => (D3D12_RESOURCE_DIMENSION_TEXTURE3D, 1),
        Neutral::Cube => (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 6),
    };
    let host = host()?;
    let device = &host.device;
    let (from, data) = host.upload_buffer(256)?;
    // SAFETY: the buffer's mapping; plain creation and recording, waited
    // for before what it names goes.
    unsafe {
        // Colour 0x80 (the middle, for colour, normal and material textures alike);
        // alpha 0x80, a half, as in 0.8.2. `VICTORY_NEUTRAL_ALPHA=127`: just under a
        // half, so that surfaces cut out by alpha (leaves, fences, wires) are
        // discarded while their texture is not there, and not drawn as grey or
        // stippled sheets (after VIctory-Belobug-AMD 803a301c, eikkapine). 0.8.3 had
        // that by default without a comparison; whole vehicles drawn with a cut-out
        // test can vanish with it while their textures load, so it waits for one.
        let alpha = std::env::var("VICTORY_NEUTRAL_ALPHA").ok().and_then(|v| v.trim().parse::<u8>().ok()).unwrap_or(0x80);
        for pixel in std::slice::from_raw_parts_mut(data, 256).chunks_exact_mut(4) {
            pixel.copy_from_slice(&[0x80, 0x80, 0x80, alpha]);
        }
        let mut made: Option<ID3D12Resource> = None;
        device
            .CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: dimension,
                    Width: 1,
                    Height: 1,
                    DepthOrArraySize: depth_or_array,
                    MipLevels: 1,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut made,
            )
            .ok()?;
        let made = made?;
        let queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COPY, ..Default::default() })
            .ok()?;
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY).ok()?;
        let list: ID3D12GraphicsCommandList =
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None).ok()?;
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                Width: 1,
                Height: 1,
                Depth: 1,
                RowPitch: 256,
            },
        };
        let source = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&from),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
        };
        // Every face of a cube from the same texel (a volume: its one slice).
        let subresources = if dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(depth_or_array) };
        for sub in 0..subresources {
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&made),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub },
            };
            list.CopyTextureRegion(&to, 0, 0, 0, &source, None);
        }
        list.Close().ok()?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
        queue.ExecuteCommandLists(&[Some(windows::core::Interface::cast(&list).ok()?)]);
        queue.Signal(&fence, 1).ok()?;
        // (Without an event: this waits.)
        fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).ok()?;
        if kind != Neutral::Flat {
            tracing::info!("textures: gray stand-in made for {kind:?} views (VICTORY_NEUTRAL_ALL_KINDS=0: a null view)");
        }
        Some(made)
    }
}

/// Whether DXGI format `format` is read as integers: the UINT and SINT formats
/// and the stencil planes' views.
fn integer_format(format: u32) -> bool {
    matches!(format, 3 | 4 | 7 | 8 | 12 | 14 | 17 | 18 | 22 | 25 | 30 | 32 | 36 | 38 | 42 | 43 | 47 | 50 | 52 | 57 | 59 | 62 | 64)
}

/// Makes the descriptor of a gray stand-in ([`neutral_of`]) for a slot of
/// `view` at `at`, if the view is a 2D texture's or an array's (with
/// [`neutral_all_kinds`] also a 1D, 3D or cube texture's, of a stand-in of
/// that kind); else a null one of its kind.
fn neutral_for(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Option<ID3D12Resource> {
    const TEXTURE1D: u32 = 2;
    const TEXTURE1D_ARRAY: u32 = 3;
    const TEXTURE2D: u32 = 4;
    const TEXTURE2D_ARRAY: u32 = 5;
    const TEXTURE3D: u32 = 8;
    const TEXTURECUBE: u32 = 9;
    const TEXTURECUBE_ARRAY: u32 = 10;
    let (dimension, format) = match view {
        View::Shader(_, Some(desc)) => (desc[1], desc[0]),
        View::Placed(false, resource, desc) if resource[0] != 1 => (desc[1], desc[0]),
        _ => (0, 0),
    };
    // A view read as integers (UINT, SINT, a stencil plane) takes the typed null: the
    // stand-in's view is UNORM, and an integer read of it is undefined (float, UNORM, SNORM
    // and block-compressed views read it as a half). Said once.
    if integer_format(crate::resource::pc_format(format)) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(format, "a view read as integers gets a null view, not the gray stand-in (said once)");
        });
        null_for(view, at);
        return None;
    }
    let all = neutral_all_kinds();
    let srv = |dimension, anonymous| D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        ViewDimension: dimension,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: anonymous,
    };
    let (kind, desc) = match dimension {
        TEXTURE2D => (
            Neutral::Flat,
            srv(
                D3D12_SRV_DIMENSION_TEXTURE2D,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
            ),
        ),
        TEXTURE2D_ARRAY => (
            Neutral::Flat,
            srv(
                D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_SRV { MipLevels: 1, ArraySize: 1, ..Default::default() },
                },
            ),
        ),
        TEXTURE1D if all => (
            Neutral::Line,
            srv(
                D3D12_SRV_DIMENSION_TEXTURE1D,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture1D: D3D12_TEX1D_SRV { MipLevels: 1, ..Default::default() } },
            ),
        ),
        TEXTURE1D_ARRAY if all => (
            Neutral::Line,
            srv(
                D3D12_SRV_DIMENSION_TEXTURE1DARRAY,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture1DArray: D3D12_TEX1D_ARRAY_SRV { MipLevels: 1, ArraySize: 1, ..Default::default() },
                },
            ),
        ),
        TEXTURE3D if all => (
            Neutral::Volume,
            srv(
                D3D12_SRV_DIMENSION_TEXTURE3D,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture3D: D3D12_TEX3D_SRV { MipLevels: 1, ..Default::default() } },
            ),
        ),
        TEXTURECUBE if all => (
            Neutral::Cube,
            srv(
                D3D12_SRV_DIMENSION_TEXTURECUBE,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 { TextureCube: D3D12_TEXCUBE_SRV { MipLevels: 1, ..Default::default() } },
            ),
        ),
        TEXTURECUBE_ARRAY if all => (
            Neutral::Cube,
            srv(
                D3D12_SRV_DIMENSION_TEXTURECUBEARRAY,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    TextureCubeArray: D3D12_TEXCUBE_ARRAY_SRV { MipLevels: 1, NumCubes: 1, ..Default::default() },
                },
            ),
        ),
        _ => {
            null_for(view, at);
            return None;
        }
    };
    let (Some(texture), Some(host)) = (neutral_of(kind), host()) else {
        null_for(view, at);
        return None;
    };
    // SAFETY: a slot of our heap, a live texture of the view's kind.
    unsafe { host.device.CreateShaderResourceView(texture, Some(&desc), at) };
    NEUTRAL_KINDS[kind as usize].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Some(texture.clone())
}

/// Gives a pending block-compressed SRV the same neutral sample as a deferred
/// upload. Zero-filled samples can appear green in a material that decodes
/// centered chroma. Other view formats retain their typed nulls.
///
/// `VICTORY_NEUTRAL_PENDING=0`: the typed null for these too, as before, so one build shows both
/// sides.
///
/// `path`: which of [`NEUTRAL`]'s counts the slot joins (both sides of the switch count).
fn streaming_fallback(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE, path: usize) -> Option<ID3D12Resource> {
    let format = match view {
        View::Shader(_, Some(desc)) => DXGI_FORMAT(desc[0] as i32),
        View::Placed(false, resource, desc) if resource[0] != 1 => DXGI_FORMAT(desc[0] as i32),
        _ => DXGI_FORMAT_UNKNOWN,
    };
    match format {
        DXGI_FORMAT_BC1_UNORM
        | DXGI_FORMAT_BC1_UNORM_SRGB
        | DXGI_FORMAT_BC2_UNORM
        | DXGI_FORMAT_BC2_UNORM_SRGB
        | DXGI_FORMAT_BC3_UNORM
        | DXGI_FORMAT_BC3_UNORM_SRGB
        | DXGI_FORMAT_BC4_UNORM
        | DXGI_FORMAT_BC5_UNORM
        | DXGI_FORMAT_BC7_UNORM
        | DXGI_FORMAT_BC7_UNORM_SRGB => {
            NEUTRAL[path].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if neutral_pending() {
                neutral_for(view, at)
            } else {
                null_for(view, at);
                None
            }
        }
        _ => {
            null_for(view, at);
            None
        }
    }
}

/// Whether a compressed texture that is not there yet is shown as the neutral texture on the two
/// paths of [`streaming_fallback`] (on; `VICTORY_NEUTRAL_PENDING=0`: as a typed null).
fn neutral_pending() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_NEUTRAL_PENDING").is_none_or(|v| v != "0"))
}

/// Since the start, slots that got the neutral texture in the place of one that is not there:
/// as their view was taken back, as their texture had no host object yet (both
/// [`streaming_fallback`]; with `VICTORY_NEUTRAL_PENDING=0` these got a null and are counted
/// all the same), and as their upload waited (the stand-in there was before).
static NEUTRAL: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];
const TAKEN_BACK: usize = 0;
const NO_OBJECT: usize = 1;
const UPLOAD_WAITS: usize = 2;

/// Logs [`NEUTRAL`] once a second, with how many slots hold the neutral texture then (its
/// references but the one of its owner: each slot that shows it keeps one). For setting a mark
/// of a wrongly coloured object against what the slots were given in that second.
fn log_neutral() {
    ages::line();
    use std::sync::atomic::Ordering::Relaxed;
    static AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static WAS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];
    let now = crate::host::now_ms();
    let at = AT.load(Relaxed);
    if now < at + 1000 || AT.compare_exchange(at, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let n = [0, 1, 2].map(|i| NEUTRAL[i].load(Relaxed));
    let new = [0, 1, 2].map(|i| n[i] - WAS[i].swap(n[i], Relaxed));
    // (Asked for only once one was given: the texture is made on its first use.)
    let held = if n[2] != 0 || (neutral_pending() && n[0] + n[1] != 0) {
        neutral().map_or(0, |t| crate::host::references(t).saturating_sub(1))
    } else {
        0
    };
    let refused = crate::resource::refusals();
    tracing::info!(
        "neutral texture in the place of one not there, in the last second (since the start): {} ({}) as a view was taken back, {} ({}) as the texture had no host object yet, {} ({}) as its upload waited; {held} slots hold it now{}; host textures that could not be made, since the start: {} for want of memory (tried again), {} for good",
        new[0],
        n[0],
        new[1],
        n[1],
        new[2],
        n[2],
        if neutral_pending() { "" } else { " (VICTORY_NEUTRAL_PENDING=0: the first two got a null)" },
        refused[0],
        refused[1]
    );
}

/// Since the start, slots whose upload had run but whose memory was not mapped at that moment:
/// in the queue again ([`HostHeap::texture_slots_flip`]).
pub(crate) static FLIP_AWAY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether such a slot is put back into the texture pass's queue (on;
/// `VICTORY_FLIP_REQUEUE=0`: it is in no queue, as before).
fn flip_requeue() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FLIP_REQUEUE").is_none_or(|v| v != "0"))
}

static FLIPS: Mutex<Vec<Flip>> = Mutex::new(Vec::new());

/// Deferred slot flips recorded into an open or not-yet-submitted command
/// list (`HostHeap::flip`), tracked so a one-shot decoration bake draw can
/// promote them out of the `neutral()` gray stand-in before sampling them.
pub(crate) struct PendingListFlip {
    id: u64,
    pub(crate) origin: (usize, u64),
    flip: Flip,
}

impl PendingListFlip {
    pub(crate) fn index(&self) -> u32 {
        self.flip.index
    }

    pub(crate) fn handle(&self) -> u64 {
        self.flip.handle
    }

    pub(crate) fn key(&self) -> u64 {
        self.flip.key
    }
}

/// A scope is sorted and deduplicated by the caller. None is the original
/// heap-wide path; Some never claims a different slot's pending callback.
fn bake_scope_contains(scope: Option<&[u32]>, index: u32) -> bool {
    scope.is_none_or(|slots| slots.binary_search(&index).is_ok())
}

/// Leave unrelated callbacks in the original queue, including their ids and
/// recording epochs. The caller holds the pending-list mutex across selection.
fn take_bake_pending(pending: &mut Vec<PendingListFlip>, heap: usize, scope: Option<&[u32]>) -> (Vec<PendingListFlip>, usize) {
    if scope.is_none() {
        let (selected, rest): (Vec<_>, Vec<_>) = pending.drain(..).partition(|entry| entry.flip.heap == heap);
        *pending = rest;
        return (selected, 0);
    }
    let mut deferred = 0;
    // Compact in place; in the scoped case only the selected callbacks
    // require a new allocation. Other heaps and slots retain their order.
    let selected = pending.extract_if(.., |entry| {
        if entry.flip.heap != heap { return false; }
        let selected = bake_scope_contains(scope, entry.flip.index);
        deferred += usize::from(!selected);
        selected
    }).collect();
    (selected, deferred)
}

static NEXT_PENDING_FLIP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static PENDING_LIST_FLIPS: Mutex<Vec<PendingListFlip>> = Mutex::new(Vec::new());
static PENDING_LIST_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn take_pending_list_flip(id: u64) -> Option<Flip> {
    if PENDING_LIST_COUNT.load(std::sync::atomic::Ordering::Acquire) == 0 {
        return None;
    }
    let mut pending = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
    let pos = pending.iter().position(|p| p.id == id)?;
    let entry = pending.swap_remove(pos);
    PENDING_LIST_COUNT.store(pending.len(), std::sync::atomic::Ordering::Release);
    Some(entry.flip)
}

fn remove_pending_list_flip(id: u64) {
    let _ = take_pending_list_flip(id);
}

/// Makes the slots whose new texture's upload has run
/// ([`HostHeap::texture_slots_flip`]); on any thread. Not if the heap is at
/// something else: the next texture pass does.
pub(crate) fn flip_now() {
    let _ = super::with_view_heap(HostHeap::texture_slots_flip);
}

/// Since the start: slots made from their new view after its upload had run,
/// and those the title had written again by then.
pub(crate) static FLIPPED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The key of the record at `handle`, a view's descriptor slot; 0: none.
fn record_key(handle: u64) -> u64 {
    // SAFETY: the handle is a descriptor slot in title memory.
    let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
    if tag == VIEW_TAG { u64::from(generation) << 32 | u64::from(i) } else { 0 }
}

/// Levels on demand (`crate::tiles`): where the placed textures start
/// whose last upload left a held level without tiles (the card had no
/// room, or no heap could be had), and when (`crate::host::moment`). A
/// texture pass makes their slots due again once the card has room
/// ([`HostHeap::texture_slots_waiting`]).
static WAITING: Mutex<std::collections::BTreeMap<u64, u64>> = Mutex::new(std::collections::BTreeMap::new());

/// The last upload of the placed texture at `start` left a held level
/// without tiles. A texture picked by index is uploaded once and then
/// only when its memory is found changed, and its staging buffer goes
/// with the upload: without this the level stayed empty (the texture
/// blurred, or black if no level had tiles) for as long as the title left
/// its memory alone, where a texture refused for want of room is tried
/// again.
pub(crate) fn levels_waiting(start: u64) {
    WAITING.lock().unwrap_or_else(|e| e.into_inner()).insert(start, crate::host::moment());
}

/// Placed textures (by the start of their memory) filled while the runtime
/// was remapping with less than was mapped of them
/// (`crate::texture::fill_unlocked`), whose slots the next texture pass
/// makes due again; and how often in a row that was, which ends it: memory
/// that is shown and cannot be read would be uploaded again every frame.
static SHORT: Mutex<(std::collections::BTreeSet<u64>, std::collections::BTreeMap<u64, u32>)> =
    Mutex::new((std::collections::BTreeSet::new(), std::collections::BTreeMap::new()));

/// Fillings in a row of one texture that got less than was mapped, after
/// which its slots wait for the next notice of its memory.
const SHORT_IN_A_ROW: u32 = 8;

/// The placed texture at `start` was filled with less than was mapped.
pub(crate) fn read_short(start: u64) {
    let mut short = SHORT.lock().unwrap_or_else(|e| e.into_inner());
    let times = short.1.entry(start).or_insert(0);
    *times += 1;
    if *times <= SHORT_IN_A_ROW {
        short.0.insert(start);
    }
}

/// The placed texture at `start` was filled with all that was mapped.
pub(crate) fn read_all(start: u64) {
    let mut short = SHORT.lock().unwrap_or_else(|e| e.into_inner());
    if !short.1.is_empty() {
        short.1.remove(&start);
    }
}

/// Title memory by the placed texture views that describe it: per span of
/// memory (its start, its end at full size) the title slots holding a
/// view of a texture that takes exactly that span. A console title need
/// not clear a descriptor when it streams a texture out, so a newer view
/// that cannot be there together with an older one is all that says the
/// older one is stale ([`Rule`] says when that is). Views of one span with
/// different descriptions (the formats of one family, say) are one
/// texture's.
///
/// Spans may overlap: a texture's smallest levels lie at the start of its
/// memory, and a title that holds only those puts the next texture where
/// the larger ones would be (the title: three 512x256 textures
/// of 0x2c000 bytes each whose starts are 0x2000 and 0x4000 apart, all
/// three read by the same frame's draws, run 188). What is there of a
/// texture ends where the next one starts.
/// No host heap is needed, so it is tested without one.
#[derive(Default)]
pub(crate) struct Spans {
    /// When a newer view makes an older one stale.
    rule: Rule,
    by_start: std::collections::BTreeMap<u64, (u64, std::collections::BTreeSet<u32>)>,
    by_slot: std::collections::HashMap<u32, u64>,
    /// The longest span noted so far, for [`Spans::covering`].
    longest: u64,
    /// The level each slot's view starts at, and where what it is read from
    /// ends ([`Spans::shows`]).
    first: std::collections::HashMap<u32, (u32, u64)>,
    /// The bytes a placed texture takes, by resource description: worked
    /// out once for each (a title writes the views of a few thousand
    /// descriptions, thousands of times a frame).
    sizes: std::collections::HashMap<[u32; 14], Option<u64>>,
    /// `VICTORY_VIEW_REPOINT`: the slots left out, by span ([`repoint`]).
    orphans: repoint::Orphans,
}

mod repoint;

/// When a view the title writes makes an older view of other memory stale.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Rule {
    /// When it starts where the older one starts: at the same address
    /// with another length, or within the older one's first [`HEAD`]
    /// bytes (or the older within its own) and the two overlap. A view
    /// that only reaches into the address range of an older texture's
    /// larger levels says nothing, and neither does one of a texture
    /// beside it in the same block: textures smaller than [`HEAD`] are
    /// packed several to a block, and two of 0x300 bytes each, 0xd00
    /// apart, made each other null at every write, for good (upstream's
    /// finding, VIctory 6a5eb567, whose rule this is).
    #[default]
    Start,
    /// [`Rule::Start`] without the overlap: any start within [`HEAD`]
    /// bytes of the older one's (`VICTORY_STALE_TEXTURES=head`, the rule
    /// before).
    Head,
    /// Whenever their spans at full size overlap (the rule until run
    /// 188, where it made null the slots of textures packed as above:
    /// each view written took its neighbours out of the queue and off the
    /// card, for good). `VICTORY_STALE_TEXTURES=overlap`.
    Overlap,
    /// Never; a view that would be stale under [`Rule::Overlap`] is left
    /// out of the spans instead. `VICTORY_STALE_TEXTURES=0`, as before.
    Never,
}

/// The first bytes of a placed texture that are its own under
/// [`Rule::Start`]: the 4 KiB block its smallest levels share. (Of 129
/// pairs of overlapping neighbours in the listings of runs 188 and 189,
/// none starts closer than 0x2000 to the one before it.)
const HEAD: u64 = 4096;

impl Spans {
    /// The bytes of title memory a placed texture with the resource
    /// description `desc` takes (`crate::resource::placed_bytes`).
    fn bytes(&mut self, desc: &[u32; 14]) -> Option<u64> {
        if let Some(&known) = self.sizes.get(desc) {
            return known;
        }
        let bytes = crate::resource::placed_bytes(desc);
        self.sizes.insert(*desc, bytes);
        bytes
    }

    /// The starts of the spans that overlap `[start, end)`, each taken to
    /// end where the next one starts: the last span that starts before
    /// `start`, if it reaches past it at full size, and every span that
    /// starts inside.
    fn overlapping(&self, start: u64, end: u64) -> Vec<u64> {
        let before = self
            .by_start
            .range(..start)
            .next_back()
            .filter(|(_, span)| span.0 > start)
            .map(|(at, _)| *at);
        before.into_iter().chain(self.by_start.range(start..end).map(|(at, _)| *at)).collect()
    }

    /// Slot `index` holds a view of a texture in `[start, end)`. `newer`:
    /// the title wrote it now, so the slots whose views cannot be there
    /// with it ([`Rule`]) are stale: they are returned, and forgotten.
    /// Otherwise (a draw made the slot from what it held), and under
    /// [`Rule::Never`], a view that clashes with other spans is left out.
    fn note(&mut self, index: u32, start: u64, end: u64, newer: bool) -> Vec<u32> {
        let same = |span: Option<&(u64, std::collections::BTreeSet<u32>)>| span.is_some_and(|s| s.0 == end);
        if self.by_slot.get(&index) == Some(&start) && same(self.by_start.get(&start)) {
            return Vec::new();
        }
        self.forget(index);
        // (Address 0 is no memory: a view the title wrote before it placed
        // its texture. Every such view made every other one stale.)
        if start == 0 || end <= start {
            return Vec::new();
        }
        let rule = self.rule;
        let near = self.by_start.range(start.saturating_sub(HEAD - 1)..start.saturating_add(HEAD));
        // (What the rule before made stale and this one leaves: a neighbour in the block.)
        let beside = |at: u64, older_end: u64| at != start && !(at < end && start < older_end);
        // The spans the view cannot be there with.
        let clashing: Vec<u64> = match rule {
            Rule::Start => {
                let mut left = 0;
                let clashing = near
                    .filter(|&(&at, span)| {
                        let is_beside = beside(at, span.0);
                        left += u64::from(is_beside && newer) * span.1.len() as u64;
                        !is_beside
                    })
                    .map(|(at, _)| *at)
                    .collect();
                if left != 0 {
                    STALE_LEFT.fetch_add(left, std::sync::atomic::Ordering::Relaxed);
                }
                clashing
            }
            Rule::Head => near.map(|(at, _)| *at).collect(),
            Rule::Overlap | Rule::Never => self.overlapping(start, end),
        };
        let mut stale = Vec::new();
        // (The clock only when slots left out are kept: a title writes thousands of views a frame.)
        let now = if repoint::on() { crate::host::now_ms() } else { 0 };
        for at in clashing {
            if at == start && same(self.by_start.get(&at)) {
                continue;
            }
            if !newer || rule == Rule::Never {
                // Left out: due again when memory under it changes ([`repoint`]).
                self.orphans.left_out(index, start, end, now);
                return stale;
            }
            if let Some((old_end, slots)) = self.by_start.remove(&at) {
                // The first of them are said with both spans, to tell a
                // replacement from a neighbour in one launch's log.
                static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 48 {
                    tracing::info!(
                        slot = index,
                        start = format_args!("{start:#x}"),
                        end = format_args!("{end:#x}"),
                        stale_start = format_args!("{at:#x}"),
                        stale_end = format_args!("{old_end:#x}"),
                        stale_slots = slots.len(),
                        rule = ?rule,
                        "a placed texture view makes older views of other memory stale"
                    );
                }
                for slot in slots {
                    self.by_slot.remove(&slot);
                    self.orphans.left_out(slot, at, old_end, now);
                    stale.push(slot);
                }
            }
        }
        self.by_start.entry(start).or_insert_with(|| (end, Default::default())).1.insert(index);
        self.longest = self.longest.max(end - start);
        self.by_slot.insert(index, start);
        stale
    }

    /// The view in slot `index` starts at level `first` of its texture; the
    /// memory of that and the smaller levels ends at `end`.
    fn shows(&mut self, index: u32, first: u32, end: u64) {
        self.first.insert(index, (first, end));
    }

    /// Whether slot `index`'s view is read from memory at or past `start`.
    fn reaches(&self, index: u32, start: u64) -> bool {
        self.first.get(&index).is_none_or(|&(_, end)| end > start)
    }

    /// The lowest level a view of the texture at `start` starts at.
    fn first_viewed(&self, start: u64) -> Option<u32> {
        self.by_start.get(&start)?.1.iter().filter_map(|slot| self.first.get(slot)).map(|&(first, _)| first).min()
    }

    /// The first span that starts inside `[start, end)` past the first
    /// [`HEAD`] bytes of it.
    fn next_start(&self, start: u64, end: u64) -> Option<u64> {
        self.by_start.range(start.saturating_add(HEAD)..end).next().map(|(at, _)| *at)
    }

    /// The slots that hold a view of the texture at `start`.
    fn slots_at(&self, start: u64) -> Vec<u32> {
        self.by_start.get(&start).map(|span| span.1.iter().copied().collect()).unwrap_or_default()
    }

    /// Slot `index` holds no placed texture view any more.
    fn forget(&mut self, index: u32) {
        self.first.remove(&index);
        // (Holds something else now: not kept as left out either.)
        self.orphans.forget(index);
        let Some(start) = self.by_slot.remove(&index) else {
            return;
        };
        if let Some(span) = self.by_start.get_mut(&start) {
            span.1.remove(&index);
            if span.1.is_empty() {
                let end = span.0;
                self.by_start.remove(&start);
                // The slots its view left out may be noted now ([`repoint`]).
                if repoint::on() {
                    self.orphans.touched(start, end, repoint::Why::Freed, crate::host::now_ms());
                }
            }
        }
    }

    /// The starts of every span that reaches into `[start, end)` at full size: those that start
    /// inside, and all that start before it and reach past `start` (not only the nearest one, as
    /// [`Spans::overlapping`] takes: a texture can cover a written range with other spans starting
    /// between its start and the range).
    fn covering(&self, start: u64, end: u64) -> Vec<u64> {
        self.by_start
            .range(start.saturating_sub(self.longest)..start)
            .filter(|(_, span)| span.0 > start)
            .chain(self.by_start.range(start..end))
            .map(|(at, _)| *at)
            .collect()
    }

    /// The slots whose texture's memory overlaps `[start, end)`. With `VICTORY_SPANS_COVER=1`
    /// every texture that covers it at full size ([`Spans::covering`]); else, as before, the
    /// nearest one before it ([`Spans::overlapping`]). Review item R2, off until measured: the
    /// wider look costs a walk back over the longest span on every notice.
    fn slots_in(&self, start: u64, end: u64) -> Vec<u32> {
        static COVER: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let cover = *COVER.get_or_init(|| std::env::var_os("VICTORY_SPANS_COVER").is_some_and(|v| v == "1"));
        if cover { self.covering(start, end) } else { self.overlapping(start, end) }
            .iter()
            .filter_map(|at| self.by_start.get(at))
            .flat_map(|span| span.1.iter().copied())
            .filter(|&slot| self.reaches(slot, start))
            .collect()
    }

    /// The slots of the textures that hold bytes of `[start, end)`, for a
    /// write there: as [`Spans::slots_in`], but when a texture starts at
    /// `start` itself the one before it is left out (it ends where that
    /// one starts, and a request that fills a texture begins at its first
    /// byte: `slots_in` would name its neighbour with every such write).
    fn slots_holding(&self, start: u64, end: u64) -> Vec<u32> {
        if end <= start {
            return Vec::new();
        }
        let before = if self.by_start.contains_key(&start) {
            None
        } else {
            self.by_start.range(..start).next_back().filter(|(_, span)| span.0 > start).map(|(_, span)| span)
        };
        before
            .into_iter()
            .chain(self.by_start.range(start..end).map(|(_, span)| span))
            .flat_map(|span| span.1.iter().copied())
            .filter(|&slot| self.reaches(slot, start))
            .collect()
    }
}

/// Title memory written behind the guards' back whose bytes are there
/// (DirectStorage's reads into physical pages, at the addresses the title
/// has them mapped; `crate::watch::title_memory_written`), since a texture
/// pass last took the ranges ([`page_written`]). Kept apart from
/// [`REMAPPED`] so that what such writes do is counted by itself.
static PAGE_WRITTEN: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());
/// Physical-page writes retained specifically for one-shot decoration and character
/// texture bakes when `VICTORY_PAGE_WRITES` bit 2 is off (the default): normal
/// frames stay free of queue flooding while every bake still sees freshly
/// DirectStorage-streamed texture bytes immediately instead of waiting on
/// `RECHECK_FRAMES`.
static BAKE_PAGE_WRITTEN: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

/// Since the start: such ranges kept for a pass; ranges dropped because no
/// pass took them; slots of placed textures that held bytes of them when a
/// pass took them; of those, the slots whose texture had been uploaded
/// before the write (out of the queue, or in it after an upload): they are
/// the ones that kept the bytes from before, and the ones made due when
/// `VICTORY_PAGE_WRITES` asks for it.
pub(crate) static PAGE_WRITES: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Frames from the pass that takes a written range to the look at its
/// slots: the levels of one texture arrive in a few requests, and a look
/// two frames on takes those of the next frame with it.
const PAGE_WRITE_AFTER: u64 = 2;

/// The bytes of a write the guards do not see are in title memory `[at,
/// at + len)`: the placed textures there changed with no descriptor
/// written and nothing mapped. Kept for the next texture pass
/// ([`HostHeap::texture_slots_page_written`]), as [`remapped`] keeps its
/// ranges; locks one mutex and calls nothing.
pub(crate) fn page_written(at: usize, len: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    // Ranges kept until a pass takes them ([`kept_ranges`]).
    let (keep, most) = kept_ranges();
    let (start, end) = (at as u64, at.saturating_add(len) as u64);
    if end <= SPANNED[0].load(Relaxed) || start >= SPANNED[1].load(Relaxed) {
        return;
    }
    let mut ranges = PAGE_WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    PAGE_WRITES[0].fetch_add(1, Relaxed);
    if let Some(last) = ranges.last_mut()
        && last.1 == start
    {
        last.1 = end;
        return;
    }
    if let Some(dropped) = make_room(&mut ranges, keep, most) {
        PAGE_WRITES[1].fetch_add(dropped, Relaxed);
    }
    ranges.push((start, end));
}

/// Title memory the runtime mapped, unmapped or is about to write since a
/// texture pass last took the ranges ([`remapped`]).
static REMAPPED: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

/// The lowest start and the highest end of any span of [`Spans`] so far
/// (the start is `u64::MAX` until there is one): what the runtime does to
/// memory outside is none of the texture pass's business.
static SPANNED: [std::sync::atomic::AtomicU64; 2] = [
    std::sync::atomic::AtomicU64::new(u64::MAX),
    std::sync::atomic::AtomicU64::new(0),
];

/// Since the start: slots whose view a newer view of other memory there
/// made stale; ranges of memory noted as mapped, unmapped or written;
/// ranges dropped because no pass took them; slots made due by such
/// ranges; and made slots whose memory was found unmapped (made null).
pub(crate) static STALE: [std::sync::atomic::AtomicU64; 5] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// Since the start: slots given up as streamed out that were shown a gray
/// stand-in instead of a null view ([`HostHeap::texture_slot_gone`]), and of
/// them those put first in the queue when their memory was noted as mapped
/// again ([`HostHeap::texture_slots_remapped`]).
pub(crate) static GONE_NEUTRAL: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Whether a slot given up as streamed out shows a gray stand-in of its kind
/// and goes first in the queue when its memory comes back
/// (`VICTORY_GONE_NEUTRAL=0`: the fallback of a slot taken back, a null view
/// for all but compressed colour views, and its place among the others, as
/// before). A null view reads black: surfaces the title streamed out for a
/// moment stayed black until the pass got to their slots again. After
/// VIctory-NVIDIA 5b6d24c7 (tikD1337, GPL-3.0-or-later, as this).
fn gone_neutral_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_GONE_NEUTRAL").is_none_or(|v| v != "0"))
}

/// Since the start, slots a newer view beside theirs in one block left alone under
/// [`Rule::Start`] and would have made stale under [`Rule::Head`], counted at each such write.
pub(crate) static STALE_LEFT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// When a view the title writes makes older views of other memory stale
/// ([`Rule`]): where it starts in the block of their smallest levels and
/// overlaps them, by default; `VICTORY_STALE_TEXTURES=head`: wherever it
/// starts in that block, as before; `=0`: never; `=overlap`: wherever their
/// spans overlap, the rule until run 188.
fn stale_rule() -> Rule {
    static RULE: std::sync::OnceLock<Rule> = std::sync::OnceLock::new();
    *RULE.get_or_init(|| match std::env::var("VICTORY_STALE_TEXTURES").as_deref() {
        Ok("0") => Rule::Never,
        Ok("overlap") => Rule::Overlap,
        Ok("head") => Rule::Head,
        _ => Rule::Start,
    })
}

/// How many ranges of mapped or written memory are kept until a texture pass takes them, and
/// whether they are joined ([`join`]) before any are thrown away: 131,072 and joined, so that a
/// burst of mapping on several threads loses no notice of a texture's arrival (after upstream
/// VIctory a1bd1c0b). `VICTORY_REMAP_KEEP=0`: 32,768, all thrown away when full, as before.
fn kept_ranges() -> (bool, usize) {
    static KEEP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let keep = *KEEP.get_or_init(|| std::env::var_os("VICTORY_REMAP_KEEP").is_none_or(|v| v != "0"));
    (keep, if keep { 1 << 17 } else { 1 << 15 })
}

/// The runtime mapped or unmapped title memory `[at, at + len)`, or is
/// about to write it through the kernel (`crate::watch`): the placed
/// textures there may have arrived, gone, or changed with no descriptor
/// written. The range is kept for the next texture pass
/// ([`HostHeap::texture_slots_remapped`]). Called with the runtime's own
/// locks held: this locks one mutex of its own and calls nothing.
pub(crate) fn remapped(at: usize, len: usize) {
    // While this thread changes many mappings at once ([`remapped_gathered`])
    // the range waits for the queue until the end of them.
    let kept = GATHERED.with_borrow_mut(|kept| match kept {
        Some(kept) => {
            kept.push((at, len));
            true
        }
        None => false,
    });
    if !kept {
        record_ranges([(at, len)]);
    }
}

thread_local! {
    /// The ranges [`remapped`] keeps for the queue while this thread is in
    /// [`remapped_gathered`]; `None` outside it.
    static GATHERED: std::cell::RefCell<Option<Vec<(usize, usize)>>> = const { std::cell::RefCell::new(None) };
}

/// Runs `f`, which changes many mappings of title memory on this thread
/// (`VICTORY_MAP_ONCE=1`, the GPU's page-mapping copies): the ranges it
/// tells [`remapped`] of go into the queue at its end, in order, under one
/// taking of the queue's lock rather than one a range (the lock
/// DirectStorage's workers take for every request they write). Nothing reads
/// the queue for what `f` changes before the title has its call back: the
/// texture pass that takes them runs at a later submission. Inside another
/// such call: as that one. After VIctory-NVIDIA 59605c93 (duckey-dev).
pub(crate) fn remapped_gathered<R>(f: impl FnOnce() -> R) -> R {
    /// At the end (or a panic): what was kept, into the queue.
    struct Flush;
    impl Drop for Flush {
        fn drop(&mut self) {
            if let Some(kept) = GATHERED.with_borrow_mut(Option::take) {
                record_ranges(kept);
            }
        }
    }
    if GATHERED.with_borrow(Option::is_some) {
        return f();
    }
    GATHERED.with_borrow_mut(|kept| *kept = Some(Vec::new()));
    let _flush = Flush;
    f()
}

/// Records ranges in order, as [`remapped`] did each, taking the queue's
/// lock once (for the first range that touches made memory).
fn record_ranges(spans: impl IntoIterator<Item = (usize, usize)>) {
    use std::sync::atomic::Ordering::Relaxed;
    // Ranges kept until a pass takes them ([`kept_ranges`]).
    let (keep, most) = kept_ranges();
    let mut ranges = None;
    for (at, len) in spans {
        let (start, end) = (at as u64, at.saturating_add(len) as u64);
        if end <= SPANNED[0].load(Relaxed) || start >= SPANNED[1].load(Relaxed) {
            continue;
        }
        let ranges = ranges.get_or_insert_with(|| REMAPPED.lock().unwrap_or_else(|e| e.into_inner()));
        STALE[1].fetch_add(1, Relaxed);
        // Pages are mapped one after the other.
        if let Some(last) = ranges.last_mut()
            && last.1 == start
        {
            last.1 = end;
            continue;
        }
        if let Some(dropped) = make_room(ranges, keep, most) {
            // No pass runs (no shader that picks textures by index is bound):
            // the slots there are looked at when they are due, as before.
            STALE[2].fetch_add(dropped, Relaxed);
        }
        ranges.push((start, end));
    }
}

/// Room for one more range in a list kept for the texture pass that holds
/// `most`: when full, joined ([`join`]) if `keep`; if that leaves less than
/// an eighth of the list free, all of it is dropped, and how many is the
/// answer. In 0.8.3 a join that freed a few entries left the list full
/// again at the next push, and each push sorted all 131,072 under the
/// runtime's locks; now each join is followed by at least an eighth of the
/// list of pushes before the next.
fn make_room(ranges: &mut Vec<(u64, u64)>, keep: bool, most: usize) -> Option<u64> {
    if ranges.len() < most {
        return None;
    }
    if keep {
        join(ranges);
    }
    if ranges.len() < most - most / 8 {
        return None;
    }
    let dropped = ranges.len() as u64;
    ranges.clear();
    Some(dropped)
}

/// Ranges of memory, those that touch made one (DexNom/VIctory 921d8d3b:
/// several threads map and write, some 5,000 ranges a frame, the same
/// textures' over and over, and each was looked up).
fn join(ranges: &mut Vec<(u64, u64)>) {
    ranges.sort_unstable();
    ranges.dedup_by(|next, last| {
        if next.0 > last.1 {
            return false;
        }
        last.1 = last.1.max(next.1);
        true
    });
}

/// Frames for which a slot a draw read through a table counts as a table's
/// slot ([`HostHeap::tabled`]).
const TABLED_FRAMES: u64 = 240;

/// Frames a write of a table's slot waits in the queue for the draw that
/// reads it, before the slot is taken for one shaders pick by index.
/// Frames as `crate::frame::current` counts them: in one measured scene
/// the title begins two or three of them per frame it presents
/// (435 begun in the 353 s of run 52's, for some 140 presented).
const TABLED_GRACE: u64 = 8;

/// Frames for which a record copied into a slot a draw read through a
/// table is left to such a draw ([`HostHeap::copied_tabled`]).
const COPIED_FRAMES: u32 = 8;

/// Frames a record copied into any other slot waits for one, before it is
/// taken for one shaders pick by index ([`HostHeap::copied_wait`]).
const COPIED_GRACE: u64 = 4;

/// In [`HostHeap::tabled`]: a draw read the slot in that frame.
const TABLED_READ: u32 = 1 << 31;

/// Since the start: writes of texture views into slots that count as a
/// table's (due later), and slots that left the queue because a draw read
/// them through a table; of the latter, those a draw read again in the
/// frame of their first read ([`tabled_reread`]).
pub(crate) static TABLED_WRITES: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Whether slots draws read through tables leave the queue of textures
/// picked by index; `VICTORY_TABLED_TEXTURES=1` keeps them in it as
/// before.
fn tabled_out() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TABLED_TEXTURES").is_none_or(|v| v != "1"))
}

/// Whether a table read of a slot the queue holds leaves it out also when
/// the slot was read through a table before in the same frame
/// (`VICTORY_TABLED_REREAD=1`; off: once a frame, as before).
///
/// A slot leaves the queue at its first table read of a frame only. The
/// title rewrites tables' slots while it records (a table per draw), so a
/// slot written after that read waits in the queue `TABLED_GRACE` frames
/// for a draw, and the draws that read it in the same frame do not take it
/// out: the pass takes it 8 frames later and finds it uploaded by those
/// draws, or nothing to do (17,000-58,000 slots in 5 s of a heavy scene).
/// On, such a read takes it out
/// (asked by the queue's marks: needs `VICTORY_QUEUE_MARKS` on), and the
/// draw's gate for records it told of already (`Listed::tabled`) lets a
/// slot the queue holds through. Off by default: what a shader that picks
/// such a slot by index sees then comes from the draw's making of it, not
/// the pass's 8 frames later (a candidate of the flicker at scene loads,
/// analysis 6.12).
pub(crate) fn tabled_reread() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TABLED_REREAD").is_some_and(|v| v == "1"))
}

type FastMap<K, V> = std::collections::HashMap<K, V, std::hash::BuildHasherDefault<crate::host::AddressHash>>;

/// Entry flag: the slot was uploaded whole and has a fingerprint in
/// [`TextureQueue::checked`] (`checked.2 != 0`).
const FLAG_CHECKED: u8 = 1 << 0;
/// Entry flag: the slot was uploaded in part and has a mapped-bytes count
/// (`>= 1`) in [`TextureQueue::mapped`].
const FLAG_MAPPED: u8 = 1 << 1;
/// Entry flag: a slot given up as streamed out whose memory came back
/// ([`TextureQueue::changed_soon`]): taken with the slots looked at before,
/// the first of a pass.
const FLAG_SOON: u8 = 1 << 2;
/// Sentinel index in [`Due::again`] meaning the slot has no [`Checked`] entry.
const NO_CHECKED: u32 = u32::MAX;

/// Hot per-slot record in [`TextureQueue::entries`]: packed to 32 bytes so
/// scanning the queue for due slots touches half as many cache lines, with
/// cold recheck/partial-mapped fields split into side maps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    /// The frame from which the slot is due.
    due: u64,
    /// The frame it was written in.
    written: u64,
    /// Which write of the queue put it here: the pass hands it back with
    /// what it did, so a slot written again meanwhile stays as written.
    write: u64,
    /// The title descriptor slot index.
    index: u32,
    /// Looks in a row that found nothing to upload (its memory not mapped,
    /// or no more of it than at the last upload).
    looks: u8,
    /// Bitmask of [`FLAG_CHECKED`], [`FLAG_MAPPED`] and [`FLAG_SOON`].
    flags: u8,
}

const _: () = assert!(std::mem::size_of::<Entry>() == 32);

/// Which title slots the queue of textures picked by index holds, readable
/// without its lock: for each slot the write number of its entry (0: none),
/// plus the queue's monotonic write counter and whether any slots are held
/// back for lack of card room. Changed only by the queue itself, under its
/// lock; read without it by the places that would change nothing if they took
/// it: a slot's record noted that takes out a slot the queue does not hold,
/// or keeps one it holds (`seen`); a table read or a stale view that takes
/// out a slot it does not hold. Whoever reads a mark while the queue changes
/// it sees the slot as it was just before or just after: as if it had taken
/// the lock a moment earlier or later, which it may always have done.
///
/// The recording threads, the heaps' records thread and the draws note
/// every slot record they make here: the line split by place (18ff932) says
/// how many of the lock's takings changed nothing, and how long everyone
/// waited for it (33-44 s of other threads in a run of 150 s before, against
/// 3.8-5.2 s of the pass, in two runs).
/// `VICTORY_QUEUE_MARKS=0`: the lock is taken every time, as before.
#[derive(Default)]
pub(crate) struct QueueMarks {
    slots: Box<[std::sync::atomic::AtomicU64]>,
    writes: std::sync::atomic::AtomicU64,
    has_held: std::sync::atomic::AtomicBool,
}

impl QueueMarks {
    fn new(count: usize) -> Self {
        QueueMarks {
            slots: (0..count).map(|_| std::sync::atomic::AtomicU64::new(0)).collect(),
            writes: std::sync::atomic::AtomicU64::new(0),
            has_held: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Under the queue's lock: slot `index` holds the entry of write
    /// `write` (0: none).
    fn set(&self, index: u32, write: u64) {
        if let Some(mark) = self.slots.get(index as usize) {
            mark.store(write, std::sync::atomic::Ordering::Release);
        }
    }

    /// The write of slot `index`'s entry (0: none); `None`: not known here
    /// (past the marks), the queue knows.
    fn get(&self, index: u32) -> Option<u64> {
        Some(self.slots.get(index as usize)?.load(std::sync::atomic::Ordering::Acquire))
    }

    /// Under the queue's lock: records the latest write counter.
    fn note_write(&self, write: u64) {
        self.writes.store(write, std::sync::atomic::Ordering::Release);
    }

    /// The queue's write counter, read without its lock.
    fn writes(&self) -> u64 {
        self.writes.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Under the queue's lock: records whether any slots are held back.
    fn set_held(&self, held: bool) {
        self.has_held.store(held, std::sync::atomic::Ordering::Release);
    }

    /// Whether any slots are currently held back for lack of card room.
    fn has_held(&self) -> bool {
        self.has_held.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// Whether the queue's marks ([`QueueMarks`]) spare its lock
/// (`VICTORY_QUEUE_MARKS=0`: not).
fn queue_marks() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_QUEUE_MARKS").is_none_or(|v| v != "0"))
}

/// The queue's lock was not taken at place `site` (`super::queue_site`), as
/// nothing would have changed: counted in `super::QUEUE_LOCK`, by the
/// thread in batches (these happen hundreds of thousands of times in five
/// seconds, on many threads at once).
fn not_taken(site: usize) {
    use super::queue_site::COUNT;
    const BATCH: u32 = 64;
    thread_local! {
        static NOT_TAKEN: std::cell::Cell<[u32; COUNT]> = const { std::cell::Cell::new([0; COUNT]) };
    }
    NOT_TAKEN.with(|n| {
        let mut counts = n.get();
        counts[site] += 1;
        if counts[site] >= BATCH {
            super::QUEUE_LOCK[3][site].fetch_add(u64::from(counts[site]), std::sync::atomic::Ordering::Relaxed);
            counts[site] = 0;
        }
        n.set(counts);
    });
}

/// Whether a slot's record of a texture object the host renders to or writes
/// (a target, depth or unordered access texture: not `resource::title_fills`)
/// is queued for the pass over textures picked by index, as any texture
/// (`VICTORY_QUEUE_HOST_TEXTURES=0`: it is not; the slot leaves the queue as
/// a buffer view's would).
///
/// The pass takes such a slot and finds nothing to bring up to date: it
/// neither makes nor uploads anything for it, and takes it out
/// (`draw.rs` `heap_textures`, the first of its "nothing to bring up to
/// date"). The title writes such views into its tables' slots every frame,
/// so they are queued again and again, take the queue's lock, and stand
/// among the slots due (58,978 of 90,699 slots the pass took in 5 s of a
/// heavy scene found nothing to do; the line
/// of 18ff932 says how many of those were such views). Off by default: the
/// slots due are fewer, so a pass reaches others sooner, the catch-up budget
/// (`VICTORY_TEXTURE_CATCHUP`, by the count due) starts less often, and a
/// bake's pass is asked less often (the queue's write count).
pub(crate) fn queue_host_textures() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_QUEUE_HOST_TEXTURES").is_none_or(|v| v != "0"))
}

/// Records of textures the host writes left out of the queue
/// ([`queue_host_textures`]) since the start, counted by each thread in
/// batches.
pub(crate) static HOST_TEXTURES_LEFT_OUT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn host_texture_left_out() {
    const BATCH: u32 = 64;
    thread_local! {
        static N: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    N.with(|n| {
        let now = n.get() + 1;
        if now >= BATCH {
            HOST_TEXTURES_LEFT_OUT.fetch_add(u64::from(now), std::sync::atomic::Ordering::Relaxed);
            n.set(0);
        } else {
            n.set(now);
        }
    });
}

/// The queue of title slots whose texture view waits to be brought up to
/// date for shaders that pick textures by index: which are due, and in
/// which order (no host heap needed, so it is tested without one).
///
/// Dense `entries` + `by_slot` index keeps full-queue scans contiguous in
/// cache and slot updates O(1); cold recheck and partial-mapped metadata live
/// in side maps keyed by slot and guarded by entry flags.
#[derive(Default)]
pub(crate) struct TextureQueue {
    /// Dense 32-byte hot entries; `by_slot[index] == pos` iff
    /// `entries[pos].index == index`.
    entries: Vec<Entry>,
    by_slot: FastMap<u32, u32>,
    /// Cold metadata for slots uploaded whole and waiting for a look again;
    /// contains `index` iff the entry's [`FLAG_CHECKED`] bit is set (`c.2 != 0`).
    checked: FastMap<u32, Checked>,
    /// Cold metadata for slots uploaded in part (`>= 1` mapped bytes);
    /// contains `index` iff the entry's [`FLAG_MAPPED`] bit is set.
    mapped: FastMap<u32, u64>,
    /// Slots held back because the card had no room for the host copy
    /// they need ([`TextureQueue::hold`]), each with the write it was
    /// held as.
    held: FastMap<u32, u64>,
    writes: u64,
    /// What the queue holds, for reading without the lock (the host heap
    /// keeps the same; none in tests made without a heap).
    marks: std::sync::Arc<QueueMarks>,
}

impl TextureQueue {
    /// An empty queue whose marks are `marks`.
    fn with_marks(marks: std::sync::Arc<QueueMarks>) -> Self {
        TextureQueue { marks, ..Default::default() }
    }

    fn entry(&self, index: u32) -> Option<&Entry> {
        let &pos = self.by_slot.get(&index)?;
        Some(&self.entries[pos as usize])
    }

    /// Slot `index` holds fresh `entry` (`flags == 0`) now.
    fn put(&mut self, index: u32, entry: Entry) {
        debug_assert_eq!(entry.index, index);
        debug_assert_eq!(entry.flags, 0);
        self.marks.set(index, entry.write);
        if let Some(&pos) = self.by_slot.get(&index) {
            let slot = &mut self.entries[pos as usize];
            let old_flags = slot.flags;
            *slot = entry;
            if old_flags & FLAG_CHECKED != 0 {
                self.checked.remove(&index);
            }
            if old_flags & FLAG_MAPPED != 0 {
                self.mapped.remove(&index);
            }
        } else {
            let pos = self.entries.len() as u32;
            self.entries.push(entry);
            self.by_slot.insert(index, pos);
        }
    }

    /// Slot `index` leaves the queue; whether it was there.
    fn take_out(&mut self, index: u32) -> bool {
        let Some(pos) = self.by_slot.remove(&index) else {
            return false;
        };
        let removed = self.entries.swap_remove(pos as usize);
        debug_assert_eq!(removed.index, index);
        if let Some(moved) = self.entries.get(pos as usize) {
            self.by_slot.insert(moved.index, pos);
        }
        if removed.flags & FLAG_CHECKED != 0 {
            self.checked.remove(&index);
        }
        if removed.flags & FLAG_MAPPED != 0 {
            self.mapped.remove(&index);
        }
        self.marks.set(index, 0);
        true
    }

    /// A texture view was written into slot `index` in `frame`, due from
    /// frame `due`. `seen`: it was not written, a draw or the pass made
    /// the host slot from a view the queue may hold already, which then
    /// stays as it is.
    fn written(&mut self, index: u32, frame: u64, due: u64, seen: bool) {
        if seen && self.by_slot.contains_key(&index) {
            return;
        }
        self.writes += 1;
        let write = self.writes;
        self.marks.note_write(write);
        self.put(index, Entry { due, written: frame, write, index, looks: 0, flags: 0 });
    }

    fn remove(&mut self, index: u32) {
        self.take_out(index);
    }

    /// Up to `max` slots due at `frame`, each with its write number, in
    /// the order to serve them:
    /// - first the ones looked at before (their memory was not mapped, or
    ///   only part of it): the look is a query, and memory that has
    ///   arrived since is what the title streamed in last;
    /// - then the others, the newest write first and the oldest next, in
    ///   turns: slot order served the low slots of a backlog of
    ///   25,000-40,000 while the textures of the shot on screen waited
    ///   (run 52: 98% of the drawn pixels had no colour texture in the
    ///   first 3D frames).
    #[cfg(test)]
    fn due(&self, frame: u64, max: usize) -> Vec<(u32, u64)> {
        let (due, _) = self.due_and_census(frame);
        due.order(max)
    }

    /// [`TextureQueue::due`]'s slots, not in order yet, and
    /// [`TextureQueue::census`], in one look at every slot: what the queue's
    /// lock is held for. The order is made after it is let go
    /// ([`Due::ordered`]). Ordered under the lock, the queue of some 40,000
    /// slots in the first gameplay area kept it 1-5 ms a pass, and the
    /// title's recording threads, whose every descriptor copy notes its slot
    /// here, waited that long behind it (run timeline, 2026-11-26).
    fn collect_due_and_census(&self, frame: u64, due: &mut Due) -> [u64; 6] {
        scan_due(&self.entries, frame, due, |index| self.checked.get(&index).copied(), None)
    }

    /// The queue's entries, copied into `into` (for a scan without the lock, [`queue_snapshot`]).
    fn copy_entries(&self, into: &mut Vec<Entry>) {
        into.clear();
        into.extend_from_slice(&self.entries);
    }

    /// The [`Checked`] record of slot `index`, if it has one.
    fn checked_record(&self, index: u32) -> Option<Checked> {
        self.checked.get(&index).copied()
    }
}

/// Whether the pass scans a copy of the queue's entries without its lock
/// (`VICTORY_QUEUE_SNAPSHOT=1`; off). Under the lock the pass took every queued
/// slot's entry and the records of the due ones looked at again; the title's
/// threads that queue or take out slots waited behind it (another lineage's
/// notes put that lock's waits at 6-10 times the views'). With the switch the
/// lock is held for a copy of the entries (32 bytes each) and, again briefly,
/// for the records of the due slots that have one. What is taken is what was
/// queued when copied: a slot written after that is handed out with its older
/// write, and what the pass tells of it is not taken for the newer one (the
/// queue matches writes, [`TextureQueue::note_served`]).
fn queue_snapshot() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_QUEUE_SNAPSHOT").is_some_and(|v| v == "1"))
}

/// The records of the slots [`scan_due`] deferred (`wanted`: their place in `due.again`, their
/// slot), from `checked`, in the order the scan met them.
fn fill_checked(due: &mut Due, wanted: &[(u32, u32)], mut checked: impl FnMut(u32) -> Option<Checked>) {
    for &(pos, index) in wanted {
        if let Some(record) = checked(index) {
            due.again[pos as usize].2 = due.checked.len() as u32;
            due.checked.push(record);
        }
    }
}

/// The slots of `entries` due at `frame` into `due` (in their order), and the
/// queue's counts ([`TextureQueue::census`]); `checked` gives a slot's
/// [`Checked`] record for those looked at again.
fn scan_due(
    entries: &[Entry],
    frame: u64,
    due: &mut Due,
    mut checked: impl FnMut(u32) -> Option<Checked>,
    mut defer: Option<&mut Vec<(u32, u32)>>,
) -> [u64; 6] {
    {
        let mut c = [entries.len() as u64, 0, 0, 0, 0, 0];
        for e in entries {
            let mapped = e.flags & FLAG_MAPPED != 0;
            let again = e.flags & FLAG_CHECKED != 0;
            if mapped {
                c[3] += 1;
            } else if again {
                c[5] += 1;
            } else if e.looks > 0 {
                c[2] += 1;
            }
            if e.due <= frame {
                c[1] += 1;
                if !again {
                    c[4] = c[4].max(frame.saturating_sub(e.written));
                }
                if e.looks > 0 || mapped || e.flags & FLAG_SOON != 0 {
                    // (Only these can wait for a look again: `recheck`
                    // leaves a look, `partly` some bytes mapped; and slots
                    // given up as streamed out go first when they come back.)
                    let checked_pos = if again && let Some(defer) = defer.as_deref_mut() {
                        // (Asked later: its place in `due.again` and its slot.)
                        defer.push((due.again.len() as u32, e.index));
                        NO_CHECKED
                    } else if again {
                        if let Some(record) = checked(e.index) {
                            let pos = due.checked.len() as u32;
                            due.checked.push(record);
                            pos
                        } else {
                            NO_CHECKED
                        }
                    } else {
                        NO_CHECKED
                    };
                    due.again.push((e.index, e.write, checked_pos));
                } else {
                    due.fresh.push((e.index, e.write));
                }
            }
        }
        c
    }
}

impl TextureQueue {
    #[cfg(test)]
    fn due_and_census(&self, frame: u64) -> (Due, [u64; 6]) {
        let mut due = Due::default();
        let c = self.collect_due_and_census(frame, &mut due);
        (due, c)
    }

    /// Every queued slot due at `frame`, and whether it was already uploaded
    /// (in part, or whole and waiting for another look).
    fn all_due(&self, frame: u64) -> Vec<(u32, bool)> {
        self.entries
            .iter()
            .filter(|e| e.due <= frame)
            .map(|e| (e.index, e.flags & (FLAG_MAPPED | FLAG_CHECKED) != 0))
            .collect()
    }

    /// Whether slot `index` was already uploaded before (out of the queue, or
    /// queued after an upload in part or whole).
    fn was_uploaded(&self, index: u32) -> bool {
        self.entry(index).is_none_or(|e| e.flags & (FLAG_MAPPED | FLAG_CHECKED) != 0)
    }

    /// Diagnostic description of slot `index` at `frame`.
    #[cfg(feature = "diagnostics")]
    fn slot_state(&self, index: u32, frame: u64) -> String {
        match self.entry(index) {
            None => "not queued".into(),
            Some(e) => format!(
                "queued due={} written@{} looks={} part_mapped={} recheck={}",
                if e.due <= frame { "now".to_string() } else { format!("@{}", e.due) },
                e.written,
                e.looks,
                self.mapped(index),
                e.flags & FLAG_CHECKED != 0
            ),
        }
    }
}

/// What [`TextureQueue::recheck`] noted of a slot uploaded whole: where its
/// memory is (address, bytes), its fingerprint, the looks that found it
/// unchanged, the frame of the upload.
pub(crate) type Checked = (u64, u64, u64, u8, u64);

/// What the pass over textures picked by index found of a slot it took, as
/// told to the queue ([`HostHeap::texture_slots_told`]).
#[derive(Clone, Copy, Debug)]
pub(crate) enum Told {
    /// Up to date ([`HostHeap::texture_slot_done`]): due again from frame
    /// `.0` with `.1` bytes of its memory there, or not until written.
    Done(Option<(u64, u64)>),
    /// Uploaded whole, looked at again ([`HostHeap::texture_slot_recheck`]):
    /// from frame, memory (address, bytes), fingerprint, looks, upload frame.
    Recheck(u64, (u64, u64), u64, u8, u64),
    /// Nothing to upload now ([`HostHeap::texture_slot_later`]): frame, most.
    Later(u64, u64),
    /// No room on the card ([`HostHeap::texture_slot_held`]): until frame.
    Held(u64),
}

/// The slots due, taken from the queue ([`TextureQueue::collect_due_and_census`]):
/// `(slot, write, checked_pos_or_NO_CHECKED)` of those looked at before,
/// `(slot, write)` of the others, and the side table of [`Checked`] records.
#[derive(Default)]
struct Due {
    again: Vec<(u32, u64, u32)>,
    fresh: Vec<(u32, u64)>,
    checked: Vec<Checked>,
}

const _: () = assert!(std::mem::size_of::<(u32, u64, u32)>() == 16);
const _: () = assert!(std::mem::size_of::<(u32, u64)>() == 16);

impl Due {
    fn with_capacity(again: usize, fresh: usize, checked: usize) -> Self {
        Due {
            again: Vec::with_capacity(again),
            fresh: Vec::with_capacity(fresh),
            checked: Vec::with_capacity(checked),
        }
    }

    /// Up to `max` of them, in the order [`TextureQueue::due`] serves them.
    #[cfg(test)]
    fn order(self, max: usize) -> Vec<(u32, u64)> {
        self.ordered(max).0
    }

    /// [`Due::order`], and beside it what [`TextureQueue::checked`] said of
    /// each when they were taken.
    fn ordered(self, max: usize) -> (Vec<(u32, u64)>, Vec<Option<Checked>>) {
        if max == 0 {
            return (Vec::new(), Vec::new());
        }
        let Due { mut again, mut fresh, checked } = self;
        // With turns, slots never uploaded get at least half the places
        // ([`queue_turns`]).
        let turns = queue_turns();
        let again_most = if turns { max - fresh.len().min(max / 2) } else { max };
        // By the number of the write, counted over the run.
        if again.len() > again_most {
            again.select_nth_unstable_by_key(again_most, |e| std::cmp::Reverse(e.1));
            again.truncate(again_most);
        }
        again.sort_unstable_by_key(|e| std::cmp::Reverse(e.1));
        let cap = (again.len() + fresh.len()).min(max);
        let mut order: Vec<(u32, u64)> = Vec::with_capacity(cap);
        let mut known: Vec<Option<Checked>> = Vec::with_capacity(cap);
        for &(index, write, checked_pos) in &again {
            order.push((index, write));
            known.push((checked_pos != NO_CHECKED).then(|| checked[checked_pos as usize]));
        }
        let need = max - order.len();
        if need > 0 && !fresh.is_empty() {
            if fresh.len() > need {
                // Only select the `top_n` newest and `bot_n` oldest entries
                // instead of sorting the entire fresh backlog.
                let top_n = need.div_ceil(2);
                let bot_n = need / 2;
                fresh.select_nth_unstable_by_key(top_n, |e| std::cmp::Reverse(e.1));
                let (top, rest) = fresh.split_at_mut(top_n);
                top.sort_unstable_by_key(|e| std::cmp::Reverse(e.1));
                if bot_n > 0 {
                    rest.select_nth_unstable_by_key(bot_n, |e| e.1);
                    let bot = &mut rest[..bot_n];
                    bot.sort_unstable_by_key(|e| e.1);
                    for i in 0..bot_n {
                        order.push(top[i]);
                        order.push(bot[i]);
                    }
                }
                if top_n > bot_n {
                    order.push(top[bot_n]);
                }
            } else {
                fresh.sort_unstable_by_key(|e| std::cmp::Reverse(e.1));
                let (mut new, mut old) = (0, fresh.len());
                while new < old && order.len() < max {
                    order.push(fresh[new]);
                    new += 1;
                    if new < old && order.len() < max {
                        old -= 1;
                        order.push(fresh[old]);
                    }
                }
            }
        }
        known.resize(order.len(), None);
        if turns && again.len() < order.len() && !again.is_empty() {
            // One looked at before, one never uploaded, in turns: the pass
            // stops where its bytes or time run out, and either kind gets
            // its share of what it served.
            let n = again.len();
            let (seen, new) = order.split_at(n);
            let (seen_known, new_known) = known.split_at(n);
            let (mut o, mut k) = (Vec::with_capacity(order.len()), Vec::with_capacity(order.len()));
            for i in 0..n.max(new.len()) {
                if i < n {
                    o.push(seen[i]);
                    k.push(seen_known[i]);
                }
                if i < new.len() {
                    o.push(new[i]);
                    k.push(new_known[i]);
                }
            }
            return (o, k);
        }
        (order, known)
    }
}

/// Whether slots never uploaded and slots looked at before are served in
/// turns, never-uploaded ones getting at least half the places
/// (`VICTORY_QUEUE_TURNS=1`; off: those looked at before first, as before).
///
/// Slots looked at before (re-checks of what was uploaded, textures mapped
/// in part) came first, up to the 4,096 a pass takes: with as many of those
/// due, a slot never uploaded waited, and in a long drive the oldest slot due
/// and not uploaded had been written thousands of frames before. After
/// victory-tapin 1dbb8f85 (`VICTORY_QUEUE_TURNS`), whose figure was the oldest
/// due going from 3,936 frames to 0.
fn queue_turns() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_QUEUE_TURNS").is_some_and(|v| v == "1"))
}

impl TextureQueue {
    /// Position of `index` in `self.entries` if it is still the write the pass
    /// was handed.
    fn same_pos(&self, index: u32, write: u64) -> Option<usize> {
        let &pos = self.by_slot.get(&index)?;
        (self.entries[pos as usize].write == write).then_some(pos as usize)
    }

    /// Whether slot `index` is here as `write` and due at `frame`.
    fn due_as(&self, index: u32, write: u64, frame: u64) -> bool {
        self.same_pos(index, write).is_some_and(|pos| self.entries[pos].due <= frame)
    }

    /// The entry of `index` if it is still the write the pass was handed.
    fn same(&mut self, index: u32, write: u64) -> Option<&mut Entry> {
        let pos = self.same_pos(index, write)?;
        Some(&mut self.entries[pos])
    }

    /// Slot `index` is up to date: out of the queue until written again.
    fn done(&mut self, index: u32, write: u64) {
        if self.same_pos(index, write).is_some() {
            self.take_out(index);
        }
    }

    /// Nothing to upload at slot `index` now: looked at again after 1, 2,
    /// 4, ... frames, at most `most`.
    fn later(&mut self, index: u32, write: u64, frame: u64, most: u64) {
        if let Some(e) = self.same(index, write) {
            e.due = frame + (1u64 << e.looks.min(16)).min(most.max(1));
            e.looks = e.looks.saturating_add(1);
        }
    }

    /// The card has no room for the host copy slot `index` needs: it is
    /// not handed out again before frame `due`, or before the card has
    /// room again ([`TextureQueue::room`]). Nothing else of it changes: it
    /// is not a slot "waiting for its memory", and when it is due it has
    /// its old place among the slots never looked at. (It stayed due, so
    /// every pass on a full card looked at the same few hundred slots
    /// again and stopped there, and the slots behind them were never
    /// reached: the ones whose host copy exists and only wants bringing up
    /// to date, and the ones whose memory went, which is what lets host
    /// copies go and makes room.)
    fn hold(&mut self, index: u32, write: u64, due: u64) {
        if let Some(pos) = self.same_pos(index, write) {
            let e = &mut self.entries[pos];
            e.due = e.due.max(due);
            self.held.insert(index, write);
            self.marks.set_held(true);
        }
    }

    /// The card has room again at `frame`: the slots held back for lack of
    /// it are due now, as if they had never been held. Returns how many.
    fn room(&mut self, frame: u64) -> usize {
        if self.held.is_empty() {
            return 0;
        }
        let held = std::mem::take(&mut self.held);
        self.marks.set_held(false);
        let mut back = 0;
        for (index, write) in held {
            if let Some(e) = self.same(index, write) {
                e.due = e.due.min(frame);
                back += 1;
            }
        }
        back
    }

    /// Slot `index` was uploaded with `mapped` bytes of its memory there,
    /// not all of it: looked at again from frame `due`.
    fn partly(&mut self, index: u32, write: u64, due: u64, mapped: u64) {
        if let Some(pos) = self.same_pos(index, write) {
            let e = &mut self.entries[pos];
            e.due = due;
            e.looks = 0;
            e.flags |= FLAG_MAPPED;
            self.mapped.insert(index, mapped.max(1));
        }
    }

    /// Slot `index` was uploaded whole from memory `at` (address, bytes)
    /// with fingerprint `print`: looked at again from frame `due`, for a
    /// title that fills a texture's memory after it wrote the view (the
    /// `looks`-th such look; `uploaded` is the upload's frame).
    #[allow(clippy::too_many_arguments)]
    fn recheck(&mut self, index: u32, write: u64, due: u64, at: (u64, u64), print: u64, looks: u8, uploaded: u64) {
        if let Some(pos) = self.same_pos(index, write) {
            let e = &mut self.entries[pos];
            e.due = due;
            e.looks = 1;
            if e.flags & FLAG_MAPPED != 0 {
                e.flags &= !FLAG_MAPPED;
                self.mapped.remove(&index);
            }
            if print != 0 {
                e.flags |= FLAG_CHECKED;
                self.checked.insert(index, (at.0, at.1, print, looks, uploaded));
            } else if e.flags & FLAG_CHECKED != 0 {
                e.flags &= !FLAG_CHECKED;
                self.checked.remove(&index);
            }
        }
    }

    /// What [`TextureQueue::recheck`] noted of slot `index`, if it is
    /// waiting for such a look.
    fn checked(&self, index: u32) -> Option<(u64, u64, u64, u8, u64)> {
        self.checked.get(&index).copied()
    }

    /// The memory slot `index`'s texture lies in was mapped, unmapped or
    /// written in `frame`: the slot is looked at from frame `due` as one
    /// written now, whatever was known of it (a pass at work on it does
    /// not take it out).
    fn changed(&mut self, index: u32, frame: u64, due: u64) {
        self.writes += 1;
        let write = self.writes;
        self.marks.note_write(write);
        let due = self.entry(index).map_or(due, |e| e.due.min(due));
        self.put(index, Entry { due, written: frame, write, index, looks: 0, flags: 0 });
    }

    /// [`TextureQueue::changed`] of a slot given up as streamed out whose
    /// memory came back: taken first by the next pass that has it due.
    fn changed_soon(&mut self, index: u32, frame: u64, due: u64) {
        self.changed(index, frame, due);
        if let Some(&pos) = self.by_slot.get(&index) {
            self.entries[pos as usize].flags |= FLAG_SOON;
        }
    }

    /// Bytes of slot `index`'s memory that were mapped at its last upload
    /// (0: not uploaded, or all of it was).
    fn mapped(&self, index: u32) -> u64 {
        self.mapped.get(&index).copied().unwrap_or(0)
    }

    /// For the frame line (made with the slots due, by
    /// [`TextureQueue::collect_due_and_census`]): slots in the queue; of them due at `frame`;
    /// waiting for their memory (looked at, never uploaded); uploaded in
    /// part; the frames the oldest due one not uploaded yet has waited
    /// since its write; and the slots uploaded whole that wait for a look
    /// again ([`TextureQueue::recheck`]). (Those were counted as waiting
    /// for their memory, and their writes as the oldest: 19,023 of a
    /// heavy scene's 19,277 "waiting for their memory" were such slots,
    /// in a run where 1,700 looks in all had found
    /// memory not there.)
    fn census(&self, frame: u64) -> [u64; 6] {
        let mut c = [self.entries.len() as u64, 0, 0, 0, 0, 0];
        for e in &self.entries {
            let mapped = e.flags & FLAG_MAPPED != 0;
            let again = e.flags & FLAG_CHECKED != 0;
            if mapped {
                c[3] += 1;
            } else if again {
                c[5] += 1;
            } else if e.looks > 0 {
                c[2] += 1;
            }
            if e.due <= frame {
                c[1] += 1;
                if !again {
                    c[4] = c[4].max(frame.saturating_sub(e.written));
                }
            }
        }
        c
    }

    /// The pass serves slot `index` (as handed out with `write`) in
    /// `frame`: if it was not served before (not uploaded in part, not
    /// waiting for a look again), counted in [`SERVED`]: at its first look,
    /// by the frames it was due and not taken; after looks that found its
    /// memory not there, by the frames since its write.
    fn note_served(&self, index: u32, write: u64, frame: u64) {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(e) = self.entry(index).filter(|e| e.write == write) else {
            return;
        };
        if e.flags & (FLAG_MAPPED | FLAG_CHECKED) != 0 {
            return;
        }
        let (which, frames) = if e.looks == 0 {
            (0, frame.saturating_sub(e.due.max(e.written)))
        } else {
            (3, frame.saturating_sub(e.written))
        };
        SERVED[which].fetch_add(1, Relaxed);
        SERVED[which + 1].fetch_add(frames, Relaxed);
        SERVED[which + 2].fetch_max(frames, Relaxed);
    }
}

/// Deferred [`TextureQueue`] update buffered by [`QueueBatch`] to amortize
/// `WRITE` lock acquisitions across bulk descriptor mirroring loops.
#[derive(Clone, Copy, Debug)]
enum QueueOp {
    Write { index: u32, frame: u64, due: u64, seen: bool },
    /// Conditional removal guarded by the `write` number observed under the
    /// slot's [`Made`] lock so a concurrent newer write is never clobbered.
    RemoveIf { index: u32, write: u64 },
}

impl QueueOp {
    fn index(self) -> u32 {
        match self {
            QueueOp::Write { index, .. } | QueueOp::RemoveIf { index, .. } => index,
        }
    }
}

/// Per-loop buffer of [`TextureQueue`] `WRITE` operations flushed under a
/// single lock acquisition once [`QueueBatch::LIMIT`] ops accumulate or when
/// flushed explicitly (prefer [`QueueFlusher`] so early returns always flush).
#[derive(Default)]
pub(crate) struct QueueBatch {
    ops: Vec<QueueOp>,
    /// 64-bit bloom filter of `1u64 << (index & 63)` for buffered ops: zero
    /// false positives for sequential ranges up to [`Self::LIMIT`].
    seen_bits: u64,
}

impl QueueBatch {
    const LIMIT: usize = 64;

    fn has_slot(&self, index: u32) -> bool {
        let bit = 1u64 << (index & 63);
        self.seen_bits & bit != 0 && self.ops.iter().any(|op| op.index() == index)
    }

    fn push(&mut self, host: &HostHeap, op: QueueOp) {
        self.seen_bits |= 1u64 << (op.index() & 63);
        self.ops.push(op);
        if self.ops.len() >= Self::LIMIT {
            self.flush(host);
        }
    }

    fn apply(&mut self, textures: &mut TextureQueue) {
        self.seen_bits = 0;
        for op in self.ops.drain(..) {
            match op {
                QueueOp::Write { index, frame, due, seen } => {
                    textures.written(index, frame, due, seen);
                }
                QueueOp::RemoveIf { index, write } => {
                    textures.done(index, write);
                }
            }
        }
    }

    pub(crate) fn flush(&mut self, host: &HostHeap) {
        if self.ops.is_empty() {
            return;
        }
        let mut textures = host.queue(super::queue_site::WRITE);
        self.apply(&mut textures);
    }
}

/// Scoped guard pairing a [`QueueBatch`] with its [`HostHeap`], flushing any
/// buffered queue ops automatically on drop.
pub(crate) struct QueueFlusher<'a> {
    host: &'a HostHeap,
    batch: QueueBatch,
}

impl<'a> QueueFlusher<'a> {
    pub(crate) fn new_unpublished(host: &'a mut HostHeap) -> Self {
        QueueFlusher { host, batch: QueueBatch::default() }
    }

    pub(crate) fn mirror(&mut self, index: u32, handle: u64, for_draw: bool) -> Option<View> {
        self.host.mirror_batched(index, handle, for_draw, &mut self.batch)
    }
}

impl Drop for QueueFlusher<'_> {
    fn drop(&mut self) {
        self.batch.flush(self.host);
    }
}

/// Slots of textures picked by index the pass served for the first time,
/// since the last 5-second line: at their first look, with the frames they
/// had been due before the pass took them (in all, and the most); after
/// looks that found their memory not there, with the frames since their
/// write (in all, and the most). ([`TextureQueue::note_served`].)
pub(crate) static SERVED: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// Whether `view` is of a texture the title may fill itself: a texture it
/// placed in memory, or a texture object.
pub(crate) fn is_texture_view(view: &View) -> bool {
    match view {
        View::Placed(false, resource, _) => resource[0] != 1,
        View::Shader(r, _) => crate::resource::buffer_bytes(*r as crate::object::This).is_none(),
        _ => false,
    }
}

/// FirstElement is a 64-bit dword index. Only NumElements can be shortened.
#[derive(Clone, Copy)]
struct RawRange {
    first: u64,
    elements: u32,
}

/// Why a request lost part of its range, for the counters below.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cut {
    /// The start is at a position with no complete dword left.
    Past,
    /// The buffer width or the 32-bit element count shortened the view.
    Length,
    /// The title named less than a dword: one element, as before this guard.
    Short,
    /// The start is not on the 16 bytes a raw view needs.
    Unaligned,
}

fn raw_range(size: u64, offset: u64, len: u64) -> (Option<RawRange>, Option<Cut>) {
    let words = size / 4;
    if !offset.is_multiple_of(16) {
        return (None, Some(Cut::Unaligned));
    }
    let asked = offset / 4;
    if asked >= words {
        return (None, Some(Cut::Past));
    }
    let avail = words - asked;
    // A length under a dword made one element before this guard. The floor is
    // kept because nothing was gathered about why the title would ask for less
    // than a dword; the buffer's end still caps it.
    let want = (len / 4).max(1);
    let elements = want.min(avail).min(u64::from(u32::MAX));
    let cut = if elements < want {
        Some(Cut::Length)
    } else if len < 4 {
        Some(Cut::Short)
    } else {
        None
    };
    (
        Some(RawRange {
            first: asked,
            elements: elements as u32,
        }),
        cut,
    )
}

// Since launch, in Cut order: past the end, shortened, sub-dword, unaligned.
static RAW_SRV_CUTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static RAW_UAV_CUTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

pub(crate) fn raw_view_counts() -> [[u64; 4]; 2] {
    [&RAW_SRV_CUTS, &RAW_UAV_CUTS].map(|cuts| cuts.each_ref().map(|n| n.load(Ordering::Relaxed)))
}

fn raw_view_range(
    buffer: &ID3D12Resource,
    offset: u64,
    len: u64,
    counts: &[AtomicU64; 4],
) -> Option<RawRange> {
    if !raw_view_clamp() {
        return Some(RawRange {
            first: offset / 4,
            elements: (len / 4).clamp(1, u64::from(u32::MAX)) as u32,
        });
    }
    // SAFETY: buffer is a live resource.
    let size = unsafe { buffer.GetDesc() }.Width;
    let (range, cut) = raw_range(size, offset, len);
    if let Some(cut) = cut {
        counts[cut as usize].fetch_add(1, Ordering::Relaxed);
    }
    range
}

/// Buffer views left null because the host would refuse them
/// ([`buffer_view_ok`]), since the start.
pub(crate) static REFUSED_VIEWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether the host device is gone, and why (the first time it is asked
/// after that): for passes that make many views, to name the one that did
/// it.
pub(crate) fn device_removed() -> Option<String> {
    let host = host()?;
    // SAFETY: a plain query.
    let reason = unsafe { host.device.GetDeviceRemovedReason() };
    reason.err().map(|e| e.to_string())
}

/// Writes of title view-heap slots with a placed texture view and with a
/// view of a texture object, since the start (diagnostic counts).
pub(crate) static PLACED_TEXTURE_SLOTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static OBJECT_TEXTURE_SLOTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Bytes per element and typed integer format bits of a buffer view, decoded
/// in a single pass over the view descriptor; `(None, 0)` if not a buffer view.
fn view_stride_and_kind(view: &View) -> (Option<u32>, u32) {
    use victory_shader::emit::{VIEW_INTEGER, VIEW_SIGNED};
    let Some((stride, raw, format)) = view_elements(view) else {
        return (None, 0);
    };
    let bytes = if stride > 0 {
        stride
    } else if raw {
        1
    } else {
        crate::resource::element(format).map_or(0, |(bytes, _)| bytes as u32)
    };
    let kind = if stride == 0 && !raw {
        match format {
            3 | 7 | 12 | 17 | 25 | 30 | 36 | 42 | 50 | 57 | 62 => VIEW_INTEGER,
            4 | 8 | 14 | 18 | 32 | 38 | 43 | 52 | 59 | 64 => VIEW_INTEGER | VIEW_SIGNED,
            _ => 0,
        }
    } else {
        0
    };
    (Some(bytes), kind)
}

/// Packed [`victory_shader::emit::SLOT_STRIDES`] word for `view`.
fn view_stride_word(view: &View) -> u32 {
    let (stride, kind) = view_stride_and_kind(view);
    stride.unwrap_or(0) | kind
}

#[cfg(test)]
fn view_stride(view: &View) -> Option<u32> {
    view_stride_and_kind(view).0
}

#[cfg(test)]
fn view_kind(view: &View) -> u32 {
    view_stride_and_kind(view).1
}

/// A buffer view's structure stride, whether it is raw, and its format;
/// `None` if `view` is not a buffer view.
fn view_elements(view: &View) -> Option<(u32, bool, u32)> {
    const BUFFER: u32 = 1;
    let (words, unordered): (&[u32; 10], bool) = match view {
        View::Shader(_, Some(d)) if d[1] == BUFFER => (d, false),
        View::Unordered(_, _, Some(d)) if d[1] == BUFFER => (d, true),
        View::Placed(unordered, resource, d) if resource[0] == BUFFER => {
            (d[..10].try_into().ok()?, *unordered)
        }
        _ => return None,
    };
    // SAFETY: buffer views' union members.
    Some(unsafe {
        if unordered {
            let d = uav_desc(words);
            let b = d.Anonymous.Buffer;
            (b.StructureByteStride, b.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0, d.Format.0 as u32)
        } else {
            let d = srv_desc(words);
            let b = d.Anonymous.Buffer;
            (b.StructureByteStride, b.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0, d.Format.0 as u32)
        }
    })
}

/// Whether a buffer view that begins `offset` bytes into its host copy begins
/// where no host view can: raw views begin on 16 bytes, others on a multiple
/// of their elements (`stride` of a structured one, which is made raw where it
/// can be, `element` of a typed one). The console's begin on any dword, and
/// the title puts parameter blocks at ring positions: a raw view of 128 bytes
/// at 8 (the colour table bakes'), structured ones of elements that are no
/// divisor of their place (the culling's 456-byte constants). Such a view gets
/// a copy of its own bytes ([`crate::shadow::exact`]). (A typed view of
/// 12-byte elements at a multiple of 16 that is none of 12 is one of them: it
/// was passed over, and stayed null.)
fn off_elements(offset: u64, stride: u32, raw: bool, element: u64) -> bool {
    if raw {
        !offset.is_multiple_of(16)
    } else if stride > 0 {
        !offset.is_multiple_of(16) && !offset.is_multiple_of(u64::from(stride))
    } else {
        element > 0 && !offset.is_multiple_of(element)
    }
}

/// Whether `view` has a raw twin when its host slot is made ([`raw_twins`]):
/// a buffer view or a constant buffer's.
fn twinned(view: &View) -> bool {
    matches!(view, View::Constant(..)) || view_elements(view).is_some()
}

/// Whether views off their copy's elements get a copy of their own bytes. On by
/// default; `VICTORY_VIEW_BYTES=0` leaves them null, as before.
fn view_bytes() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_VIEW_BYTES").is_none_or(|v| v != "0"))
}

/// The copy the buffer view of `[start, start + len)` is made on: `shadow`, the one
/// its buffer has, or one of the view's own bytes ([`off_elements`]).
fn view_home(
    shadow: std::sync::Arc<crate::shadow::Shadow>,
    start: u64,
    len: u64,
    (stride, raw, format): (u32, bool, u32),
    read_only: bool,
) -> std::sync::Arc<crate::shadow::Shadow> {
    let Some(offset) = shadow.offset_in(start).map(|_| shadow.offset(start)) else {
        return shadow;
    };
    if !view_bytes() {
        return shadow;
    }
    let element = crate::resource::element(format).map_or(0, |(bytes, _)| bytes);
    if !off_elements(offset, stride, raw, element) {
        return shadow;
    }
    // Stage 61: keep the single canonical allocation for supported typed SRVs.
    // No overlapping resources or private CPU mirrors. Never admit a UAV here.
    if shadow.fed() && read_only && stage61_byte_span(&shadow, start, len, (stride, raw, format)).is_some()
        && host().is_some_and(|h| crate::byteviews::supported(&h.device))
    {
        return shadow;
    }
    if crate::heapfeed::overlaps(start, len) {
        tracing::error!(start=format_args!("{start:#x}"), len, offset, stride, raw, format, read_only,
            "stage61 unsupported canonical view shape; exact mirror remains forbidden");
    }
    crate::shadow::exact(start, len).unwrap_or(shadow)
}

// Restrict the experiment to the 12-byte typed SRV family and 16-byte
// starts, so both the typed view and its raw twin can address exactly the
// same bytes without a vendor-specific descriptor rewrite. The API itself
// allows 4-byte alignment for this family, but the raw twin requires 16.
fn stage61_span(offset: u64, len: u64, width: u64, (stride, raw, format): (u32, bool, u32)) -> Option<(u64, u32)> {
    if stride != 0 || raw || !matches!(format, 6..=8) || len == 0
        || !offset.is_multiple_of(16) || offset.is_multiple_of(12)
        || !len.is_multiple_of(12) || offset.checked_add(len)? > width
    { return None; }
    Some((offset / 4, u32::try_from(len / 4).ok()?))
}
fn stage61_byte_span(shadow: &crate::shadow::Shadow, start: u64, len: u64, kind: (u32, bool, u32)) -> Option<(u64, u32)> {
    if !shadow.fed() || crate::heapfeed::holding(start, len).is_none() { return None; }
    shadow.offset_in(start)?;
    stage61_span(shadow.offset(start), len, shadow.width(), kind)
}

#[test]
fn stage61_typed_span() {
    // Stage 60 heap base 0x1eb60000, rejected view 0x20334c00.
    let at = 0x20334c00 - 0x1eb60000;
    assert_eq!(stage61_span(at, 624, 174 << 20, (0, false, 6)), Some((at / 4, 156)));
    assert!(stage61_span(at, 624, at + 623, (0, false, 6)).is_none());
    assert!(stage61_span(at + 4, 624, 174 << 20, (0, false, 6)).is_none());
    assert!(stage61_span(at, 623, 174 << 20, (0, false, 6)).is_none());
    assert!(stage61_span(at, 624, 174 << 20, (0, true, 6)).is_none());
    assert!(stage61_span(at, 624, 174 << 20, (12, false, 6)).is_none());
    assert!(stage61_span(at, 624, 174 << 20, (0, false, 2)).is_none());
    assert!(stage61_span(48, 624, 174 << 20, (0, false, 6)).is_none());
    assert!(stage61_span(u64::MAX - 15, 624, u64::MAX, (0, false, 6)).is_none());
}


/// For device-removed reports: what the slots of the title's view heap that
/// the words of user data may name hold now ([`crate::host::indirects`]).
#[cfg(feature = "diagnostics")]
pub(crate) fn describe_slots(words: &[u32]) -> Vec<(usize, u32, String)> {
    super::with_view_heap(|host| {
        crate::host::indirects::slots(words, host.count, 6)
            .into_iter()
            .take(24)
            .map(|(word, slot)| (word, slot, host.describe_slot(slot).unwrap_or_default()))
            .collect()
    })
    .unwrap_or_default()
}

/// For `crate::book`: the bytes of up to `n` descriptors of the view heap from
/// slot `at` on (from the first twin on, where `at` lies before it and past
/// the others), as the card's heap has them: the first slot, the bytes, and
/// the slot behind the last one worth reading.
#[cfg(feature = "diagnostics")]
pub(crate) fn shown_bytes(at: u32, n: u32) -> Option<(u32, Vec<u8>, u32)> {
    super::with_view_heap(|host| {
        let own = host.count + host.dynamic;
        let end = if host.raw == 0 { own } else { host.raw + own };
        let at = if at >= own && at < host.raw { host.raw } else { at };
        let stop = if at < own { own } else { end };
        let n = n.min(stop.saturating_sub(at));
        if n == 0 || host.step != 32 {
            return None;
        }
        let mut bytes = vec![0u8; n as usize * 32];
        crate::host::read_into(host.cpu(at).ptr as *const u8, &mut bytes).then_some((at, bytes, end))
    })?
}

/// For `crate::book`: what our books say of a slot of the view heap.
#[cfg(feature = "diagnostics")]
pub(crate) fn slot_story(slot: u32) -> String {
    use std::sync::atomic::Ordering::Relaxed;
    use windows::core::Interface;
    super::with_view_heap(|host| {
        let (index, twin) = if host.raw != 0 && slot >= host.raw { (slot - host.raw, true) } else { (slot, false) };
        let mut text = if index < host.count {
            format!("title slot {index}, made from {}", host.describe_slot(index).unwrap_or_default())
        } else {
            let taken = host.next.lock().unwrap_or_else(|e| e.into_inner()).1.get((index - host.count) as usize);
            format!("dynamic slot {} (taken {taken:?})", index - host.count)
        };
        if twin {
            let made = host.twins.get(index as usize).map(|t| t.load(Relaxed));
            text.push_str(&format!(", its raw twin (made {made:?})"));
        }
        if let Some(at) = host.written.get(slot as usize) {
            text.push_str(&format!(", written last at {:.1} s", f64::from(at.load(Relaxed)) / 1e3));
        }
        let before = BEFORE.lock().unwrap_or_else(|e| e.into_inner()).get(&index).copied();
        if let Some((was, at, (started, finished), by)) = before {
            let what = match view_at(was as u32, (was >> 32) as u32) {
                _ if was == 0 => "nothing (or the neutral texture)".into(),
                None => "a view that is gone".into(),
                Some(view) => format!("{view:?}").chars().take(160).collect::<String>(),
            };
            text.push_str(&format!(
                ", changed ({by}) at {:.3} s with submissions {started} begun and {finished} finished, showed before: {what}",
                at as f64 / 1e3
            ));
        }
        let kept = host.kept_in(index);
        match kept {
            None => text.push_str(", holds nothing"),
            Some(resource) => {
                // SAFETY: a resource the slot holds.
                let d = unsafe { resource.GetDesc() };
                let gpu = if d.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
                    // SAFETY: as above.
                    unsafe { resource.GetGPUVirtualAddress() }
                } else {
                    0
                };
                text.push_str(&format!(
                    ", holds {:#x}: dimension {} {}x{}x{} levels {} f{} at {gpu:#x}, {} references",
                    resource.as_raw() as usize,
                    d.Dimension.0,
                    d.Width,
                    d.Height,
                    d.DepthOrArraySize,
                    d.MipLevels,
                    d.Format.0,
                    crate::host::references(&resource)
                ));
            }
        }
        text
    })
    .unwrap_or_default()
}

/// Host heaps' GPU ranges (start, bytes, bytes per slot, sampler), for
/// device-removed reports: a shader indexing a heap past its end faults.
static GPU_RANGES: Mutex<Vec<(u64, u64, u64, bool)>> = Mutex::new(Vec::new());

/// For device-removed reports: where host GPU address `va` lies against
/// the host descriptor heaps.
pub(crate) fn near_heaps(va: u64) -> String {
    let ranges = GPU_RANGES.lock().unwrap_or_else(|e| e.into_inner());
    let mut text = String::new();
    for &(start, bytes, step, sampler) in ranges.iter() {
        let kind = if sampler { "sampler" } else { "view" };
        let place = if va < start {
            format!("{:#x} below", start - va)
        } else if va < start + bytes {
            format!("inside, slot {}", (va - start) / step)
        } else {
            format!("{:#x} past its end (slot {})", va - start - bytes, (va - start) / step)
        };
        text.push_str(&format!("; {kind} heap {start:#x}+{bytes:#x}: {place}"));
    }
    text
}

/// The host's limit for shader-visible view heaps on resource binding
/// tiers 1 and 2; tier 3 hardware may take more.
const PORTABLE_VIEWS: u32 = 1_000_000;

/// The size of every host view heap on a host that takes more than
/// [`PORTABLE_VIEWS`] (AMD): the title's heap (a little over 1,000,000
/// views in the retail game) plus [`DYNAMIC`] fits with room to spare, and
/// the last slot is the null slot every view index at or past it reads.
const UNCAPPED_VIEWS: u32 = 1 << 21;

/// Where the raw twins of the title's slots start in a heap that has them
/// ([`raw_twins`]): past every slot a title's heap and the dynamic ones take.
const RAW_TWINS: u32 = 1 << 21;

/// Whether view heaps keep a raw twin of every buffer view of the title's
/// slots, which shaders read that pick buffers by an index they compute
/// (`victory_shader::emit::raw_views` says why; `VICTORY_RAW_VIEWS=0`: they
/// read the title's slots themselves, as before). Needs a host that takes
/// heaps of 2^22 views.
fn raw_twins() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RAW_VIEWS").is_none_or(|v| v != "0"))
}

/// Picks, once, the null slot at the end of every host view heap and tells
/// the translator now (`set_view_heap_limit`) instead of when the title's
/// heap is made: a shader keeps the limit it was translated with, and the
/// title makes 25 pipelines (their shaders translated at once) before it
/// makes its view heap. Called before a shader is translated and before a
/// view heap is made.
///
/// Every host clamps. A host that caps view heaps at [`PORTABLE_VIEWS`]
/// (NVIDIA) hung on a view index past the heap; one that does not (AMD
/// RDNA3, RX 7900 XT) took a page fault and removed the device on entering
/// the world: a compute program read view slot 16,777,088 (0xffff80) of a
/// heap of 1,507,328, past its end. Unclamped, that index is undefined on
/// any host.
pub(crate) fn probe_view_limit() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let Some(host) = host() else { return };
        let fits = |count: u32| {
            // SAFETY: plain heap creation; the heap is released at once.
            let made: windows::core::Result<ID3D12DescriptorHeap> = unsafe {
                host.device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: count,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
            };
            made.is_ok()
        };
        let twins = raw_twins() && fits(2 * RAW_TWINS);
        if twins {
            victory_shader::emit::set_raw_views(RAW_TWINS);
        }
        // (The twins lie past the null slot.)
        let views = if twins {
            RAW_TWINS
        } else if fits(UNCAPPED_VIEWS) {
            UNCAPPED_VIEWS
        } else {
            PORTABLE_VIEWS
        };
        tracing::info!(
            views,
            raw_twins = twins,
            "host view heaps hold {views} views; view indices are clamped to the null slot at the end from the first shader on"
        );
        victory_shader::emit::set_view_heap_limit(views - 1);
    });
}

/// Slots past the title's in a view heap, for tables a draw needs made
/// afresh (constant buffers copied per draw). A list holds the slots it
/// took until it is reset (its submissions have run) or released.
/// 2^16 ran out in the world ("no free dynamic descriptor slots", run 11;
/// upstream PR #336 takes 2^18). On a host heap capped at 1,000,000 views
/// (NVIDIA) these come out of the title's slots, whose highest seen is
/// about 720,000: 2^17 left 868,000 of them, and ran out in the first scene
/// heavy scene (a frame asks for up to 16,000 tables while the frame before
/// still holds its own; a draw refused its table read slots never made
/// for it, and the card stopped within frames). 2^18 leaves 737,000; a
/// table past them is made afresh in these slots like any other.
pub(crate) const DYNAMIC: u32 = 1 << 18;

/// [`DYNAMIC`] for a heap of `count` title slots whose null slot is `null`
/// (0: none): up to four times as many where the host heap has the room (a
/// host that takes more than [`PORTABLE_VIEWS`]; `VICTORY_DYNAMIC_SLOTS`
/// sets the most). 2^18 ran out in the title's bigger places (session
/// play-1125-0127: 27,000 to 35,000 tables a frame, up to 3,285 of them
/// refused, with 2,639 indirect draws and dispatches).
fn dynamic_slots(count: u32, null: u32) -> u32 {
    static MOST: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let most = *MOST.get_or_init(|| {
        std::env::var("VICTORY_DYNAMIC_SLOTS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(DYNAMIC << 2)
    });
    if null < PORTABLE_VIEWS {
        return capped_dynamic(null);
    }
    null.saturating_sub(count).min(most).max(DYNAMIC)
}

/// [`dynamic_slots`] on a host heap capped at [`PORTABLE_VIEWS`] (NVIDIA): 393,216
/// (`VICTORY_DYNAMIC_SLOTS` in its place, at least [`DYNAMIC`], at most half the heap),
/// leaving the title 606,783 slots. [`DYNAMIC`] ran out in play on a 12 GB RTX card
/// ("no free dynamic descriptor slots", sessions of 2026-11-30, minutes before missing and
/// black ground patches were seen); VIctory-NVIDIA d7c2d8a7 (trustno1-coder) measured up to
/// 1,900 draws dropped in five seconds with 262,144 and none with 393,216 on a recorded walk,
/// no title slot past 475,711 asked for.
fn capped_dynamic(null: u32) -> u32 {
    static ASKED: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    let asked = *ASKED.get_or_init(|| std::env::var("VICTORY_DYNAMIC_SLOTS").ok().and_then(|v| v.trim().parse().ok()));
    (asked.unwrap_or(DYNAMIC + (DYNAMIC >> 1)).clamp(DYNAMIC, (null / 2).max(DYNAMIC)) & !1).min(null)
}

fn constant_host_and_holds() -> Option<(&'static crate::host::Host, bool)> {
    static HOLDS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let holds = *HOLDS.get_or_init(|| std::env::var_os("VICTORY_SLOT_HOLDS").is_none_or(|v| v != "0"));
    Some((host()?, holds))
}

/// `VICTORY_VIEW_SPLIT_ADAPTIVE=1` (off): on a host view heap capped below
/// the title's heap, the line between the title's slots and the per-draw
/// tables' follows the title. When the title writes a slot past its share
/// (the heap sync finds a written record there, or a view is made there),
/// every dynamic slot up to that slot and [`view_split_margin`] beyond it is
/// held back for the title: free ones at once, in the allocator's own
/// bitmap (so a table is never given one again, and finding a table's slots
/// costs what it did), and those a table holds when it gives them back
/// ([`HostHeap::release_many`]); until then the title's slot is not mirrored
/// (no table and no title view ever share a slot), and it is mirrored from
/// the view's record as the slot comes free. The line only rises in a run.
/// Off: the line stays where the heap was made (`VICTORY_DYNAMIC_SLOTS`), as
/// before. Read once.
fn view_split_adaptive() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_VIEW_SPLIT_ADAPTIVE").is_some_and(|v| v == "1"))
}

/// Slots held back past the title's high mark ([`view_split_adaptive`]):
/// `VICTORY_VIEW_SPLIT_MARGIN`, 16,384 by default (8 pages of records), so
/// that the title's next slots are rarely ones a table holds.
fn view_split_margin() -> u32 {
    static MARGIN: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MARGIN.get_or_init(|| std::env::var("VICTORY_VIEW_SPLIT_MARGIN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1 << 14))
}

/// `VICTORY_DYNAMIC_WAIT_COUNT=1` (off): how long the recording threads wait
/// for the dynamic slots' lock ([`HostHeap::dynamic`], one take a table), as
/// a release-build line: before the slots are handed out in runs per thread
/// (VIctory-SandBar d0132b24's `VICTORY_DYNAMIC_CHUNK`: 21-26 ms of waits a
/// frame there with the camera turning), whether we wait there at all. A free
/// lock is taken without a clock read. Read once.
fn dynamic_wait_count() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DYNAMIC_WAIT_COUNT").is_some_and(|v| v == "1"))
}

/// Since the last frame-rate line ([`dynamic_wait_count`]): tables asked for,
/// those that waited for the lock, and the nanoseconds waited.
pub(crate) static DYNAMIC_WAITS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Since the start: rises of the line, dynamic slots given to the title (at
/// once, and when a table gave them back), title views not mirrored while a
/// table held their slot, and those mirrored when it came free
/// ([`view_split_adaptive`]).
pub(crate) static SPLIT_STATS: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// The title's side of an adaptive split ([`view_split_adaptive`]).
struct Split {
    /// The highest title slot seen past the share.
    high: std::sync::atomic::AtomicU32,
    /// Per dynamic slot: held back for the title while a table still holds it.
    deferred: Vec<std::sync::atomic::AtomicBool>,
    /// How many of those there are.
    outstanding: std::sync::atomic::AtomicU32,
    /// Title views not mirrored for that, by title slot: their records.
    handles: Mutex<std::collections::HashMap<u32, u64>>,
}

impl Split {
    fn new(dynamic: u32) -> Split {
        Split {
            high: std::sync::atomic::AtomicU32::new(0),
            deferred: (0..dynamic).map(|_| std::sync::atomic::AtomicBool::new(false)).collect(),
            outstanding: std::sync::atomic::AtomicU32::new(0),
            handles: Mutex::default(),
        }
    }

    /// Raises the line to `new_floor` dynamic slots (from `floor`), with the
    /// allocator's bitmap `slots` held: free ones are taken for the title
    /// (their number is returned), held ones are marked to be kept when given
    /// back.
    fn hold_back(&self, slots: &mut DynamicSlots, floor: usize, new_floor: usize) -> u32 {
        use std::sync::atomic::Ordering::Relaxed;
        let mut taken = 0;
        for i in floor..new_floor.min(slots.len) {
            if slots.taken(i) {
                if !self.deferred[i].swap(true, std::sync::atomic::Ordering::AcqRel) {
                    self.outstanding.fetch_add(1, Relaxed);
                }
            } else {
                slots.take_range(i, 1);
                taken += 1;
            }
        }
        taken
    }

    /// A title view at title slot `index` (dynamic slot `i`): under the
    /// handles' lock, whether its host slot is held back for the title while
    /// a table holds it; if so its record `handle` is kept, to be mirrored
    /// when the slot comes free. The flag is read with the lock held, and
    /// the slot's giving back clears it before it takes the lock
    /// ([`Split::take_handles`]): a kept handle is always found.
    fn defer(&self, i: usize, index: u32, handle: u64) -> bool {
        let mut held = self.handles.lock().unwrap_or_else(|e| e.into_inner());
        if self.deferred.get(i).is_some_and(|d| d.load(std::sync::atomic::Ordering::Acquire)) {
            held.insert(index, handle);
            return true;
        }
        false
    }

    /// The kept records of the title slots `base + i` for the dynamic slots
    /// `released` (just kept for the title by [`Split::keep_released`]).
    fn take_handles(&self, base: u32, released: &[usize]) -> Vec<(u32, u64)> {
        let mut held = self.handles.lock().unwrap_or_else(|e| e.into_inner());
        released.iter().filter_map(|&i| held.remove(&(base + i as u32)).map(|h| (base + i as u32, h))).collect()
    }

    /// Of the dynamic slots `[start, end)` just given back to `slots`, those
    /// held back for the title stay taken and are listed in `out` (dynamic
    /// indices); how many of them were.
    fn keep_released(&self, slots: &mut DynamicSlots, start: usize, end: usize, out: &mut Vec<usize>) -> u32 {
        use std::sync::atomic::Ordering::Relaxed;
        if self.outstanding.load(Relaxed) == 0 {
            return 0;
        }
        let mut kept = 0;
        for i in start..end.min(self.deferred.len()) {
            if self.deferred[i].swap(false, std::sync::atomic::Ordering::AcqRel) {
                self.outstanding.fetch_sub(1, Relaxed);
                slots.take_range(i, 1);
                out.push(i);
                kept += 1;
            }
        }
        kept
    }
}

struct DynamicSlots {
    words: Vec<u64>,
    len: usize,
}

impl DynamicSlots {
    /// Whether dynamic slot `index` is taken (past the end: taken).
    fn taken(&self, index: usize) -> bool {
        index >= self.len || (self.words[index >> 6] & (1u64 << (index & 63))) != 0
    }

    fn new(len: usize) -> Self {
        let mut words = vec![0u64; len.div_ceil(64)];
        let tail = len & 63;
        if tail != 0
            && let Some(last) = words.last_mut()
        {
            *last = !((1u64 << tail) - 1);
        }
        Self { words, len }
    }

    #[cfg(any(test, feature = "diagnostics"))]
    fn get(&self, index: usize) -> Option<bool> {
        (index < self.len).then(|| (self.words[index >> 6] & (1u64 << (index & 63))) != 0)
    }

    fn take_range(&mut self, start: usize, n: usize) {
        let end = start + n;
        debug_assert!(end <= self.len);
        if n == 0 {
            return;
        }
        let first = start >> 6;
        let last = (end - 1) >> 6;
        let first_mask = !0u64 << (start & 63);
        let last_mask = !0u64 >> ((64 - (end & 63)) & 63);
        if first == last {
            self.words[first] |= first_mask & last_mask;
        } else {
            self.words[first] |= first_mask;
            self.words[first + 1..last].fill(u64::MAX);
            self.words[last] |= last_mask;
        }
    }

    fn release_range(&mut self, start: usize, end: usize) -> u32 {
        let end = end.min(self.len);
        if start >= end {
            return 0;
        }
        let first = start >> 6;
        let last = (end - 1) >> 6;
        let first_mask = !0u64 << (start & 63);
        let last_mask = !0u64 >> ((64 - (end & 63)) & 63);
        if first == last {
            let mask = first_mask & last_mask;
            let cleared = (self.words[first] & mask).count_ones();
            self.words[first] &= !mask;
            return cleared;
        }
        let mut cleared = (self.words[first] & first_mask).count_ones();
        self.words[first] &= !first_mask;
        for word in &mut self.words[first + 1..last] {
            cleared += word.count_ones();
            *word = 0;
        }
        cleared += (self.words[last] & last_mask).count_ones();
        self.words[last] &= !last_mask;
        cleared
    }

    fn find_free_run(&self, cursor: usize, n: usize) -> Option<usize> {
        if n == 0 || n > self.len || cursor > self.len {
            return None;
        }
        if n == 1 {
            if cursor < self.len && (self.words[cursor >> 6] & (1u64 << (cursor & 63))) == 0 {
                return Some(cursor);
            }
            return self
                .find_one_in(cursor, self.len)
                .or_else(|| self.find_one_in(0, cursor));
        }
        if n < 64 && cursor <= self.len - n {
            let first = cursor >> 6;
            let bit = cursor & 63;
            let low = 64 - bit;
            if n <= low {
                let mask = ((1u64 << n) - 1) << bit;
                if (self.words[first] & mask) == 0 {
                    return Some(cursor);
                }
            } else {
                let hi_mask = (1u64 << (n - low)) - 1;
                if ((self.words[first] >> bit) | (self.words[first + 1] & hi_mask)) == 0 {
                    return Some(cursor);
                }
            }
        }
        self.find_run_in(cursor, self.len, n).or_else(|| {
            let second_end = cursor.saturating_add(n - 1).min(self.len);
            self.find_run_in(0, second_end, n)
        })
    }

    fn find_one_in(&self, start: usize, end: usize) -> Option<usize> {
        if start >= end {
            return None;
        }
        let first = start >> 6;
        let masked = self.words[first] | ((1u64 << (start & 63)) - 1);
        if masked != u64::MAX {
            let pos = (first << 6) + (!masked).trailing_zeros() as usize;
            return (pos < end).then_some(pos);
        }
        let end_word = end.div_ceil(64);
        for (offset, &word) in self.words[first + 1..end_word].iter().enumerate() {
            if word != u64::MAX {
                let pos = ((first + 1 + offset) << 6) + (!word).trailing_zeros() as usize;
                return (pos < end).then_some(pos);
            }
        }
        None
    }

    fn find_run_in(&self, start: usize, end: usize, n: usize) -> Option<usize> {
        if end.saturating_sub(start) < n {
            return None;
        }
        let first = start >> 6;
        let last = (end - 1) >> 6;
        let start_mask = (1u64 << (start & 63)) - 1;
        let end_rem = end & 63;
        let end_mask = if end_rem == 0 {
            0
        } else {
            !((1u64 << end_rem) - 1)
        };

        if n < 64 {
            let k = n.ilog2();
            let rem = n - (1usize << k);
            match k {
                1 => self.scan_short_range::<1>(first, last, start_mask, end_mask, n, rem),
                2 => self.scan_short_range::<2>(first, last, start_mask, end_mask, n, rem),
                3 => self.scan_short_range::<3>(first, last, start_mask, end_mask, n, rem),
                4 => self.scan_short_range::<4>(first, last, start_mask, end_mask, n, rem),
                _ => self.scan_short_range::<5>(first, last, start_mask, end_mask, n, rem),
            }
        } else {
            let mut run_start = 0usize;
            let mut run_len = 0usize;
            self.scan_words(first, last, start_mask, end_mask, |word_idx, word| {
                if word == u64::MAX {
                    run_len = 0;
                    return None;
                }
                let base = word_idx << 6;
                if word == 0 {
                    if run_len == 0 {
                        run_start = base;
                    }
                    run_len += 64;
                    return (run_len >= n).then_some(run_start);
                }
                if run_len != 0 && run_len + (word.trailing_zeros() as usize) >= n {
                    return Some(run_start);
                }
                let high_zeros = word.leading_zeros() as usize;
                run_len = high_zeros;
                run_start = base + (64 - high_zeros);
                None
            })
        }
    }

    #[inline(always)]
    fn scan_words(
        &self,
        first: usize,
        last: usize,
        start_mask: u64,
        end_mask: u64,
        mut f: impl FnMut(usize, u64) -> Option<usize>,
    ) -> Option<usize> {
        if first == last {
            return f(first, self.words[first] | start_mask | end_mask);
        }
        if let Some(found) = f(first, self.words[first] | start_mask) {
            return Some(found);
        }
        for (offset, &word) in self.words[first + 1..last].iter().enumerate() {
            if let Some(found) = f(first + 1 + offset, word) {
                return Some(found);
            }
        }
        f(last, self.words[last] | end_mask)
    }

    #[inline(always)]
    fn runs_of_ones<const K: u32>(mut free: u64, rem: usize) -> u64 {
        if K >= 1 {
            free &= free >> 1;
        }
        if K >= 2 {
            free &= free >> 2;
        }
        if K >= 3 {
            free &= free >> 4;
        }
        if K >= 4 {
            free &= free >> 8;
        }
        if K >= 5 {
            free &= free >> 16;
        }
        free & (free >> rem)
    }

    fn scan_short_range<const K: u32>(
        &self,
        first: usize,
        last: usize,
        start_mask: u64,
        end_mask: u64,
        n: usize,
        rem: usize,
    ) -> Option<usize> {
        let mut run_start = 0usize;
        let mut run_len = 0usize;
        self.scan_words(first, last, start_mask, end_mask, |word_idx, word| {
            if word == u64::MAX {
                run_len = 0;
                return None;
            }
            let base = word_idx << 6;
            if word == 0 {
                if run_len == 0 {
                    run_start = base;
                }
                return Some(run_start);
            }
            if run_len != 0 && run_len + (word.trailing_zeros() as usize) >= n {
                return Some(run_start);
            }
            let fits = Self::runs_of_ones::<K>(!word, rem);
            if fits != 0 {
                return Some(base + fits.trailing_zeros() as usize);
            }
            let high_zeros = word.leading_zeros() as usize;
            run_len = high_zeros;
            run_start = base + (64 - high_zeros);
            None
        })
    }
}

impl HostHeap {
    pub(crate) fn new(sampler: bool, count: u32) -> Option<Self> {
        let host = host()?;
        let kind = if sampler {
            D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER
        } else {
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV
        };
        let make = |count: u32| -> windows::core::Result<ID3D12DescriptorHeap> {
            // SAFETY: plain heap creation.
            unsafe {
                host.device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: kind,
                        NumDescriptors: count,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
            }
        };
        // A view heap ends at the null slot shaders clamp view indices to
        // (`probe_view_limit`), whatever the title's own count: the title's
        // slots, then the dynamic ones, then null up to and with that slot.
        if !sampler {
            probe_view_limit();
        }
        let null = if sampler {
            0
        } else {
            victory_shader::emit::view_heap_limit()
        };
        let raw = if sampler { 0 } else { victory_shader::emit::raw_views() };
        let extra = if sampler { 0 } else { dynamic_slots(count, null) };
        let (heap, count, size) = if null == 0 {
            match make(count + extra) {
                Ok(heap) => (heap, count, count + extra),
                Err(e) => {
                    tracing::warn!(error = %e, count, sampler, "no host descriptor heap");
                    return None;
                }
            }
        } else {
            let size = if raw == 0 { null + 1 } else { 2 * raw };
            let fitted = if count + extra <= null {
                count
            } else {
                // shortcut: descriptors past the host's limit are left out; a title that reaches
                // them needs remapping. They read the null slot instead.
                tracing::warn!(count, "host view heap capped at {size}; views past it read a null slot");
                null - extra
            };
            match make(size) {
                Ok(heap) => (heap, fitted, size),
                Err(e) => {
                    tracing::warn!(error = %e, count, size, "no host view heap");
                    return None;
                }
            }
        };
        // SAFETY: a live heap.
        let (cpu, step) = unsafe {
            (
                heap.GetCPUDescriptorHandleForHeapStart().ptr,
                host.device.GetDescriptorHandleIncrementSize(kind),
            )
        };
        tracing::debug!(count, sampler, "host descriptor heap");
        // SAFETY: a live shader-visible heap.
        let gpu = unsafe { heap.GetGPUDescriptorHandleForHeapStart().ptr };
        GPU_RANGES.lock().unwrap_or_else(|e| e.into_inner()).push((
            gpu,
            u64::from(size) * u64::from(step),
            u64::from(step),
            sampler,
        ));
        let strides = (!sampler)
            .then(|| {
                use victory_shader::emit::{SLOT_STRIDES_COUNT, SLOT_VIEW_ADDRESSES_OFFSET};
                // The strides, and the views' title addresses after them unless
                // `VICTORY_HEAP_VIEW_ADDRESSES=0` (the strides alone, as before).
                let addresses = victory_shader::emit::heap_view_addresses();
                let bytes = if addresses {
                    u64::from(SLOT_VIEW_ADDRESSES_OFFSET) + u64::from(SLOT_STRIDES_COUNT) * 8
                } else {
                    u64::from(SLOT_STRIDES_COUNT) * 4
                };
                if addresses {
                    // What the address table adds to the strides alone (0.8.3 made it default with
                    // no switch in the notes), in memory the CPU maps.
                    let extra = bytes - u64::from(SLOT_STRIDES_COUNT) * 4;
                    tracing::info!(
                        "the view heap's table of title addresses by slot: {:.1} MiB of shared memory beside the strides' {:.1} MiB (VICTORY_HEAP_VIEW_ADDRESSES=0 keeps the strides alone)",
                        extra as f64 / f64::from(1u32 << 20),
                        (u64::from(SLOT_STRIDES_COUNT) * 4) as f64 / f64::from(1u32 << 20)
                    );
                }
                let (buffer, data) = host.upload_buffer(bytes)?;
                if addresses && !data.cast::<AtomicU64>().is_aligned() {
                    return None;
                }
                // SAFETY: the buffer's whole mapping; a live buffer.
                let gpu = unsafe {
                    std::ptr::write_bytes(data, 0, bytes as usize);
                    buffer.GetGPUVirtualAddress()
                };
                crate::host::name(&buffer, || {
                    "strides and title addresses by view heap slot".to_owned()
                });
                Some((buffer, gpu, data as usize))
            })
            .flatten();
        // With an adaptive split the title's slots may reach into the
        // dynamic ones: the per-slot books cover both.
        let adaptive = !sampler && null != 0 && view_split_adaptive() && extra > 0;
        let room = if adaptive { count + extra } else { count };
        let marks = std::sync::Arc::new(QueueMarks::new(if sampler { 0 } else { room as usize }));
        let h = HostHeap {
            id: NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            buffer_sweep: Mutex::default(),
            buffer_frame: std::sync::atomic::AtomicU64::new(u64::MAX),
            heap,
            cpu,
            step,
            count,
            dynamic: extra,
            sampler,
            raw,
            twins: (0..if raw == 0 { 0 } else { count + extra }).map(|_| std::sync::atomic::AtomicBool::new(false)).collect(),
            #[cfg(feature = "diagnostics")]
            written: (0..if sampler || !crate::book::on() { 0 } else { size })
                .map(|_| std::sync::atomic::AtomicU32::new(0))
                .collect(),
            made: Made::new(room as usize),
            quick: (0..room).map(|_| std::sync::atomic::AtomicU64::new(0)).collect(),
            copied: Mutex::new(Vec::new()),
            waiting: Mutex::default(),
            away: Mutex::default(),
            gone_slots: Mutex::default(),
            kept: (0..count + extra).map(|_| Mutex::new(None)).collect(),
            next: Mutex::new((0, DynamicSlots::new(extra as usize))),
            split: adaptive.then(|| Split::new(extra)),
            mirrored: std::sync::atomic::AtomicU32::new(count),
            free: std::sync::atomic::AtomicU32::new(extra),
            too_long: std::sync::atomic::AtomicU32::new(u32::MAX),
            strides,
            buffers: Slots::new(room as usize),
            changed: Slots::new(room as usize),
            textures: Mutex::new(TextureQueue::with_marks(marks.clone())),
            handed: Mutex::default(),
            marks,
            due_hints: [const { std::sync::atomic::AtomicUsize::new(0) }; 3],
            tabled: (0..if sampler { 0 } else { room })
                .map(|_| std::sync::atomic::AtomicU32::new(0))
                .collect(),
            placed: {
                let spans = std::sync::Arc::<Mutex<Spans>>::default();
                if !sampler {
                    PLACED_SPANS
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(std::sync::Arc::downgrade(&spans));
                }
                spans
            },
            spanned: Slots::new((count + extra) as usize),
        };
        // A slot never written is undefined: shaders reading one (a slot
        // the title wrote in a way we do not know, or a table entry no
        // used-resource entry names) read a wild address. Every slot starts
        // null instead.
        let started = std::time::Instant::now();
        if let Err(e) = h.fill_null(kind, size) {
            tracing::warn!(error = %e, "host descriptor heap not made null");
        }
        tracing::debug!(ms = started.elapsed().as_millis(), "host descriptor heap made null");
        Some(h)
    }

    /// Makes the first `total` slots null: one null slot in a CPU-side heap,
    /// doubled by copies to a block, the block copied over the heap.
    fn fill_null(&self, kind: D3D12_DESCRIPTOR_HEAP_TYPE, total: u32) -> windows::core::Result<()> {
        const BLOCK: u32 = 1 << 16;
        let Some(host) = host() else { return Ok(()) };
        // SAFETY: plain heap creation and copies inside live heaps.
        unsafe {
            let block: ID3D12DescriptorHeap =
                host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: BLOCK,
                    ..Default::default()
                })?;
            let start = block.GetCPUDescriptorHandleForHeapStart();
            let at = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: start.ptr + (i * self.step) as usize,
            };
            // (The twins are null buffer views.)
            let ends = if self.raw == 0 { [total, total] } else { [self.raw.min(total), total] };
            let mut done = 0;
            for (twin, end) in ends.into_iter().enumerate() {
                if done == end {
                    continue;
                }
                if self.sampler {
                    null_sampler(start);
                } else if twin == 1 {
                    null_buffer_view(start);
                } else {
                    null_view(start);
                }
                let mut filled = 1;
                while filled < BLOCK {
                    let n = filled.min(BLOCK - filled);
                    host.device.CopyDescriptorsSimple(n, at(filled), start, kind);
                    filled += n;
                }
                while done < end {
                    let n = BLOCK.min(end - done);
                    host.device.CopyDescriptorsSimple(n, self.cpu(done), start, kind);
                    done += n;
                }
            }
        }
        Ok(())
    }

    /// A plain point sampler at slot `index`, for sampler slots without a
    /// view.
    fn null_sampler(&self, index: u32) {
        null_sampler(self.at(index));
        self.put(index);
    }
}

/// A plain point sampler at `at`.
fn null_sampler(at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Some(host) = host() else { return };
    let desc = D3D12_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        MaxAnisotropy: 1,
        ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
        ..Default::default()
    };
    // SAFETY: a slot of a sampler heap of ours.
    unsafe { host.device.CreateSampler(&desc, at) };
}

/// The queue of textures picked by index, locked by place `site`
/// (`super::queue_site`): for the places that hold it for many slots at a
/// time, how long it was held is counted when it is let go.
struct QueueGuard<'a> {
    queue: std::sync::MutexGuard<'a, TextureQueue>,
    held: Option<(usize, std::time::Instant)>,
}

impl std::ops::Deref for QueueGuard<'_> {
    type Target = TextureQueue;
    fn deref(&self) -> &TextureQueue {
        &self.queue
    }
}

impl std::ops::DerefMut for QueueGuard<'_> {
    fn deref_mut(&mut self) -> &mut TextureQueue {
        &mut self.queue
    }
}

impl Drop for QueueGuard<'_> {
    fn drop(&mut self) {
        if let Some((site, since)) = self.held {
            super::QUEUE_LOCK[2][site].fetch_add(since.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

impl HostHeap {
    /// The queue of textures picked by index, locked by place `site`
    /// (`super::queue_site`); the lock taken, a wait for it, and how long
    /// the places that hold it for many slots held it are counted
    /// (`super::LOCK_WAITS`, `super::QUEUE_LOCK`).
    fn queue(&self, site: usize) -> QueueGuard<'_> {
        use super::queue_site::{DUE, MADE_DUE, STALE};
        use std::sync::atomic::Ordering::Relaxed;
        let queue = match self.textures.try_lock() {
            Ok(queue) => queue,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                let started = std::time::Instant::now();
                let queue = self.textures.lock().unwrap_or_else(|e| e.into_inner());
                super::QUEUE_LOCK[1][site].fetch_add(super::waited(0, started), Relaxed);
                queue
            }
        };
        super::QUEUE_LOCK[0][site].fetch_add(1, Relaxed);
        let held = matches!(site, DUE | MADE_DUE | STALE).then(|| (site, std::time::Instant::now()));
        QueueGuard { queue, held }
    }

    /// Whether the queue holds title slot `index`, by its marks
    /// ([`QueueMarks`]), without its lock; `None`: ask the queue (the marks
    /// are not used, or do not reach the slot).
    fn queued(&self, index: u32) -> Option<bool> {
        if !queue_marks() {
            return None;
        }
        self.marks.get(index).map(|write| write != 0)
    }

    /// `n` consecutive free dynamic slots (view heaps only), taken until
    /// [`HostHeap::release`]: the first's index.
    pub(crate) fn dynamic(&self, n: u32) -> Option<u32> {
        if self.sampler || n == 0 || n > self.dynamic {
            return None;
        }
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::DynamicAsked, 1);
        let mut guard = if dynamic_wait_count() { self.next_counted() } else { self.next.lock().unwrap_or_else(|e| e.into_inner()) };
        let (next, taken) = &mut *guard;
        let free = self.free.load(std::sync::atomic::Ordering::Relaxed);
        let ceiling = self.too_long.load(std::sync::atomic::Ordering::Relaxed);
        let enough = free >= n && n < ceiling;
        let n = n as usize;
        // Search from `next` on, then from the start (extending past cursor by
        // n - 1 so contiguous runs crossing the cursor are not missed).
        let cursor = *next as usize;
        let end = self.dynamic as usize;
        let found = if enough { taken.find_free_run(cursor, n) } else { None };
        let Some(first) = found else {
            if enough {
                self.too_long.fetch_min(n as u32, std::sync::atomic::Ordering::Relaxed);
            }
            static REFUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let times = REFUSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            // These values describe the failure under the allocator lock.
            // Release it before logging or sampling the submission backlog.
            drop(guard);
            if times.is_power_of_two() {
                let (submitted, finished) = crate::host::submissions();
                tracing::warn!(
                    heap = self.id, n, times, dynamic = end, free, occupied = end.saturating_sub(free as usize),
                    fragmented = free as usize >= n,
                    previous_failed_size = if ceiling == u32::MAX { 0 } else { ceiling },
                    submissions_in_flight = submitted.saturating_sub(finished),
                    "no free dynamic descriptor slots: a table is not made"
                );
            }
            #[cfg(feature = "diagnostics")]
            {
                use crate::copystat::{C, add};
                add(C::DynamicRefused, 1);
                add(C::DynamicNs, started.elapsed().as_nanos() as u64);
            }
            return None;
        };
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::DynamicNs, started.elapsed().as_nanos() as u64);
        taken.take_range(first, n);
        self.free.fetch_sub(n as u32, std::sync::atomic::Ordering::Relaxed);
        *next = ((first + n) % end) as u32;
        Some(self.count + first as u32)
    }

    /// The title slots this heap has host slots for; fewer than the title's
    /// when the host caps its size.
    pub(crate) fn count(&self) -> u32 {
        self.mirrored()
    }

    /// Log only (#414, long sessions): of the host slots `[from, from + n)`,
    /// those that keep a host resource alive ([`HostHeap::replace_kept`]),
    /// and of them those made from a record whose view is gone (its title
    /// resource released): such a slot keeps the host resource, and its card
    /// memory, until the slot is written again, after our counters have let
    /// it go. Each slot's own lock, briefly; for a window a call.
    pub(crate) fn kept_census(&self, from: usize, n: usize) -> (u64, u64) {
        let (mut kept, mut stale) = (0, 0);
        let end = from.saturating_add(n).min(self.kept.len());
        for index in from..end {
            let holds = self.kept[index].lock().unwrap_or_else(|e| e.into_inner()).is_some();
            if !holds {
                continue;
            }
            kept += 1;
            let key = self.made.get(index as u32).unwrap_or(0);
            if key != 0 && key >> 32 != 0 && !super::record_alive(key) {
                stale += 1;
            }
        }
        (kept, stale)
    }

    /// [`release_stale_slots`]: of the host slots `[from, from + n)`, each
    /// made from a record whose view is gone (its title resource released)
    /// that still keeps a host resource gets a null view, and the resource is
    /// retired after the lists in flight (`make_null`). The test is made again
    /// under the slot's lock, where the title's writes of it are made: a slot
    /// written again since (another record) is left as it is
    /// ([`stale_release`]). Slots made null and the bytes their resources had.
    pub(crate) fn release_stale(&self, from: usize, n: usize) -> (u64, u64) {
        let (mut nulled, mut bytes) = (0, 0);
        let end = from.saturating_add(n).min(self.kept.len()).min(self.keys_len());
        for index in from..end {
            let seen = self.made.get(index as u32).unwrap_or(0);
            if seen == 0 || seen >> 32 == 0 || self.kept[index].lock().unwrap_or_else(|e| e.into_inner()).is_none() {
                continue;
            }
            if super::record_alive(seen) {
                continue;
            }
            let _made = self.made.lock(index as u32);
            let now = self.made.get(index as u32).unwrap_or(0);
            if !stale_release(seen, now, super::record_alive(now)) {
                continue;
            }
            let held = self.kept[index].lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(crate::resource::host_bytes_of);
            self.make_null(index as u32);
            self.made.set(index as u32, 0);
            if let Some(q) = self.quick.get(index) {
                q.store(0, std::sync::atomic::Ordering::Release);
            }
            nulled += 1;
            bytes += held.unwrap_or(0);
        }
        (nulled, bytes)
    }

    /// The slots [`Made`] has keys for.
    fn keys_len(&self) -> usize {
        self.made.keys.len()
    }

    /// Host slots in all (for [`HostHeap::kept_census`]'s windows).
    pub(crate) fn slots(&self) -> usize {
        self.kept.len()
    }

    /// The title slots the heap was made with a host counterpart for: fixed
    /// for the heap's life (the adaptive line may give it more, [`HostHeap::count`]).
    pub(crate) fn share(&self) -> u32 {
        self.count
    }

    /// [`HostHeap::dynamic`]'s lock with [`dynamic_wait_count`]: taken at once
    /// if free (counted as a table, no clock read), else timed while waited
    /// for ([`DYNAMIC_WAITS`]).
    fn next_counted(&self) -> std::sync::MutexGuard<'_, (u32, DynamicSlots)> {
        use std::sync::atomic::Ordering::Relaxed;
        DYNAMIC_WAITS[0].fetch_add(1, Relaxed);
        if let Ok(guard) = self.next.try_lock() {
            return guard;
        }
        let began = std::time::Instant::now();
        let guard = self.next.lock().unwrap_or_else(|e| e.into_inner());
        DYNAMIC_WAITS[1].fetch_add(1, Relaxed);
        DYNAMIC_WAITS[2].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
        guard
    }

    /// The title slots with a host counterpart now ([`HostHeap::mirrored`]).
    fn mirrored(&self) -> u32 {
        self.mirrored.load(std::sync::atomic::Ordering::Acquire)
    }

    /// [`view_split_adaptive`]: the title wrote title slot `slot`. Past its
    /// high mark and its share, the line rises to `slot` and
    /// [`view_split_margin`] past it (at most every dynamic slot); free
    /// dynamic slots under it are taken for the title at once, held ones
    /// when they are given back. The high mark and the line only rise.
    /// Without the switch, or under the high mark: nothing (one load).
    pub(crate) fn title_reaches(&self, slot: u32) {
        use std::sync::atomic::Ordering::{Relaxed, Release};
        let Some(split) = &self.split else {
            return;
        };
        // (Against the line itself: one that covers the slot was stored after
        // its held-back slots were marked, so an Acquire load that sees it
        // sees them. The high mark is kept for the line's own rises.)
        if slot < self.mirrored() {
            return;
        }
        let mut guard = self.next.lock().unwrap_or_else(|e| e.into_inner());
        if slot < self.mirrored() {
            return;
        }
        split.high.fetch_max(slot, Relaxed);
        let floor = (self.mirrored() - self.count) as usize;
        // The tables keep [`DYNAMIC`] slots (half of them at most): the heap's first sync finds
        // pages written up to the heap's end, and the line rose over every dynamic slot, so that
        // every draw that needs a table was dropped from then on.
        let most = (self.dynamic - DYNAMIC.min(self.dynamic / 2)) as usize;
        let wanted = (slot - self.count) as usize + 1 + view_split_margin() as usize;
        if wanted > most {
            static CAPPED: std::sync::Once = std::sync::Once::new();
            CAPPED.call_once(|| {
                tracing::info!(
                    slot,
                    line = self.count + most as u32,
                    "the title wrote a view slot past what the per-draw tables can give up: the line stops there (VICTORY_VIEW_SPLIT_ADAPTIVE)"
                )
            });
        }
        let new_floor = wanted.min(most);
        if new_floor <= floor {
            return;
        }
        let taken = split.hold_back(&mut guard.1, floor, new_floor);
        self.free.fetch_sub(taken, Relaxed);
        self.too_long.store(u32::MAX, Relaxed);
        if (guard.0 as usize) < new_floor {
            guard.0 = new_floor as u32 % self.dynamic.max(1);
        }
        self.mirrored.store(self.count + new_floor as u32, Release);
        SPLIT_STATS[0].fetch_add(1, Relaxed);
        SPLIT_STATS[1].fetch_add(u64::from(taken), Relaxed);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                slot,
                share = self.count,
                line = self.count + new_floor as u32,
                "the title wrote a view slot past its share: the line to the per-draw tables follows it (VICTORY_VIEW_SPLIT_ADAPTIVE)"
            )
        });
    }

    /// Whether title slot `index` is held back for the title while a table
    /// still holds its host slot ([`view_split_adaptive`]).
    fn deferred(&self, index: u32) -> bool {
        self.split.as_ref().is_some_and(|split| {
            index >= self.count
                && split.deferred.get((index - self.count) as usize).is_some_and(|d| d.load(std::sync::atomic::Ordering::Acquire))
        })
    }

    /// The GPU address of the table of element strides by title slot (view
    /// heaps).
    pub(crate) fn strides_gpu(&self) -> Option<u64> {
        self.strides.as_ref().map(|s| s.1)
    }

    /// The table's buffer, for a list to hold.
    pub(crate) fn strides_buffer(&self) -> Option<&ID3D12Resource> {
        self.strides.as_ref().map(|s| &s.0)
    }

    /// Up to `max` title slots whose texture view is due at `frame`, each
    /// with its write number, in the order to serve them
    /// ([`TextureQueue::due`]), and the queue's counts
    /// ([`TextureQueue::census`]).
    #[cfg(test)]
    pub(crate) fn texture_slots_due(&self, frame: u64, max: usize) -> (Vec<(u32, u64)>, [u64; 6]) {
        let (order, _, census) = self.texture_slots_due_known(frame, max);
        (order, census)
    }

    /// Up to `max` title slots whose texture view is due at `frame`, each
    /// with its write number, in the order to serve them
    /// ([`TextureQueue::due`]); beside each slot what
    /// [`TextureQueue::checked`] said of it then, read in the same take of
    /// the lock (the pass asked it slot by slot, under the lock each time);
    /// and the queue's counts ([`TextureQueue::census`]).
    pub(crate) fn texture_slots_due_known(&self, frame: u64, max: usize) -> (Vec<(u32, u64)>, Vec<Option<Checked>>, [u64; 6]) {
        if max == 0 {
            let census = self.queue(super::queue_site::DUE).census(frame);
            return (Vec::new(), Vec::new(), census);
        }
        let hints = self.due_hints.each_ref().map(|h| h.load(Ordering::Relaxed));
        let mut due = Due::with_capacity(hints[0], hints[1], hints[2]);
        let census = if queue_snapshot() {
            thread_local! {
                static ENTRIES: std::cell::RefCell<Vec<Entry>> = const { std::cell::RefCell::new(Vec::new()) };
            }
            ENTRIES.with_borrow_mut(|entries| {
                self.queue(super::queue_site::DUE).copy_entries(entries);
                // The due slots looked at again: their records in one more take of the lock, in
                // the order the scan met them (as the scan under the lock takes them).
                let mut wanted: Vec<(u32, u32)> = Vec::new();
                let census = scan_due(entries, frame, &mut due, |_| None, Some(&mut wanted));
                if !wanted.is_empty() {
                    let textures = self.queue(super::queue_site::DUE);
                    fill_checked(&mut due, &wanted, |index| textures.checked_record(index));
                }
                census
            })
        } else {
            let textures = self.queue(super::queue_site::DUE);
            textures.collect_due_and_census(frame, &mut due)
        };
        let next_hint = |n: usize| if n == 0 { 0 } else { n.saturating_add((n >> 3).max(16)) };
        self.due_hints[0].store(next_hint(due.again.len()), Ordering::Relaxed);
        self.due_hints[1].store(next_hint(due.fresh.len()), Ordering::Relaxed);
        self.due_hints[2].store(next_hint(due.checked.len()), Ordering::Relaxed);
        let (order, known) = due.ordered(max);
        (order, known, census)
    }

    /// The write of the entry the queue holds for title slot `index`, by its
    /// marks (0: none; [`QueueMarks`]); `None`: not known so (ask the queue).
    pub(crate) fn texture_slot_write(&self, index: u32) -> Option<u64> {
        if !queue_marks() {
            return None;
        }
        self.marks.get(index)
    }

    /// What the pass found of slots it took, each with the write it was
    /// handed and the frame it was found in, told under one take of the
    /// lock, as [`HostHeap::texture_slot_done`], `_recheck`, `_later` and
    /// `_held` tell it one at a time. Leaves `told` empty.
    pub(crate) fn texture_slots_told(&self, told: &mut Vec<(u32, u64, u64, Told)>) {
        if told.is_empty() {
            return;
        }
        let mut textures = self.queue(super::queue_site::TELL);
        for (index, write, frame, what) in told.drain(..) {
            match what {
                Told::Done(again) => {
                    textures.note_served(index, write, frame);
                    match again {
                        Some((due, mapped)) => textures.partly(index, write, due, mapped),
                        None => textures.done(index, write),
                    }
                }
                Told::Recheck(due, at, print, looks, uploaded) => {
                    textures.note_served(index, write, frame);
                    textures.recheck(index, write, due, at, print, looks, uploaded);
                }
                Told::Later(at, most) => textures.later(index, write, at, most),
                Told::Held(due) => textures.hold(index, write, due),
            }
        }
    }

    /// A number that changes when a slot is written or made due anew, and
    /// whether memory was noted since a pass last took the notes.
    pub(crate) fn texture_news(&self) -> (u64, bool) {
        let writes = if queue_marks() {
            self.marks.writes()
        } else {
            self.queue(super::queue_site::OTHER).writes
        };
        let noted = |ranges: &Mutex<Vec<(u64, u64)>>| !ranges.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
        (writes, noted(&REMAPPED) || noted(&PAGE_WRITTEN) || noted(&BAKE_PAGE_WRITTEN))
    }

    /// Every title slot of the queue that is due at `frame`, and whether
    /// it was uploaded before (in part, or whole and waiting for another
    /// look): for the card accounting line
    /// (`crate::resource::card_accounting`).
    pub(crate) fn texture_slots_all_due(&self, frame: u64) -> Vec<(u32, bool)> {
        let mut out = self.queue(super::queue_site::OTHER).all_due(frame);
        out.sort_unstable_by_key(|&(index, _)| index);
        out
    }

    /// The texture view of title slot `index` (as handed out with `write`)
    /// was brought up to date: due again from frame `again` (uploaded with
    /// that many bytes of its memory there, not all), or not until the
    /// slot is written again.
    pub(crate) fn texture_slot_done(&self, index: u32, write: u64, again: Option<(u64, u64)>) {
        let mut textures = self.queue(super::queue_site::TELL);
        textures.note_served(index, write, crate::frame::current());
        match again {
            Some((frame, mapped)) => textures.partly(index, write, frame, mapped),
            None => textures.done(index, write),
        }
    }

    /// Title slot `index` was uploaded whole: see [`TextureQueue::recheck`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn texture_slot_recheck(
        &self,
        index: u32,
        write: u64,
        due: u64,
        at: (u64, u64),
        print: u64,
        looks: u8,
        uploaded: u64,
    ) {
        let mut textures = self.queue(super::queue_site::TELL);
        textures.note_served(index, write, crate::frame::current());
        textures.recheck(index, write, due, at, print, looks, uploaded);
    }

    /// See [`TextureQueue::checked`].
    pub(crate) fn texture_slot_checked(&self, index: u32) -> Option<(u64, u64, u64, u8, u64)> {
        self.queue(super::queue_site::TELL).checked(index)
    }

    /// Nothing to upload at title slot `index` now (its memory is not
    /// mapped, or no more of it than before): looked at again after 1, 2,
    /// 4, ... frames, at most `most`.
    pub(crate) fn texture_slot_later(&self, index: u32, write: u64, frame: u64, most: u64) {
        let mut textures = self.queue(super::queue_site::TELL);
        textures.later(index, write, frame, most);
    }

    /// Whether title slot `index` is in the queue as `write` and due at
    /// `frame`: nothing has served it since it was handed out so.
    pub(crate) fn texture_slot_due_as(&self, index: u32, write: u64, frame: u64) -> bool {
        self.queue(super::queue_site::TELL).due_as(index, write, frame)
    }

    /// See [`TextureQueue::hold`].
    pub(crate) fn texture_slot_held(&self, index: u32, write: u64, due: u64) {
        self.queue(super::queue_site::TELL).hold(index, write, due);
    }

    /// See [`TextureQueue::room`].
    pub(crate) fn texture_slots_room(&self, frame: u64) -> usize {
        if queue_marks() && !self.marks.has_held() {
            return 0;
        }
        self.queue(super::queue_site::MADE_DUE).room(frame)
    }

    /// Bytes of title slot `index`'s memory that were mapped when it was
    /// last uploaded in part (0: not uploaded, or whole).
    pub(crate) fn texture_slot_mapped(&self, index: u32) -> u64 {
        self.queue(super::queue_site::TELL).mapped(index)
    }

    /// Takes the ranges of title memory the runtime mapped, unmapped or
    /// wrote since the last call ([`remapped`]) and makes the slots whose
    /// placed texture lies there due from the next frame (by when a write
    /// under way has landed): memory that arrived is uploaded, memory that
    /// went makes the slot null ([`HostHeap::texture_slot_gone`]), and a
    /// texture streamed into the place of another of the same description
    /// is uploaded although no descriptor says so. Slots tables read are
    /// left to their draws. Returns how many slots it made due.
    /// shortcut: the ranges are kept in one place for all heaps; the heap
    /// whose pass runs first takes them (a title has one view heap).
    pub(crate) fn texture_slots_remapped(&self, frame: u64) -> usize {
        use std::sync::atomic::Ordering::Relaxed;
        self.texture_slots_page_written(frame);
        let mut ranges = std::mem::take(&mut *REMAPPED.lock().unwrap_or_else(|e| e.into_inner()));
        join(&mut ranges);
        // `VICTORY_VIEW_REPOINT`: slots left out of the spans under this
        // memory, or whose clashing span went, due next frame ([`repoint`]).
        self.repoint(&ranges, frame, 1);
        if ranges.is_empty() {
            return 0;
        }
        let mut slots: Vec<u32> = {
            let placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
            ranges.iter().flat_map(|&(start, end)| placed.slots_in(start, end)).collect()
        };
        slots.sort_unstable();
        slots.dedup();
        slots.retain(|&slot| !self.tabled_lately(slot, frame));
        if slots.is_empty() {
            return 0;
        }
        // Slots given up as streamed out whose memory came back go first
        // (`gone_neutral_on`); taken from their set before the queue is.
        let soon: Vec<bool> = {
            let mut gone = self.gone_slots.lock().unwrap_or_else(|e| e.into_inner());
            if gone.is_empty() { vec![false; slots.len()] } else { slots.iter().map(|slot| gone.remove(slot)).collect() }
        };
        let mut textures = self.queue(super::queue_site::MADE_DUE);
        for (&slot, soon) in slots.iter().zip(soon) {
            if soon {
                textures.changed_soon(slot, frame, frame + 1);
                GONE_NEUTRAL[1].fetch_add(1, Relaxed);
            } else {
                textures.changed(slot, frame, frame + 1);
            }
        }
        STALE[3].fetch_add(slots.len() as u64, Relaxed);
        slots.len()
    }

    /// Makes the slots of the textures filled with less than was mapped
    /// ([`read_short`]) due from the next frame on. Returns how many.
    pub(crate) fn texture_slots_short(&self, frame: u64) -> usize {
        if self.sampler {
            return 0;
        }
        let starts = std::mem::take(&mut SHORT.lock().unwrap_or_else(|e| e.into_inner()).0);
        if starts.is_empty() {
            return 0;
        }
        let mut slots: Vec<u32> = {
            let placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
            starts.iter().flat_map(|&start| placed.slots_at(start)).collect()
        };
        slots.sort_unstable();
        slots.dedup();
        slots.retain(|&slot| !self.tabled_lately(slot, frame));
        if slots.is_empty() {
            return 0;
        }
        let mut textures = self.queue(super::queue_site::MADE_DUE);
        for &slot in &slots {
            textures.changed(slot, frame, frame + 1);
        }
        slots.len()
    }

    /// Takes the ranges of title memory written behind the guards' back
    /// since the last call ([`page_written`]) and finds the slots whose
    /// placed texture holds bytes of them ([`Spans::slots_holding`]). A
    /// slot whose texture was uploaded before the write shows the bytes
    /// from before: with `VICTORY_PAGE_WRITES` (`crate::watch::page_writes`,
    /// bit 2) it is due again [`PAGE_WRITE_AFTER`] frames on, as memory
    /// mapped under it would make it ([`HostHeap::texture_slots_remapped`]);
    /// its host copy exists, so the upload needs no room on the card. A
    /// slot still waiting for its first upload is left as it is: that
    /// upload takes the bytes that are there by then. Slots tables read
    /// are left to their draws. Counted either way; returns how many slots
    /// it made due.
    fn texture_slots_page_written(&self, frame: u64) -> usize {
        let ranges = std::mem::take(&mut *PAGE_WRITTEN.lock().unwrap_or_else(|e| e.into_inner()));
        if ranges.is_empty() {
            return 0;
        }
        let due = crate::watch::page_writes() & 2 != 0;
        self.repoint(&ranges, frame, PAGE_WRITE_AFTER);
        let made_due = self.slots_written_under(&ranges, frame, due)[2];
        if !due {
            let mut kept = BAKE_PAGE_WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
            kept.extend(ranges);
            if kept.len() > 256 {
                join(&mut kept);
                const MOST: usize = 1 << 14;
                if kept.len() > MOST {
                    let drop_n = kept.len() - MOST;
                    kept.drain(..drop_n);
                }
            }
        }
        made_due
    }

    /// Wakes uploaded placed-texture slots touched by recent physical-page
    /// writes (DirectStorage completions) immediately (`due = frame`) right
    /// before a one-shot character/decoration bake draw.
    pub(crate) fn texture_slots_bake_written(&self, frame: u64) -> usize {
        let mut ranges = std::mem::take(&mut *BAKE_PAGE_WRITTEN.lock().unwrap_or_else(|e| e.into_inner()));
        if ranges.is_empty() {
            return 0;
        }
        join(&mut ranges);
        let mut slots: Vec<u32> = {
            let placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
            ranges.iter().flat_map(|&(start, end)| placed.slots_holding(start, end)).collect()
        };
        if slots.is_empty() {
            return 0;
        }
        slots.sort_unstable();
        slots.dedup();
        slots.retain(|&slot| !self.tabled_lately(slot, frame));
        if slots.is_empty() {
            return 0;
        }
        let mut textures = self.queue(super::queue_site::MADE_DUE);
        slots.retain(|&slot| textures.was_uploaded(slot));
        for &slot in &slots {
            textures.changed(slot, frame, frame);
        }
        slots.len()
    }

    /// [`HostHeap::texture_slots_page_written`] for `ranges` (start, end):
    /// the slots that held bytes of them, those of them uploaded before,
    /// and those made due (the latter, if `due`).
    fn slots_written_under(&self, ranges: &[(u64, u64)], frame: u64, due: bool) -> [usize; 3] {
        use std::sync::atomic::Ordering::Relaxed;
        let mut slots: Vec<u32> = {
            let placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
            ranges.iter().flat_map(|&(start, end)| placed.slots_holding(start, end)).collect()
        };
        slots.sort_unstable();
        slots.dedup();
        slots.retain(|&slot| !self.tabled_lately(slot, frame));
        let held = slots.len();
        if held == 0 {
            return [0, 0, 0];
        }
        let mut textures = self.queue(super::queue_site::MADE_DUE);
        // Uploaded before: out of the queue, or in it after an upload (in
        // part, or whole and being looked at again).
        slots.retain(|&slot| textures.was_uploaded(slot));
        PAGE_WRITES[2].fetch_add(held as u64, Relaxed);
        PAGE_WRITES[3].fetch_add(slots.len() as u64, Relaxed);
        if !due {
            return [held, slots.len(), 0];
        }
        for &slot in &slots {
            textures.changed(slot, frame, frame + PAGE_WRITE_AFTER);
        }
        [held, slots.len(), slots.len()]
    }

    /// Whether host slot `index` is made from the very record the title
    /// has at `handle` now. Its host texture then exists (a slot keeps what
    /// it views), so bringing that texture up to date takes no memory of
    /// the card.
    pub(crate) fn texture_slot_made_from(&self, index: u32, handle: u64) -> bool {
        if index >= self.mirrored() || self.deferred(index) {
            return false;
        }
        // SAFETY: the handle is a descriptor slot in title memory.
        let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
        let key = u64::from(generation) << 32 | u64::from(i);
        if tag != VIEW_TAG {
            return false;
        }
        // And the slot holds a host resource: a slot is also noted as made
        // from a view the host could not make (`make` gave nothing, the
        // slot is null and keeps nothing). The host copy of such a
        // texture is held by no slot, may have been let go, and would be
        // made anew here, with the card full.
        if key == 0 || self.made.get(index) != Some(key) {
            return false;
        }
        let _made = self.made.lock(index);
        self.made.get(index) == Some(key) && self.kept_in(index).is_some()
    }

    /// Levels on demand (`crate::tiles`): makes again the host slots of the
    /// placed textures whose first level with memory changed since the
    /// last call ([`levels_changed`]), each from the view it was made
    /// from, so that it shows the texture from that level ([`make`]). Only
    /// slots that are made; a slot draws read through a table is made by
    /// its draw. Returns how many it made.
    /// shortcut: the starts are kept in one place for all heaps; the heap
    /// whose pass runs first takes them (a title has one view heap).
    /// Levels on demand (`crate::tiles`): the card has room, so the slots
    /// of up to [`Self::WAITING_A_PASS`] placed textures whose upload left
    /// a held level without tiles at least a second ago
    /// ([`levels_waiting`]) are due again from the next frame, as memory
    /// mapped under them would make them
    /// ([`HostHeap::texture_slots_remapped`]): the upload then gives the
    /// level its tiles. To be called only while the card has room: without
    /// it the upload would give nothing again. Slots tables read are left
    /// to their draws (`texture.rs` `upload` asks again for those). Returns
    /// how many slots it made due.
    /// shortcut: kept in one place for all heaps, as the starts below.
    pub(crate) fn texture_slots_waiting(&self, frame: u64) -> usize {
        if self.sampler {
            return 0;
        }
        let starts: Vec<u64> = {
            let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
            if waiting.is_empty() {
                return 0;
            }
            let starts: Vec<u64> = waiting
                .iter()
                .filter(|&(_, &since)| crate::host::long_ago(since, 1000, 2))
                .map(|(&start, _)| start)
                .take(Self::WAITING_A_PASS)
                .collect();
            for start in &starts {
                waiting.remove(start);
            }
            starts
        };
        if starts.is_empty() {
            return 0;
        }
        let mut slots: Vec<u32> = {
            let placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
            starts.iter().flat_map(|&start| placed.slots_at(start)).collect()
        };
        slots.sort_unstable();
        slots.dedup();
        slots.retain(|&slot| !self.tabled_lately(slot, frame));
        if slots.is_empty() {
            return 0;
        }
        let mut textures = self.queue(super::queue_site::MADE_DUE);
        for &slot in &slots {
            textures.changed(slot, frame, frame + 1);
        }
        crate::tiles::STATS[10].fetch_add(slots.len() as u64, std::sync::atomic::Ordering::Relaxed);
        slots.len()
    }

    /// Textures a pass asks again for their levels
    /// ([`HostHeap::texture_slots_waiting`]): the first ones given tiles
    /// may take the room the others were asked for, and an upload that
    /// gives nothing is a whole texture staged and copied for nothing.
    const WAITING_A_PASS: usize = 128;

    pub(crate) fn texture_views_remade(&self) -> usize {
        if self.sampler {
            return 0;
        }
        {
            let mut after = RESHOWN_AFTER.lock().unwrap_or_else(|e| e.into_inner());
            if !after.is_empty() {
                let finished = crate::host::submissions().1;
                let mut now = RESHOWN.lock().unwrap_or_else(|e| e.into_inner());
                after.retain(|&(at, start)| {
                    if at <= finished {
                        now.push(start);
                    }
                    at > finished
                });
            }
        }
        let starts = std::mem::take(&mut *RESHOWN.lock().unwrap_or_else(|e| e.into_inner()));
        if starts.is_empty() {
            return 0;
        }
        let slots: Vec<u32> = {
            let placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
            starts.iter().flat_map(|&start| placed.slots_at(start)).collect()
        };
        let mut remade = 0;
        for slot in slots {
            let _made = self.made.lock(slot);
            let Some(key) = self.made.get(slot).filter(|&key| key != 0) else {
                continue;
            };
            let Some(view) = view_at(key as u32, (key >> 32) as u32) else {
                continue;
            };
            if let Some(kept) = make(&view, self.at(slot)) {
                self.put(slot);
                self.keep(slot, kept);
                remade += 1;
            }
        }
        remade
    }

    /// The memory of the texture title slot `index` views is not mapped
    /// (any more): a host slot made from it shows a fallback, so that
    /// the host copy can be let go (`crate::resource::let_go_idle`; a slot
    /// keeps what it views). True if the slot was made.
    ///
    /// Not at the first look: a title that moves a texture in its streaming
    /// memory unmaps it before it maps it again, and what was shown went
    /// black for the pictures in between (session play-1125-0127: faces,
    /// books, posters and sleeves for 0.3 to 2 s). Only when it is still
    /// away `AWAY_MS` after it was first found away
    /// (`VICTORY_TEXTURE_AWAY_MS`; 0: at once, as before).
    pub(crate) fn texture_slot_gone(&self, index: u32) -> bool {
        const AWAY_MS: u64 = 3000;
        static WAIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let wait = *WAIT.get_or_init(|| {
            std::env::var("VICTORY_TEXTURE_AWAY_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(AWAY_MS)
        });
        let _made = self.made.lock(index);
        let Some(key) = self.made.get(index).filter(|&key| key != 0) else {
            return false;
        };
        let now = crate::host::now_ms();
        {
            let mut away = self.away.lock().unwrap_or_else(|e| e.into_inner());
            match away.get(&index) {
                Some(&(was, since)) if was == key && now.saturating_sub(since) < wait => return false,
                Some(&(was, _)) if was == key => {
                    away.remove(&index);
                }
                _ if wait == 0 => {}
                _ => {
                    away.insert(index, (key, now));
                    return false;
                }
            }
        }
        if gone_neutral_on() {
            self.unmake_neutral(index);
            self.gone_slots.lock().unwrap_or_else(|e| e.into_inner()).insert(index);
            GONE_NEUTRAL[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        } else {
            self.unmake(index);
        }
        STALE[4].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        true
    }

    /// Whether host slot `index` shows the placed texture the title's record
    /// at `handle` views, by an earlier view of it.
    pub(crate) fn texture_slot_shows_other(&self, index: u32, handle: u64) -> bool {
        let key = record_key(handle);
        let Some(shown) = self.made.get(index) else {
            return false;
        };
        if key == 0 || shown == 0 || shown == key {
            return false;
        }
        let view = |key: u64| view_at(key as u32, (key >> 32) as u32);
        matches!((view(shown), view(key)), (Some(a), Some(b)) if same_placed_texture(&a, &b))
    }

    /// Slot `index` is made from the record at `handle` (what it is now)
    /// when `list`, which holds the upload of what that view shows, has run:
    /// until then it shows what it showed. (Made at once, the frames on the
    /// card read the new view before its levels were filled.)
    pub(crate) fn texture_slot_flip(&self, list: &crate::host::HostList, index: u32, handle: u64) {
        self.flip(list, index, handle, None);
    }

    /// The same of a slot that shows nothing of the texture the record at
    /// `handle` views, or something else: until then it shows the neutral
    /// texture ([`show_after`]).
    pub(crate) fn texture_slot_show_after(&self, list: &crate::host::HostList, index: u32, handle: u64) {
        if self.show_later(index, handle) {
            self.flip(list, index, handle, Some(crate::frame::current()));
        }
    }

    /// What slot `index` shows until the texture the record at `handle` views
    /// is shown. False: it shows it, or there is none.
    fn show_later(&self, index: u32, handle: u64) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let key = record_key(handle);
        let view = view_at(key as u32, (key >> 32) as u32);
        let (true, Some(view)) = (key != 0, view) else {
            return false;
        };
        let stale = {
            let _made = self.made.lock(index);
            let Some(shown) = self.made.get(index) else {
                return false;
            };
            if shown == key {
                return false;
            }
            // (As `mirror`.)
            let stale = self.note_buffer(index, Some(&view), true);
            let old = view_at(shown as u32, (shown >> 32) as u32);
            let kept = old.as_ref().is_some_and(|old| match kin(old, &view) {
                Kin::Same => true,
                kin => kin.kept(keep_shown()),
            });
            if shown == 0 || !kept {
                ages::neutral(old.as_ref(), &view);
                #[cfg(feature = "diagnostics")]
                note_before(index, shown, "neutral");
                self.quick_is(index, 0);
                self.made.set(index, 0);
                let kept = neutral_for(&view, self.at(index));
                self.put(index);
                self.clear_twin(index);
                LATE[3].fetch_add(u64::from(kept.is_some()), Relaxed);
                NEUTRAL[UPLOAD_WAITS].fetch_add(u64::from(kept.is_some()), Relaxed);
                self.keep(index, kept);
            }
            stale
        };
        self.unmake_stale(index, stale);
        true
    }

    /// [`HostHeap::texture_slot_show_after`] of a texture whose upload `job`
    /// makes: shown when that has run.
    pub(crate) fn texture_slot_show_ahead(&self, job: &crate::texture::ahead::Job, index: u32, handle: u64) {
        if !self.show_later(index, handle) {
            return;
        }
        let (heap, key) = (std::ptr::from_ref(self) as usize, record_key(handle));
        let late = Some(crate::frame::current());
        job.then(move || {
            let flip = Flip { after: 0, heap, index, handle, key, late };
            FLIPS.lock().unwrap_or_else(|e| e.into_inner()).push(flip);
        });
    }

    /// [`HostHeap::mirror`] of a slot whose table a draw read: a texture made
    /// a moment ago is shown after the draw's list ([`show_after`]; the draw
    /// reads the table's dynamic slots).
    pub(crate) fn mirror_after(&self, list: &crate::host::HostList, index: u32, handle: u64) {
        if show_after()
            && !crate::texture::BAKING.get()
            && index < self.mirrored()
            && !self.texture_slot_made_from(index, handle)
            && let Some(view) = super::view(handle)
            && let Some(View::Shader(resource, _)) = placed_texture(&view).or(Some(view))
            && crate::resource::buffer_bytes(resource as crate::object::This).is_none()
            && crate::resource::host_resource(resource as crate::object::This).is_some_and(crate::pool::fresh)
            && !crate::texture::ahead::there(resource as crate::object::This)
        {
            return self.texture_slot_show_after(list, index, handle);
        }
        self.mirror(index, handle, true);
    }

    fn flip(&self, list: &crate::host::HostList, index: u32, handle: u64, late: Option<u64>) {
        use std::sync::atomic::Ordering::{Relaxed, Release};
        let (heap, key) = (std::ptr::from_ref(self) as usize, record_key(handle));
        let id = NEXT_PENDING_FLIP.fetch_add(1, Relaxed);
        let origin = (std::ptr::from_ref(list) as usize, list.epoch());
        {
            let mut pending = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            pending.push(PendingListFlip {
                id,
                origin,
                flip: Flip { after: 0, heap, index, handle, key, late },
            });
            PENDING_LIST_COUNT.store(pending.len(), Release);
        }
        struct PendingGuard(u64);
        impl PendingGuard {
            fn id(&self) -> u64 {
                self.0
            }
        }
        impl Drop for PendingGuard {
            fn drop(&mut self) {
                remove_pending_list_flip(self.0);
            }
        }
        let guard = PendingGuard(id);
        list.defer_host(move || {
            // Call a `&self` method so Rust 2021+ moves the whole `guard`
            // into this closure rather than copying `guard.0` and dropping
            // `guard` immediately at the end of `flip()`.
            let Some(mut flip) = take_pending_list_flip(guard.id()) else {
                return;
            };
            flip.after = crate::host::submissions().0;
            FLIPS.lock().unwrap_or_else(|e| e.into_inner()).push(flip);
        });
    }

    /// Whether any deferred slot flip or view remake for this heap requires
    /// settling in-flight GPU submissions before exposing real textures to a
    /// one-shot decoration bake draw.
    pub(crate) fn needs_gpu_settle_for_bake(&self, scope: Option<&[u32]>) -> bool {
        let own = std::ptr::from_ref(self) as usize;
        let finished = crate::host::submissions().1;
        if PENDING_LIST_COUNT.load(std::sync::atomic::Ordering::Acquire) > 0 {
            let pending = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            if pending.iter().any(|p| p.flip.heap == own && bake_scope_contains(scope, p.flip.index)) {
                return true;
            }
        }
        {
            let flips = FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            // Already submitted uploads can share a resource with a different
            // descriptor index. Keep their original heap-wide completion rule.
            if flips.iter().any(|f| f.heap == own && f.after > finished) {
                return true;
            }
        }
        let after = RESHOWN_AFTER.lock().unwrap_or_else(|e| e.into_inner());
        after.iter().any(|&(at, _)| at > finished)
    }

    /// Drains deferred flips still sitting in unsubmitted command lists for
    /// this heap so a decoration bake can mirror them out of `neutral()`.
    /// Entries that cannot be promoted yet (unmapped memory or deferred
    /// staging) must be returned via [`HostHeap::restore_pending_list_flip`].
    pub(crate) fn take_pending_list_flips(&self, scope: Option<&[u32]>) -> (Vec<PendingListFlip>, usize) {
        if PENDING_LIST_COUNT.load(std::sync::atomic::Ordering::Acquire) == 0 {
            return (Vec::new(), 0);
        }
        let own = std::ptr::from_ref(self) as usize;
        let mut pending = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
        let (mine, deferred) = take_bake_pending(&mut pending, own, scope);
        PENDING_LIST_COUNT.store(pending.len(), std::sync::atomic::Ordering::Release);
        (mine, deferred)
    }

    /// Re-queues an unpromoted deferred flip drained by
    /// [`HostHeap::take_pending_list_flips`] so its originating command list
    /// still flips it out of `neutral()` once submitted.
    pub(crate) fn restore_pending_list_flip(&self, item: PendingListFlip) {
        let mut pending = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
        pending.push(item);
        PENDING_LIST_COUNT.store(pending.len(), std::sync::atomic::Ordering::Release);
    }

    /// Whether title descriptor slot `handle` still holds record `key`.
    pub(crate) fn slot_still_at(&self, handle: u64, key: u64) -> bool {
        key != 0 && record_key(handle) == key
    }

    /// Looks up `(view, key)` for slot `index` prior to a synchronous bake
    /// upload without replacing its current host descriptor with `neutral()`;
    /// [`HostHeap::publish_uploaded_slot`] exposes the real descriptor and
    /// updates `Spans`/stride tracking once the GPU copy finishes.
    pub(crate) fn prepare_bake_slot(&self, index: u32, handle: u64) -> Option<(View, u64)> {
        if index >= self.mirrored() || self.deferred(index) {
            return None;
        }
        let key = record_key(handle);
        let view = (key != 0).then(|| view_at(key as u32, (key >> 32) as u32)).flatten()?;
        Some((view, key))
    }

    /// Exposes the real host descriptor for slot `index` after its synchronous
    /// bake upload has completed on the GPU, updating `Spans`/stride tracking
    /// without re-queuing the slot in `TextureQueue`.
    pub(crate) fn publish_uploaded_slot(&self, index: u32, handle: u64, key: u64) -> bool {
        if index >= self.mirrored() || self.deferred(index) || key == 0 {
            return false;
        }
        let (published, stale) = {
            let _made = self.made.lock(index);
            if self.made.get(index) == Some(key) {
                return false;
            }
            if record_key(handle) != key {
                return false;
            }
            let Some(view) = view_at(key as u32, (key >> 32) as u32) else {
                return false;
            };
            let stale = self.note_buffer(index, Some(&view), true);
            if let Some(kept) = make(&view, self.at(index)) {
                self.put(index);
                self.quick_is(index, 0);
                self.clear_twin(index);
                self.made.set(index, key);
                self.keep(index, kept);
                (true, stale)
            } else {
                (false, stale)
            }
        };
        self.unmake_stale(index, stale);
        published
    }

    /// Makes the slots whose new view's upload has run
    /// ([`HostHeap::texture_slot_flip`]); returns how many.
    pub(crate) fn texture_slots_flip(&self) -> usize {
        use std::sync::atomic::Ordering::Relaxed;
        log_neutral();
        let finished = crate::host::submissions().1;
        let ready: Vec<Flip> = {
            let mut flips = FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            if flips.is_empty() {
                return 0;
            }
            let own = std::ptr::from_ref(self) as usize;
            let (ready, wait): (Vec<Flip>, Vec<Flip>) =
                flips.drain(..).partition(|f| f.after <= finished && f.heap == own);
            *flips = wait;
            ready
        };
        // Held back by `show_new_later`: no longer once flipped.
        {
            let mut pending = NEW_PENDING.lock().unwrap_or_else(|e| e.into_inner());
            if !pending.is_empty() {
                for f in &ready {
                    pending.remove(&(f.heap, f.index, f.key));
                }
            }
        }
        let mut flipped = 0;
        let mut late_flipped = 0;
        for f in ready {
            let _made = self.made.lock(f.index);
            let Some(shown) = self.made.get(f.index) else {
                continue;
            };
            if shown == f.key {
                continue;
            }
            // Written again since, or made null: that write is in the queue.
            // (A slot shown late is null until now.)
            let view = view_at(f.key as u32, (f.key >> 32) as u32);
            let there = shown != 0 || f.late.is_some();
            let (true, true, Some(view)) = (f.key != 0 && record_key(f.handle) == f.key, there, view) else {
                FLIPPED[1].fetch_add(1, Relaxed);
                LATE[4].fetch_add(u64::from(f.late.is_some()), Relaxed);
                continue;
            };
            // Its memory went meanwhile: the texture pass finds that. (The
            // pass took the slot from its queue when it uploaded it: put
            // back, or a slot whose memory was away only for that moment,
            // and came back before the pass looked, would wait for nothing.
            // After upstream VIctory fe71b8ef; `VICTORY_FLIP_REQUEUE=0`: not
            // put back, as before.)
            if f.late.is_some()
                && let View::Placed(_, resource, desc) = &view
            {
                let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                let len = crate::resource::placed_bytes(resource).unwrap_or(1);
                if crate::texture::mapped_bytes(address as *const u8, len as usize) == 0 {
                    LATE[4].fetch_add(1, Relaxed);
                    if flip_requeue() {
                        FLIP_AWAY.fetch_add(1, Relaxed);
                        // (The queue takes the slot's lock for some of its paths.)
                        drop(_made);
                        self.queue_texture_inner(f.index, true, true, crate::frame::current(), None);
                    }
                    continue;
                }
            }
            if let Some(kept) = make(&view, self.at(f.index)) {
                #[cfg(feature = "diagnostics")]
                note_before(f.index, shown, if f.late.is_some() { "shown after its upload" } else { "flip" });
                self.put(f.index);
                #[cfg(feature = "diagnostics")]
                let was = shown;
                self.quick_is(f.index, 0);
                self.made.set(f.index, f.key);
                self.keep(f.index, kept);
                #[cfg(feature = "diagnostics")]
                if f.late.is_some() && was != 0 {
                    same_bytes(was, f.key);
                }
                if let Some(since) = f.late {
                    late_flipped += 1;
                    let frames = crate::frame::current().saturating_sub(since);
                    ages::shown(frames);
                    let n = LATE[0].fetch_add(1, Relaxed) + 1;
                    let all = LATE[1].fetch_add(frames, Relaxed) + frames;
                    let most = LATE[2].fetch_max(frames, Relaxed).max(frames);
                    if n == 1 || n.is_multiple_of(5000) {
                        tracing::info!(
                            "slots shown after their texture's upload (VICTORY_SHOW_AFTER=1), since the start: {n}, {:.2} frames after they were asked for, the longest {most}; the neutral texture meanwhile in {}; {} not shown any more by then",
                            all as f64 / n as f64,
                            LATE[3].load(Relaxed),
                            LATE[4].load(Relaxed)
                        );
                    }
                } else {
                    flipped += 1;
                }
            }
        }
        FLIPPED[0].fetch_add(flipped as u64, Relaxed);
        flipped + late_flipped
    }

    /// The memory of the texture title slot `index` views is there (again):
    /// see [`HostHeap::texture_slot_gone`].
    pub(crate) fn texture_slot_here(&self, index: u32) {
        let mut away = self.away.lock().unwrap_or_else(|e| e.into_inner());
        if !away.is_empty() {
            away.remove(&index);
        }
    }

    /// Drops the made view and publishes a fallback of its kind. Under its
    /// lock ([`Made`]).
    fn unmake(&self, index: u32) {
        self.quick_is(index, 0);
        let Some(key) = self.made.get(index) else {
            return;
        };
        self.made.set(index, 0);
        if key == 0 {
            return;
        }
        let at = self.at(index);
        let kept = match view_at(key as u32, (key >> 32) as u32) {
            Some(view) => streaming_fallback(&view, at, TAKEN_BACK),
            None => {
                null_view(at);
                None
            }
        };
        self.put(index);
        self.clear_twin(index);
        self.write_view_metadata(index, 0, 0);
        self.keep(index, kept);
    }

    /// [`HostHeap::unmake`], but the slot shows a gray stand-in of its kind
    /// ([`neutral_for`]; a null view for a kind that has none): what a slot
    /// shows while its texture's first upload runs, not black. Under its lock.
    fn unmake_neutral(&self, index: u32) {
        self.quick_is(index, 0);
        let Some(key) = self.made.get(index) else {
            return;
        };
        self.made.set(index, 0);
        if key == 0 {
            return;
        }
        let kept = match view_at(key as u32, (key >> 32) as u32) {
            Some(view) => neutral_for(&view, self.at(index)),
            None => {
                null_view(self.at(index));
                None
            }
        };
        self.put(index);
        self.clear_twin(index);
        self.write_view_metadata(index, 0, 0);
        self.keep(index, kept);
    }

    /// The slots [`HostHeap::note_buffer`] found stale for slot `index`, with
    /// what they were made from then, show a fallback. None of their locks is
    /// held here; one made from another record meanwhile is left as it is.
    fn unmake_stale(&self, index: u32, stale: Vec<(u32, u64)>) {
        for (slot, key) in stale {
            if slot == index || key == 0 {
                continue;
            }
            let _made = self.made.lock(slot);
            if self.made.get(slot) == Some(key) {
                self.unmake(slot);
            }
        }
    }

    /// Title slot `index` is a table's ([`HostHeap::tabled`]). `read`: a
    /// draw read it through the table and brought what it views up to
    /// date, so the slot leaves the queue of textures picked by index; the
    /// caller makes the host slot in place ([`HostHeap::mirror`]), as the
    /// pass would have, for a shader that picks it by index all the same.
    pub(crate) fn texture_slot_tabled(&self, index: u32, read: bool) {
        self.tabled_in(index, read, crate::frame::current());
    }

    /// [`HostHeap::texture_slot_tabled`] in frame `frame`.
    fn tabled_in(&self, index: u32, read: bool, frame: u64) {
        self.tabled_in_as(index, read, frame, tabled_reread());
    }

    /// [`HostHeap::tabled_in`], with [`tabled_reread`] as `reread` says.
    fn tabled_in_as(&self, index: u32, read: bool, frame: u64, reread: bool) {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(stamp) = self.tabled.get(index as usize) else {
            return;
        };
        let now = (frame as u32).wrapping_add(1) & !TABLED_READ;
        let old = stamp.load(Relaxed);
        if !read {
            if old & !TABLED_READ != now {
                stamp.store(now, Relaxed);
            }
            return;
        }
        // Once per slot and frame: tables are read by every draw.
        if old != now | TABLED_READ {
            stamp.store(now | TABLED_READ, Relaxed);
            if tabled_out() {
                // Not in the queue: nothing to take out.
                if self.queued(index) == Some(false) {
                    not_taken(super::queue_site::TABLE);
                    return;
                }
                let mut textures = self.queue(super::queue_site::TABLE);
                if textures.take_out(index) {
                    TABLED_WRITES[1].fetch_add(1, Relaxed);
                }
            }
        } else if tabled_out() && reread && self.queued(index) == Some(true) {
            // Read again in the frame of its first read, and queued since
            // that read (the title wrote it again, due `TABLED_GRACE` frames
            // on): this draw brought it up to date too. Asked by the marks
            // alone (without them, every read would take the lock).
            let mut textures = self.queue(super::queue_site::TABLE);
            if textures.take_out(index) {
                TABLED_WRITES[1].fetch_add(1, Relaxed);
                TABLED_WRITES[2].fetch_add(1, Relaxed);
            }
        }
    }

    /// Whether title slot `index` is in the queue of textures picked by
    /// index, by its marks ([`QueueMarks`]; false if they are not used).
    pub(crate) fn texture_slot_queued(&self, index: u32) -> bool {
        self.queued(index) == Some(true)
    }

    /// Whether title slot `index` was a table's within the last
    /// [`TABLED_FRAMES`] frames before `frame` (never, if such slots are
    /// to be queued as any other).
    fn tabled_lately(&self, index: u32, frame: u64) -> bool {
        let stamp = self.tabled_stamp(index) & !TABLED_READ;
        let now = (frame as u32).wrapping_add(1) & !TABLED_READ;
        tabled_out() && stamp != 0 && u64::from(now.wrapping_sub(stamp)) <= TABLED_FRAMES
    }

    /// What `tabled` holds for title slot `index`; 0: never a table's.
    fn tabled_stamp(&self, index: u32) -> u32 {
        self.tabled
            .get(index as usize)
            .map_or(0, |s| s.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// The queue's part of a write of title slot `index` in `frame`:
    /// `texture`, whether it now holds a view of a texture the title may
    /// fill; `seen` as for [`HostHeap::note_buffer`].
    #[cfg(test)]
    fn queue_texture(&self, index: u32, texture: bool, seen: bool, frame: u64) {
        self.queue_texture_inner(index, texture, seen, frame, None);
    }

    fn queue_texture_inner(
        &self,
        index: u32,
        texture: bool,
        seen: bool,
        frame: u64,
        mut batch: Option<&mut QueueBatch>,
    ) {
        // If `batch` already buffers an earlier op for `index`, flush first so
        // `self.marks` and `self.queued` reflect that prior op before we decide.
        if let Some(batch) = batch.as_deref_mut()
            && batch.has_slot(index)
        {
            batch.flush(self);
        }
        let stamp = if tabled_out() { self.tabled_stamp(index) } else { 0 };
        let now = (frame as u32).wrapping_add(1) & !TABLED_READ;
        // A table's slot lately: the draw that reads it uploads its
        // texture, so its write waits for that draw.
        let lately = stamp != 0 && u64::from(now.wrapping_sub(stamp & !TABLED_READ)) <= TABLED_FRAMES;
        // Made now by a draw of this frame that read it through a table:
        // up to date.
        let read_now = seen && stamp == now | TABLED_READ;
        let keeps = texture && !read_now;
        // Nothing changes when a slot made (not written) is one the queue
        // holds: it stays as it is (`TextureQueue::written`); or when the
        // slot is to leave a queue that does not hold it. (A write always
        // changes the queue.)
        let unchanged_if_queued = match (keeps, seen) {
            (true, true) => Some(true),
            (true, false) => None,
            (false, _) => Some(false),
        };
        if unchanged_if_queued.is_some() && self.queued(index) == unchanged_if_queued {
            not_taken(super::queue_site::WRITE);
            return;
        }
        if let Some(batch) = batch {
            if keeps {
                let due = if lately && !seen {
                    TABLED_WRITES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    frame + TABLED_GRACE
                } else {
                    0
                };
                batch.push(self, QueueOp::Write { index, frame, due, seen });
                return;
            }
            // Capture the write number under the slot's `Made` lock so a
            // deferred removal can never clobber a newer concurrent write.
            match self.texture_slot_write(index) {
                Some(0) => {
                    not_taken(super::queue_site::WRITE);
                    return;
                }
                Some(write) => {
                    batch.push(self, QueueOp::RemoveIf { index, write });
                    return;
                }
                None => {}
            }
        }
        let mut textures = self.queue(super::queue_site::WRITE);
        if keeps {
            let due = if lately && !seen {
                TABLED_WRITES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                frame + TABLED_GRACE
            } else {
                0
            };
            textures.written(index, frame, due, seen);
        } else {
            textures.remove(index);
        }
    }

    /// Title slot `index` lies in a table a draw reads or had made afresh:
    /// what it holds is the draw's to make ([`HostHeap::copied_tabled`]).
    pub(crate) fn slot_tabled(&self, index: u32) {
        self.tabled_in(index, false, crate::frame::current());
    }

    /// As [`HostHeap::slot_tabled`], using caller-supplied `frame` to avoid
    /// reloading the global frame counter inside per-slot loops.
    pub(crate) fn slot_tabled_in(&self, index: u32, frame: u64) {
        self.tabled_in_as(index, false, frame, false);
    }

    /// The title slots that hold buffer views.
    pub(crate) fn buffer_slots(&self) -> Vec<u32> {
        self.buffers.all(|_| true)
    }

    /// Of [`HostHeap::buffer_slots`], those of one of `parts` parts: every
    /// slot is in the same part each time.
    pub(crate) fn buffer_slots_of(&self, part: u32, parts: u32) -> Vec<u32> {
        self.buffers.all(|slot| slot % parts == part)
    }

    /// The title slots whose buffer view was written, or went, since the
    /// last call.
    pub(crate) fn buffer_changes(&self) -> Vec<u32> {
        self.changed.take()
    }

    /// Records what title slot `index` now holds for shaders that pick
    /// buffers from the heap: its element stride and title address in the
    /// metadata buffer, and whether it is a buffer view at all.
    /// `seen`: the slot was not written now, a draw or a pass made its
    /// host slot from what it held.
    /// Returns the title slots whose placed texture view the write made
    /// stale ([`Spans`]), each with the record its host slot is made from:
    /// out of the queue of textures already, their host slots are the
    /// caller's to make null when it has let go of its own slot's lock
    /// ([`HostHeap::unmake_stale`]).
    fn note_buffer(&self, index: u32, view: Option<&View>, seen: bool) -> Vec<(u32, u64)> {
        self.note_buffer_inner(index, view, seen, None)
    }

    fn note_buffer_inner(
        &self,
        index: u32,
        view: Option<&View>,
        seen: bool,
        mut batch: Option<&mut QueueBatch>,
    ) -> Vec<(u32, u64)> {
        if self.sampler {
            return Vec::new();
        }
        // Measured for the texture side of the same gap (textures a shader
        // picks by a computed index are neither made, if placed, nor
        // uploaded): slots written with a placed texture view, and with a
        // view of a texture object.
        let texture = match view {
            Some(View::Placed(false, resource, _)) if resource[0] != 1 => {
                PLACED_TEXTURE_SLOTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                true
            }
            Some(View::Shader(r, _)) if crate::resource::buffer_bytes(*r as crate::object::This).is_none() => {
                OBJECT_TEXTURE_SLOTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                // A texture the host renders to or writes: nothing for the
                // pass to bring up to date ([`queue_host_textures`]).
                queue_host_textures() || crate::resource::title_fills(*r as crate::object::This) || {
                    host_texture_left_out();
                    false
                }
            }
            _ => false,
        };
        self.queue_texture_inner(index, texture, seen, crate::frame::current(), batch.as_deref_mut());
        // The memory a placed texture view describes. Not for a slot
        // tables read (thousands of writes a frame, each read by its
        // draw): no pass looks at it, and the same texture's view in a
        // slot shaders pick by index says what it says.
        let placed_view = match view {
            Some(View::Placed(false, resource, desc))
                if resource[0] != 1 && !self.tabled_lately(index, crate::frame::current()) =>
            {
                // (And the level the view starts at: word 4 of a texture
                // view's description, after format, dimension, mapping
                // and a pad.)
                let at = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                let held = crate::resource::placed_bytes_from(resource, crate::resource::first_mip(desc));
                // (Address 0: no memory yet, no span: `Spans::note`.)
                (at != 0).then(|| (resource, at, desc[4], held.map_or(u64::MAX, |held| at.saturating_add(held))))
            }
            _ => None,
        };
        // (Under the slot's lock, as every write of it: whether it is in
        // `spanned` changes only here.)
        let in_spans = |index: u32| {
            let bit = 1u64 << (index % 64);
            self.spanned.0.get(index as usize / 64).is_none_or(|w| w.load(std::sync::atomic::Ordering::Acquire) & bit != 0)
        };
        let stale = if placed_view.is_none() && !in_spans(index) && spans_quick() {
            SPANS_QUICK[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Vec::new()
        } else {
            use std::sync::atomic::Ordering::Relaxed;
            SPANS_QUICK[1].fetch_add(1, Relaxed);
            let mut placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
            let span = placed_view.and_then(|(resource, start, first, held)| {
                Some((start, start.saturating_add(placed.bytes(resource)?), first, held))
            });
            match span {
                Some((start, end, first, held)) => {
                    SPANNED[0].fetch_min(start, Relaxed);
                    SPANNED[1].fetch_max(end, Relaxed);
                    placed.rule = stale_rule();
                    self.spanned.put(index);
                    let stale = placed.note(index, start, end, !seen);
                    placed.shows(index, first, held);
                    // (Under the lock of `placed`: a later write of one of
                    // them comes by here before it makes the slot.)
                    stale.into_iter().map(|slot| (slot, self.made.get(slot).unwrap_or(0))).collect()
                }
                None => {
                    placed.forget(index);
                    self.spanned.remove(index);
                    Vec::new()
                }
            }
        };
        if !stale.is_empty() {
            // Flush any buffered writes from this batch before checking marks
            // and removing stale slots, so an earlier write in the same batch
            // cannot resurrect a stale slot after this removal.
            if let Some(batch) = batch {
                batch.flush(self);
            }
            STALE[0].fetch_add(stale.len() as u64, std::sync::atomic::Ordering::Relaxed);
            // Only the ones the queue may hold.
            let queued: Vec<u32> = stale.iter().map(|&(slot, _)| slot).filter(|&slot| self.queued(slot) != Some(false)).collect();
            if queued.is_empty() {
                not_taken(super::queue_site::STALE);
            } else {
                let mut textures = self.queue(super::queue_site::STALE);
                for slot in queued {
                    textures.remove(slot);
                }
            }
        }
        let (stride, kind) = view.map_or((None, 0), view_stride_and_kind);
        let address = view.and_then(view_address).unwrap_or(0);
        self.write_view_metadata(index, stride.unwrap_or(0) | kind, address);
        let was = if stride.is_some() {
            self.buffers.put(index);
            true
        } else {
            self.buffers.remove(index)
        };
        if was {
            self.changed.put(index);
        }
        stale
    }

    /// Writes the packed stride and format word and the title address for
    /// this slot into [`victory_shader::emit::SLOT_STRIDES`].
    #[inline]
    fn write_view_metadata(&self, index: u32, word: u32, address: u64) {
        use victory_shader::emit::{SLOT_STRIDES_COUNT, SLOT_VIEW_ADDRESSES_OFFSET};
        if let Some((_, _, data)) = &self.strides
            && index < SLOT_STRIDES_COUNT
        {
            let index = index as usize;
            let offset = SLOT_VIEW_ADDRESSES_OFFSET as usize + index * 8;
            // SAFETY: both fields are inside the initialized mapping. The
            // address field is eight-byte aligned, as checked in `new`.
            // Dynamic slots are exclusively owned until submission finishes.
            unsafe {
                (*data as *mut u32).add(index).write_volatile(word);
                // (No address table with `VICTORY_HEAP_VIEW_ADDRESSES=0`.)
                if victory_shader::emit::heap_view_addresses() {
                    let at = (*data as *mut u8).add(offset).cast::<u64>();
                    AtomicU64::from_ptr(at).store(address, Ordering::Relaxed);
                }
            }
        }
    }

    /// Identity of this host heap instance (see [`release`]).
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// Gives back several dynamic slot ranges under a single lock acquisition.
    pub(crate) fn release_many(&self, id: u64, ranges: &[(u32, u32)]) {
        if id != self.id || ranges.is_empty() {
            return;
        }
        let mut guard = self.next.lock().unwrap_or_else(|e| e.into_inner());
        let mut total_given = 0u32;
        static RELEASE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let release = *RELEASE.get_or_init(|| crate::switch::on("VICTORY_DYNAMIC_SLOT_RETIRE"));
        let mut retired = Vec::new();
        for &(first, n) in ranges {
            let Some(at) = first.checked_sub(self.count) else {
                continue;
            };
            let end = (at + n).min(self.dynamic) as usize;
            if release {
                // Clear the retained resources before publishing the slots as free.
                for index in at as usize..end {
                    if guard.1.taken(index)
                        && let Some(old) = self.replace_kept(self.count + index as u32, None)
                    {
                        retired.push(old);
                    }
                }
            }
            total_given += guard.1.release_range(at as usize, end);
        }
        if total_given > 0 {
            self.free.fetch_add(total_given, std::sync::atomic::Ordering::Relaxed);
            self.too_long.store(u32::MAX, std::sync::atomic::Ordering::Relaxed);
        }
        drop(guard);
        crate::host::retire_resources(retired);
    }

    /// As [`HostHeap::make_at`], deferring any replaced COM resource retirement
    /// into `batch` so the caller flushes all retirements in one lock.
    pub(crate) fn make_at_into(&self, index: u32, view: &View, batch: &mut TableBatch) {
        if let Some(old) = self.make_at_inner(index, view) {
            batch.retired.push(old);
        }
    }

    fn make_at_inner(&self, index: u32, view: &View) -> Option<ID3D12Resource> {
        let kept = make_twinned(view, self.at(index), self.twin(index));
        if kept.is_none() {
            null_for(view, self.at(index));
        }
        self.put(index);
        self.twin_made(index, kept.is_some() && twinned(view));
        let (stride, address) = if kept.is_some() {
            (view_stride_word(view), view_address(view).unwrap_or(0))
        } else {
            (0, 0)
        };
        self.write_view_metadata(index, stride, address);
        self.replace_kept(index, kept.flatten())
    }

    /// Makes slot `index` (a dynamic one) the view the record `words` names,
    /// from this thread's descriptor of it if the recording `recording` has
    /// made one, else as [`HostHeap::make_at`] does, and keeps that
    /// ([`ListViews`]). What is known of the record in this recording;
    /// `None` (the slot is not made): not a view kept so.
    #[allow(dead_code)]
    pub(crate) fn make_listed(&self, recording: u64, words: [u32; 3], index: u32) -> Option<Listed> {
        let mut batch = TableBatch::default();
        let out = self.make_listed_into(recording, words, index, |_| false, &mut batch);
        self.flush_table_batch(&mut batch);
        out.map(|(listed, _)| listed)
    }

    /// As [`HostHeap::make_listed`], queueing descriptor copies and retired
    /// resources into `batch` and optionally cloning the cached [`View`] within
    /// the same thread-local lookup when `need_view` returns true.
    pub(crate) fn make_listed_into(
        &self,
        recording: u64,
        words: [u32; 3],
        index: u32,
        need_view: impl FnOnce(Listed) -> bool,
        batch: &mut TableBatch,
    ) -> Option<(Listed, Option<View>)> {
        if self.sampler {
            return None;
        }
        LIST_VIEWS.with(|views| {
            let mut views = views.borrow_mut();
            if views.is_none() {
                *views = Some(ListViews::new()?);
            }
            let views = views.as_mut()?;
            if views.recording != recording {
                views.recording = recording;
                views.made.clear();
            }
            let twins = self.twins.get(index as usize).is_some();
            let emit = |made: &ListView, views: &ListViews| -> (Listed, Option<View>) {
                #[cfg(feature = "diagnostics")]
                if let Some(written) = self.written.get(index as usize) {
                    written.store(crate::host::coarse_ms() as u32, std::sync::atomic::Ordering::Relaxed);
                }
                batch.dsts.push(self.cpu(index));
                batch.srcs.push(views.slot(made.at));
                if made.twin && twins {
                    #[cfg(feature = "diagnostics")]
                    if let Some(written) = self.written.get((self.raw + index) as usize) {
                        written.store(crate::host::coarse_ms() as u32, std::sync::atomic::Ordering::Relaxed);
                    }
                    batch.dsts.push(self.cpu(self.raw + index));
                    batch.srcs.push(views.slot(made.at + 1));
                    self.twins[index as usize].store(true, std::sync::atomic::Ordering::Relaxed);
                } else {
                    self.clear_twin(index);
                }
                self.write_view_metadata(index, made.stride_word, made.address);
                if let Some(old) = self.replace_kept_ref(index, made.kept.as_ref()) {
                    batch.retired.push(old);
                }
                let view = need_view(made.listed).then(|| made.view.clone());
                (made.listed, view)
            };
            if let Some(made) = views.made.get(&words) {
                return Some(emit(made, views));
            }
            let view = super::view_at(words[1], words[2])?;
            let at = 2 * views.made.len() as u32;
            // (A constant buffer's bytes are copied for each draw.)
            if at >= ListViews::SLOTS || matches!(view, View::Constant(..)) {
                return None;
            }
            let twin = twinned(&view);
            let kept = make_twinned(&view, views.slot(at), Some(views.slot(at + 1)))?;
            let stride_word = view_stride_word(&view);
            let address = view_address(&view).unwrap_or(0);
            let listed = Listed {
                kind: crate::draw::view_kind(&view),
                texture: is_texture_view(&view),
                ready: (0, 0, false),
                tabled: None,
            };
            let entry = ListView {
                view,
                at,
                twin,
                stride_word,
                address,
                kept,
                listed,
            };
            let result = emit(&entry, views);
            views.made.insert(words, entry);
            Some(result)
        })
    }

    /// Copies all queued [`ListViews`] descriptors and retires replaced slot
    /// resources accumulated in `batch`.
    pub(crate) fn flush_table_batch(&self, batch: &mut TableBatch) {
        if !batch.dsts.is_empty() {
            if let Some(host) = host() {
                if batch.dsts.len() == 1 {
                    // SAFETY: valid descriptor handles in our heaps.
                    unsafe {
                        host.device.CopyDescriptorsSimple(
                            1,
                            batch.dsts[0],
                            batch.srcs[0],
                            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        );
                    }
                } else {
                    let count = batch.dsts.len() as u32;
                    // SAFETY: `dsts` and `srcs` contain `count` single-descriptor ranges in our heaps.
                    unsafe {
                        host.device.CopyDescriptors(
                            count,
                            batch.dsts.as_ptr(),
                            None,
                            count,
                            batch.srcs.as_ptr(),
                            None,
                            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        );
                    }
                }
            }
            batch.dsts.clear();
            batch.srcs.clear();
        }
        if !batch.retired.is_empty() {
            crate::host::retire_resources(std::mem::take(&mut batch.retired));
        }
    }

    /// As [`HostHeap::copy_to`], from the slot `from`, which the card does not
    /// see.
    #[allow(dead_code)]
    fn copy_from(&self, to: u32, from: D3D12_CPU_DESCRIPTOR_HANDLE) {
        #[cfg(feature = "diagnostics")]
        if let Some(written) = self.written.get(to as usize) {
            written.store(crate::host::coarse_ms() as u32, std::sync::atomic::Ordering::Relaxed);
        }
        let Some(host) = host() else { return };
        // SAFETY: a slot of our heap, and one of this thread's heap.
        unsafe { host.device.CopyDescriptorsSimple(1, self.cpu(to), from, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
    }

    /// Makes slot `index` read nothing: a null view, or a plain sampler.
    pub(crate) fn make_null(&self, index: u32) {
        if let Some(old) = self.make_null_inner(index) {
            crate::host::retire_resource(old);
        }
    }

    /// As [`HostHeap::make_null`], deferring any replaced COM resource
    /// retirement into `batch`.
    pub(crate) fn make_null_into(&self, index: u32, batch: &mut TableBatch) {
        if let Some(old) = self.make_null_inner(index) {
            batch.retired.push(old);
        }
    }

    fn make_null_inner(&self, index: u32) -> Option<ID3D12Resource> {
        if self.sampler {
            self.null_sampler(index);
        } else {
            null_view(self.at(index));
            self.put(index);
            self.write_view_metadata(index, 0, 0);
        }
        self.clear_twin(index);
        self.replace_kept(index, None)
    }

    /// Where the raw twin of slot `index` is made.
    fn twin(&self, index: u32) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
        (index < self.twins.len() as u32).then(|| staged(self.sampler, 1).unwrap_or_else(|| self.cpu(self.raw + index)))
    }

    /// The raw twin of slot `index` was made by this thread ([`make_twinned`]),
    /// or is a null view if it was not.
    fn twin_made(&self, index: u32, made: bool) {
        if !made {
            return self.clear_twin(index);
        }
        if let Some(shown) = self.twins.get(index as usize) {
            self.put_twin(index);
            shown.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// The raw twin of slot `index` is a null view again.
    fn clear_twin(&self, index: u32) {
        if let Some(made) = self.twins.get(index as usize)
            && made.swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            null_buffer_view(self.at(self.raw + index));
            self.put(self.raw + index);
        }
    }

    /// Slot `index` now views `resource` (or nothing of the host's).
    fn keep(&self, index: u32, resource: Option<ID3D12Resource>) {
        // A running submission may still read the old resource through
        // this slot.
        if let Some(old) = self.replace_kept(index, resource) {
            crate::host::retire_resource(old);
        }
    }

    /// Replaces slot `index`'s retained resource with `resource` and returns
    /// the previously held resource if replaced (without retiring if the raw
    /// COM pointer matches).
    fn replace_kept(&self, index: u32, resource: Option<ID3D12Resource>) -> Option<ID3D12Resource> {
        let slot = self.kept.get(index as usize)?;
        use windows::core::Interface;
        let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
        // The same again: nothing to retire.
        if slot.as_ref().map(Interface::as_raw) == resource.as_ref().map(Interface::as_raw) {
            return None;
        }
        std::mem::replace(&mut *slot, resource)
    }

    /// As [`HostHeap::keep`], borrowing `resource` so a slot that already
    /// Holds `resource` in slot `index` and returns the previously held
    /// resource if replaced (without cloning when the raw COM pointer matches).
    fn replace_kept_ref(&self, index: u32, resource: Option<&ID3D12Resource>) -> Option<ID3D12Resource> {
        let slot = self.kept.get(index as usize)?;
        use windows::core::Interface;
        let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
        // The same again: nothing to clone or retire.
        if slot.as_ref().map(Interface::as_raw) == resource.map(Interface::as_raw) {
            return None;
        }
        std::mem::replace(&mut *slot, resource.cloned())
    }

    /// holds the same COM object returns without cloning (`AddRef`/`Release`).
    fn keep_ref(&self, index: u32, resource: Option<&ID3D12Resource>) {
        // A running submission may still read the old resource through
        // this slot.
        if let Some(old) = self.replace_kept_ref(index, resource) {
            crate::host::retire_resource(old);
        }
    }

    /// What slot `index` views.
    fn kept_in(&self, index: u32) -> Option<ID3D12Resource> {
        self.kept.get(index as usize)?.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Makes slot `index` (a dynamic one) a raw buffer view of `len` bytes
    /// of `buffer` from byte `offset` (a multiple of 16): a root SRV with a
    /// size, whose reads past it return zeros instead of reaching whatever
    /// the host placed after the buffer.
    pub(crate) fn raw_at(&self, index: u32, buffer: &ID3D12Resource, offset: u64, len: u64) {
        let Some(host) = host() else { return };
        let Some(range) = raw_view_range(buffer, offset, len, &RAW_SRV_CUTS) else {
            self.null_raw_at(index);
            return;
        };
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: range.first,
                    NumElements: range.elements,
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        };
        // SAFETY: a slot of our heap and a live buffer covering the range.
        unsafe {
            host.device
                .CreateShaderResourceView(buffer, Some(&desc), self.at(index))
        };
        self.put(index);
        // (Bound by its handle, not read by index.)
        self.clear_twin(index);
        self.write_view_metadata(index, 1, 0);
        self.keep_ref(index, Some(buffer));
    }

    /// Makes slot `index` (a dynamic one) a raw buffer view that reads
    /// zeros.
    pub(crate) fn null_raw_at(&self, index: u32) {
        null_buffer_view(self.at(index));
        self.put(index);
        self.clear_twin(index);
        self.write_view_metadata(index, 0, 0);
        self.keep(index, None);
    }

    /// Makes slot `index` (a dynamic one) a raw unordered access view of
    /// `len` bytes of `buffer` from byte `offset` (a multiple of 16): a
    /// root UAV with a size, whose accesses past it do nothing instead of
    /// reaching whatever the host placed after the buffer.
    pub(crate) fn raw_uav_at(&self, index: u32, buffer: &ID3D12Resource, offset: u64, len: u64) {
        let Some(host) = host() else { return };
        let Some(range) = raw_view_range(buffer, offset, len, &RAW_UAV_CUTS) else {
            self.null_raw_uav_at(index);
            return;
        };
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: range.first,
                    NumElements: range.elements,
                    StructureByteStride: 0,
                    CounterOffsetInBytes: 0,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                },
            },
        };
        // SAFETY: a slot of our heap and a live buffer covering the range.
        unsafe {
            host.device.CreateUnorderedAccessView(
                buffer,
                None::<&ID3D12Resource>,
                Some(&desc),
                self.at(index),
            )
        };
        self.put(index);
        self.clear_twin(index);
        self.write_view_metadata(index, 1, 0);
        self.keep_ref(index, Some(buffer));
    }

    /// Makes slot `index` (a dynamic one) a raw unordered access view of
    /// nothing: reads give zeros, writes are dropped.
    pub(crate) fn null_raw_uav_at(&self, index: u32) {
        let Some(host) = host() else { return };
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    NumElements: 1,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                    ..Default::default()
                },
            },
        };
        // SAFETY: a slot of our heap; a null resource is allowed with a desc.
        unsafe {
            host.device.CreateUnorderedAccessView(
                None::<&ID3D12Resource>,
                None::<&ID3D12Resource>,
                Some(&desc),
                self.at(index),
            )
        };
        self.put(index);
        self.clear_twin(index);
        self.write_view_metadata(index, 0, 0);
        self.keep(index, None);
    }

    /// The shader-visible handle of slot `index`.
    pub(crate) fn gpu_handle(&self, index: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        // SAFETY: a live shader-visible heap.
        let start = unsafe { self.heap.GetGPUDescriptorHandleForHeapStart().ptr };
        D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: start + u64::from(index) * u64::from(self.step),
        }
    }

    /// A constant-buffer view of `size` bytes at `gpu` (inside `buffer`) in
    /// slot `index`; a replaced resource is retired.
    pub(crate) fn constant_at(&self, index: u32, buffer: &ID3D12Resource, gpu: u64, size: u32) {
        let Some((host, holds)) = constant_host_and_holds() else { return };
        // SAFETY: a live buffer that holds the range.
        let buffer_gpu = unsafe { buffer.GetGPUVirtualAddress() };
        if let Some(old) = self.write_constant_slot(host, buffer, buffer_gpu, holds.then_some(buffer), (index, gpu, size)) {
            crate::host::retire_resource(old);
        }
    }

    /// As [`HostHeap::constant_at`], deferring any replaced COM resource
    /// retirement into `batch`.
    pub(crate) fn constant_at_into(
        &self,
        index: u32,
        buffer: &ID3D12Resource,
        gpu: u64,
        size: u32,
        batch: &mut TableBatch,
    ) {
        let Some((host, holds)) = constant_host_and_holds() else { return };
        // SAFETY: a live buffer that holds the range.
        let buffer_gpu = unsafe { buffer.GetGPUVirtualAddress() };
        if let Some(old) = self.write_constant_slot(host, buffer, buffer_gpu, holds.then_some(buffer), (index, gpu, size)) {
            batch.retired.push(old);
        }
    }

    /// Batched [`HostHeap::constant_at`] for multiple `(index, gpu, size)` slots
    /// backed by the same `buffer`: hoists `host()` and `GetGPUVirtualAddress()`
    /// once and retires replaced COM references in a single batch lock.
    pub(crate) fn constant_at_batch(&self, buffer: &ID3D12Resource, slots: &[(u32, u64, u32)]) {
        if slots.is_empty() {
            return;
        }
        let Some((host, holds)) = constant_host_and_holds() else { return };
        // SAFETY: a live buffer that holds the ranges.
        let buffer_gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let keep = holds.then_some(buffer);
        let mut retired = Vec::new();
        for &(index, gpu, size) in slots {
            if let Some(old) = self.write_constant_slot(host, buffer, buffer_gpu, keep, (index, gpu, size)) {
                retired.push(old);
            }
        }
        crate::host::retire_resources(retired);
    }

    fn write_constant_slot(
        &self,
        host: &crate::host::Host,
        buffer: &ID3D12Resource,
        buffer_gpu: u64,
        keep: Option<&ID3D12Resource>,
        slot: (u32, u64, u32),
    ) -> Option<ID3D12Resource> {
        let (index, gpu, size) = slot;
        // A title slot made a constant view is made from no view record any
        // more: its record key goes (and the quick one), so a later mirror of
        // a record there makes it again, and the sweep of stale slots never
        // takes it for a dead record's ([`release_stale_slots_on`]: then under
        // the slot's lock, as the record writes are).
        let title = index < self.mirrored();
        let _made = (title && release_stale_slots_on()).then(|| self.made.lock(index));
        if title {
            self.made.set(index, 0);
            if let Some(q) = self.quick.get(index as usize) {
                q.store(0, std::sync::atomic::Ordering::Release);
            }
        }
        let desc = D3D12_CONSTANT_BUFFER_VIEW_DESC {
            BufferLocation: gpu,
            SizeInBytes: constant_bytes(size),
        };
        // SAFETY: a slot of our heap; the memory is the caller's.
        unsafe {
            host.device
                .CreateConstantBufferView(Some(&desc), self.at(index))
        };
        self.put(index);
        // A program that reads it as raw bytes reads its twin.
        let twin = self.twin(index).filter(|_| desc.SizeInBytes > 0);
        if let Some(twin) = twin {
            let first = (gpu - buffer_gpu) / 4;
            let raw = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: first,
                        NumElements: desc.SizeInBytes / 4,
                        StructureByteStride: 0,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                    },
                },
            };
            // SAFETY: as above, and a slot of our heaps.
            unsafe { host.device.CreateShaderResourceView(buffer, Some(&raw), twin) };
        }
        self.twin_made(index, twin.is_some());
        self.write_view_metadata(index, 0, 0);
        // After the descriptor: what it showed is let go when nothing shows
        // it any more.
        self.replace_kept_ref(index, keep)
    }

    /// Where a descriptor for slot `index` is made, then [`HostHeap::put`]:
    /// a slot of this thread's in a heap the card does not see
    /// ([`staged`]), or the slot itself.
    fn at(&self, index: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        staged(self.sampler, 0).unwrap_or_else(|| self.cpu(index))
    }

    /// The descriptor this thread made last ([`HostHeap::at`]) goes to slot
    /// `index`.
    fn put(&self, index: u32) {
        self.copy_to(index, 0);
    }

    /// The raw twin this thread made last goes to that of slot `index`.
    fn put_twin(&self, index: u32) {
        if self.twin(index).is_some() {
            self.copy_to(self.raw + index, 1);
        }
    }

    fn copy_to(&self, to: u32, which: u32) {
        #[cfg(feature = "diagnostics")]
        if let Some(written) = self.written.get(to as usize) {
            written.store(crate::host::coarse_ms() as u32, std::sync::atomic::Ordering::Relaxed);
        }
        let (Some(from), Some(host)) = (staged(self.sampler, which), host()) else {
            return; // made in place
        };
        let kind = if self.sampler {
            D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER
        } else {
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV
        };
        // SAFETY: a slot of our heap, and one of this thread's heap slots.
        unsafe { host.device.CopyDescriptorsSimple(1, self.cpu(to), from, kind) };
    }

    fn cpu(&self, index: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.cpu + index as usize * self.step as usize,
        }
    }

    /// The records last seen of the title's heap, `step` bytes each, held for
    /// threads that compare what they read of its changed pages beside one
    /// another ([`Copied::changes`]; `super::sync_heaps`: the title copies
    /// records into its heap as bytes).
    ///
    /// The page says only that something on it was written, and `mirror`
    /// by itself would take every buffer or placed-texture record on it for
    /// newly written each time (it leaves such a slot unmade until a draw
    /// or a pass uses it): the texture queue's entry for the slot would
    /// start again, and the buffer pass would look at 2,048 slots for one
    /// that changed.
    pub(crate) fn copied_begin(&self, step: usize) -> Copied<'_> {
        let mut copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
        if copied.is_empty() {
            // Nothing there: a slot never looked at that holds nothing is
            // as it was.
            // (With an adaptive split the title's slots may reach into the dynamic ones.)
            let room = if self.split.is_some() { self.count + self.dynamic } else { self.count };
            copied.resize(room as usize * step, 0);
        }
        let (at, len) = (copied.as_mut_ptr(), copied.len());
        Copied { at, len, step, _held: copied }
    }

    /// Whether new records of draws' tables are left to the draws
    /// (`VICTORY_HEAP_SYNC=all`: every new record is mirrored at once, as
    /// it first was).
    ///
    /// The title builds each draw's tables in its heap by copying records
    /// there as bytes: 60,000 to 210,000 a frame in its world (session
    /// play-1125-0127), 0.9 microseconds each on the submitting thread and
    /// 1.4 more in the buffer pass they were all handed to, 120 to 600 ms
    /// of every frame, and the draws make what they read of them anyway.
    pub(crate) fn copied_waits(&self) -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_SYNC").is_none_or(|v| v != "all"))
    }

    /// Whether a draw read title slot `index` through a table within the
    /// last few frames before `frame` ([`HostHeap::tabled`]): what it holds
    /// is such a draw's to make.
    pub(crate) fn copied_tabled(&self, index: u32, frame: u64) -> bool {
        if !self.copied_waits() {
            return false;
        }
        let stamp = self.tabled_stamp(index) & !TABLED_READ;
        let now = (frame as u32).wrapping_add(1) & !TABLED_READ;
        stamp != 0 && now.wrapping_sub(stamp) & !TABLED_READ <= COPIED_FRAMES
    }

    /// New records the title copied into slots `slots` in `frame` wait for
    /// the draw that may read them through a table.
    pub(crate) fn copied_wait(&self, frame: u64, slots: Vec<u32>) {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner()).push_back((frame, slots));
    }

    /// The slots that have waited long enough at `frame`
    /// ([`HostHeap::copied_wait`]), each once.
    pub(crate) fn copied_before(&self, frame: u64) -> Vec<u32> {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        while waiting.front().is_some_and(|(written, _)| written + COPIED_GRACE <= frame) {
            out.extend(waiting.pop_front().into_iter().flat_map(|(_, slots)| slots));
        }
        drop(waiting);
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Makes host slot `index` from the record the title has at `handle`
    /// if it changed since, and returns the view recorded there. Buffer
    /// views are made only for draws (`for_draw`), which also copy their
    /// data: a host copy of a buffer is made on first use.
    pub(crate) fn mirror(&self, index: u32, handle: u64, for_draw: bool) -> Option<View> {
        self.mirror_inner(index, handle, for_draw, None)
    }

    /// As [`HostHeap::mirror`], buffering [`TextureQueue`] `WRITE` updates into
    /// `batch` to reduce lock contention across bulk descriptor loops.
    pub(crate) fn mirror_batched(
        &self,
        index: u32,
        handle: u64,
        for_draw: bool,
        batch: &mut QueueBatch,
    ) -> Option<View> {
        self.mirror_inner(index, handle, for_draw, Some(batch))
    }

    fn mirror_inner(
        &self,
        index: u32,
        handle: u64,
        for_draw: bool,
        batch: Option<&mut QueueBatch>,
    ) -> Option<View> {
        ages::slot(index, self.count, self.sampler);
        // (Adaptive split: a view past the share raises the line; one whose
        // host slot a table still holds is mirrored when it comes free.)
        if self.split.is_some() && index >= self.count {
            self.title_reaches(index);
            if let Some(split) = &self.split
                && split.defer((index - self.count) as usize, index, handle)
            {
                SPLIT_STATS[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return None;
            }
        }
        if index >= self.mirrored() {
            // Diagnostic (NVIDIA heap cap): the highest title slot past the
            // host heap seen so far.
            static HIGHEST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if HIGHEST.fetch_max(index, std::sync::atomic::Ordering::Relaxed) < index {
                tracing::warn!(
                    index,
                    count = self.count,
                    for_draw,
                    "title slot past the host heap"
                );
            }
            return None;
        }
        // SAFETY: the handle is a descriptor slot in title memory.
        let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
        // Generations start at 1, so a made slot's key is never 0.
        let key = u64::from(generation) << 32 | u64::from(i);
        // Made from this record, and nothing has changed it: most of the
        // asks, from five recording threads, behind one lock while another
        // held it to make a descriptor (15 % of a recording thread's time in
        // the first scene, profile cpu-1).
        if tag == VIEW_TAG
            && quick_mirror()
            && self.quick.get(index as usize).is_some_and(|k| k.load(std::sync::atomic::Ordering::Acquire) == key)
            && let Some(view) = view_at(i, generation)
        {
            return Some(view);
        }
        let held = self.made.lock(index);
        let shown = self.made.get(index).unwrap_or(0);
        let view = (tag == VIEW_TAG).then(|| view_at(i, generation)).flatten();
        let Some(view) = view else {
            // Not a view of ours (never written, or of a resource the
            // title released): nothing to read.
            if shown != 0 {
                self.quick_is(index, 0);
                self.made.set(index, 0);
                self.make_null(index);
                let _ = self.note_buffer_inner(index, None, false, batch);
            } else if for_draw || self.buffers.has(index) {
                // Left for later and stale since: out of the sets and the stride table.
                // A buffer view never made leaves its stride and address there, which
                // shaders that pick the slot by index read: out with the write that
                // clears it.
                let _ = self.note_buffer_inner(index, None, false, batch);
            }
            return None;
        };
        if shown != key {
            // Views of other textures in the memory this one describes
            // are stale: their host slots read nothing from here on, and
            // let go of the host copies they held.
            // (When this slot's lock is let go: a lock at a time.)
            let stale = self.note_buffer_inner(index, Some(&view), for_draw, batch);
            // A view of a texture object that has no host copy yet waits
            // for it, as buffer views wait for a draw: the slot is made
            // when the texture is first used (`super::make_waiting`), or
            // here when a draw reads the slot through a table.
            let waiting = if for_draw { None } else { view.waiting_texture() };
            if let Some(texture) = waiting {
                super::wait_for(texture, handle);
            }
            let later = !for_draw && (view.is_buffer() || waiting.is_some());
            // Another view of the placed texture the slot shows already (a
            // title that streams a texture in writes its view again with
            // more mips each time some arrive): the slot goes on showing
            // the old view until a draw or the texture pass makes the new
            // one and uploads what it shows. Made null here, the texture
            // read as nothing for as long as it waited in the queue, every
            // time it got sharper.
            if later
                && keep_views()
                && let Some(old) = view_at(shown as u32, (shown >> 32) as u32)
            {
                let kin = kin(&old, &view);
                if kin == Kin::Same {
                    KEPT_VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    drop(held);
                    self.unmake_stale(index, stale);
                    return Some(view);
                }
                // And of another texture that can stand for it
                // ([`keep_shown`]): black, then grey for a frame or two is
                // what popped.
                if is_texture_view(&old) {
                    let kept = kin.kept(keep_shown());
                    rewritten(kin, kept);
                    if kept {
                        drop(held);
                        self.unmake_stale(index, stale);
                        return Some(view);
                    }
                }
            }
            // A texture made while lists sent before it may still run: those
            // read this slot by index, and must not find it ([`show_new_later`]).
            // The slot shows what it showed (or the neutral texture), and the
            // new view when they have all run.
            if !later
                && !self.sampler
                && show_new_later()
                && is_texture_view(&view)
                && let Some(after) = begun_before(&view)
            {
                // Asked again (each draw that reads the slot, each pass)
                // while it waits: nothing more to do.
                let own = (std::ptr::from_ref(self) as usize, index, key);
                if !NEW_PENDING.lock().unwrap_or_else(|e| e.into_inner()).insert(own) {
                    drop(held);
                    self.unmake_stale(index, stale);
                    return Some(view);
                }
                let old = view_at(shown as u32, (shown >> 32) as u32);
                let kept = old.as_ref().is_some_and(|old| match kin(old, &view) {
                    Kin::Same => true,
                    kin => kin.kept(keep_shown()),
                });
                if shown == 0 || !kept {
                    ages::neutral(old.as_ref(), &view);
                    #[cfg(feature = "diagnostics")]
                    note_before(index, shown, "neutral, new texture");
                    self.quick_is(index, 0);
                    self.made.set(index, 0);
                    let kept = neutral_for(&view, self.at(index));
                    self.put(index);
                    self.clear_twin(index);
                    NEUTRAL[UPLOAD_WAITS].fetch_add(u64::from(kept.is_some()), std::sync::atomic::Ordering::Relaxed);
                    self.keep(index, kept);
                }
                let late = Some(crate::frame::current());
                let flip = Flip { after, heap: std::ptr::from_ref(self) as usize, index, handle, key, late };
                FLIPS.lock().unwrap_or_else(|e| e.into_inner()).push(flip);
                NEW_LATER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                drop(held);
                self.unmake_stale(index, stale);
                return Some(view);
            }
            #[cfg(feature = "diagnostics")]
            if !self.sampler && is_texture_view(&view) {
                note_before(index, shown, if later { "fallback, waits" } else { "at once" });
            }
            self.quick_is(index, 0);
            self.made.set(index, if later { 0 } else { key });
            let made = if later {
                None
            } else {
                make_twinned(&view, self.at(index), self.twin(index))
            };
            let has_view = made.is_some();
            // A view a draw asked for that could not be made because its texture has no host
            // copy and may still get one (it could not be made for want of memory just now:
            // `resource::hosted`): the slot is not counted as made from its record, or it
            // would show nothing until the title wrote it again. It waits for the texture as
            // one written outside a draw does, and shows what such a slot shows meanwhile.
            let open = if later || has_view || self.sampler {
                None
            } else {
                // (A placed view: its texture object's.)
                view.waiting_texture().or_else(|| placed_texture(&view).and_then(|v| v.waiting_texture()))
            };
            if open.is_some() {
                self.made.set(index, 0);
            }
            let kept = match made {
                Some(kept) => kept,
                None if self.sampler => None,
                None if waiting.is_some() || open.is_some() => streaming_fallback(&view, self.at(index), NO_OBJECT),
                None => {
                    null_for(&view, self.at(index));
                    None
                }
            };
            if has_view || !self.sampler {
                self.put(index);
            }
            self.twin_made(index, has_view && twinned(&view));
            self.keep(index, kept);
            self.quick_is(index, if later || open.is_some() { 0 } else { key });
            drop(held);
            self.unmake_stale(index, stale);
            if let Some(texture) = open {
                super::wait_for(texture, handle);
            }
        }
        Some(view)
    }

    /// Whether slot `index` was made from no record and holds no buffer view's
    /// stride and address: what [`HostHeap::mirror`] would find before it did
    /// nothing for one that holds no view.
    pub(crate) fn shows_none(&self, index: u32) -> bool {
        self.made.get(index).unwrap_or(0) == 0 && !self.buffers.has(index)
    }

    /// Slot `index` is made from record `key` and stays so (0: not). Under
    /// the lock of `made`.
    fn quick_is(&self, index: u32, key: u64) {
        if let Some(quick) = self.quick.get(index as usize) {
            quick.store(key, std::sync::atomic::Ordering::Release);
        }
    }

    /// Whether slot `index` is backed by a made host descriptor (tests).
    #[cfg(test)]
    pub(crate) fn made(&self, index: u32) -> bool {
        self.made.get(index).is_some_and(|key| key != 0)
    }

    /// The stride and kind word and the title address a shader that picks
    /// slot `index` by a computed index finds (tests).
    #[cfg(test)]
    pub(crate) fn view_metadata(&self, index: u32) -> (u32, u64) {
        let (_, _, data) = self.strides.as_ref().expect("view heap metadata");
        let address =
            victory_shader::emit::SLOT_VIEW_ADDRESSES_OFFSET as usize + index as usize * 8;
        // SAFETY: both fields of a slot are inside the mapping; the address
        // field is aligned.
        unsafe {
            (
                (*data as *const u32).add(index as usize).read_volatile(),
                AtomicU64::from_ptr((*data as *mut u8).add(address).cast()).load(Ordering::Relaxed),
            )
        }
    }

    /// Whether host slot `index` shows `buffer`; `None` if it shows no
    /// resource (diagnostics: a buffer view's slot must show the host copy
    /// that is brought up to date for it).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn shows(&self, index: u32, buffer: &ID3D12Resource) -> Option<bool> {
        let shown = self.kept_in(index)?;
        Some(windows::core::Interface::as_raw(&shown) == windows::core::Interface::as_raw(buffer))
    }

    /// What the queue of textures picked by index knows of title slot
    /// `index` at `frame`, in a few words (diagnostics).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn texture_slot_state(&self, index: u32, frame: u64) -> String {
        self.queue(super::queue_site::OTHER).slot_state(index, frame)
    }

    /// The view host slot `index` was made from, in a few words, with the
    /// title and host addresses of a buffer view (diagnostics). "null" for
    /// a slot never made or left null.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn describe_slot(&self, index: u32) -> Option<String> {
        let key = self.made.get(index)?;
        if key == 0 {
            return Some("null".into());
        }
        let view = view_at(key as u32, (key >> 32) as u32)?;
        let mut text: String = format!("{view:?}").chars().take(120).collect();
        if let Some((address, len)) = buffer_range(&view) {
            let host = crate::shadow::find(address, len.max(1)).map(|s| s.gpu(address));
            text.push_str(&format!(" title {address:#x}+{len:#x} host {host:#x?}"));
        }
        Some(text)
    }
}

/// Slots of this thread's own in heaps the card does not see, two of views
/// and two of samplers (`which` 0 or 1): descriptors are made there and
/// copied whole into the heaps it does see. Made in place they are seen half
/// written: an RX 7900 XTX saw a texture of no size in 4 % of its reads of
/// slots whose views a thread made over and over (the driver clears the
/// descriptor and fills it step by step), and none in 8,500 million with the
/// same descriptors copied, three times as fast
/// (`indirect::tests::descriptors_written_under_readers`). Title threads and
/// our passes rewrite slots while submissions run whose shaders pick them;
/// three device losses of 2026-11-25 (play-1125-0203, n02, n03) were reads of
/// memory no view names. `VICTORY_VIEW_COPY=0`: made in place, as before.
fn staged(sampler: bool, which: u32) -> Option<D3D12_CPU_DESCRIPTOR_HANDLE> {
    /// Threads at a time that have slots; more make views in place.
    const THREADS: u32 = 4096;
    struct Stage {
        starts: [usize; 2],
        steps: [usize; 2],
        _heaps: [ID3D12DescriptorHeap; 2],
    }
    // SAFETY: descriptor heaps are free-threaded; each thread has slots of
    // its own.
    unsafe impl Send for Stage {}
    // SAFETY: as above.
    unsafe impl Sync for Stage {}
    static STAGE: std::sync::OnceLock<Option<Stage>> = std::sync::OnceLock::new();
    /// Places given back, and how many were ever given out.
    static PLACES: Mutex<(Vec<u32>, u32)> = Mutex::new((Vec::new(), 0));
    struct Place(Option<u32>);
    impl Drop for Place {
        fn drop(&mut self) {
            if let Some(place) = self.0 {
                PLACES.lock().unwrap_or_else(|e| e.into_inner()).0.push(place);
            }
        }
    }
    thread_local! {
        static PLACE: Place = {
            let mut places = PLACES.lock().unwrap_or_else(|e| e.into_inner());
            Place(places.0.pop().or_else(|| {
                (places.1 < THREADS).then(|| {
                    places.1 += 1;
                    places.1 - 1
                })
            }))
        };
    }
    let stage = STAGE
        .get_or_init(|| {
            if std::env::var_os("VICTORY_VIEW_COPY").is_some_and(|v| v == "0") {
                return None;
            }
            let host = host()?;
            let make = |kind: D3D12_DESCRIPTOR_HEAP_TYPE| -> Option<ID3D12DescriptorHeap> {
                // SAFETY: plain heap creation.
                unsafe {
                    host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: kind,
                        NumDescriptors: 2 * THREADS,
                        ..Default::default()
                    })
                }
                .inspect_err(|e| tracing::warn!(error = %e, "no heap to make views in: they are made in place"))
                .ok()
            };
            let kinds = [D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER];
            let heaps = [make(kinds[0])?, make(kinds[1])?];
            // SAFETY: live heaps, plain queries.
            let (starts, steps) = unsafe {
                (
                    [0, 1].map(|i: usize| heaps[i].GetCPUDescriptorHandleForHeapStart().ptr),
                    kinds.map(|kind| host.device.GetDescriptorHandleIncrementSize(kind) as usize),
                )
            };
            Some(Stage { starts, steps, _heaps: heaps })
        })
        .as_ref()?;
    // (A thread that is ending has none any more.)
    let place = PLACE.try_with(|p| p.0).ok().flatten()?;
    let kind = usize::from(sampler);
    Some(D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: stage.starts[kind] + (2 * place + which) as usize * stage.steps[kind],
    })
}

/// Logs `what` the first time it happens.
macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

/// A view description from its words, with the format as the host has it.
fn srv_desc(words: &[u32; 10]) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    let mut words = *words;
    words[0] = crate::resource::pc_format(words[0]);
    // SAFETY: 40 bytes in the host's layout.
    unsafe {
        std::ptr::from_ref(&words)
            .cast::<D3D12_SHADER_RESOURCE_VIEW_DESC>()
            .read_unaligned()
    }
}

fn uav_desc(words: &[u32; 10]) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    let mut words = *words;
    words[0] = crate::resource::pc_format(words[0]);
    // SAFETY: 40 bytes in the host's layout.
    unsafe {
        std::ptr::from_ref(&words)
            .cast::<D3D12_UNORDERED_ACCESS_VIEW_DESC>()
            .read_unaligned()
    }
}

/// A buffer view of title memory at `address` on its host copy: the first
/// element moves by the copy's offset.
/// Bytes per element of a buffer view.
fn element_size(desc: &D3D12_SHADER_RESOURCE_VIEW_DESC) -> u64 {
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { desc.Anonymous.Buffer };
    if buffer.StructureByteStride > 0 {
        u64::from(buffer.StructureByteStride)
    } else if buffer.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0 {
        4
    } else {
        crate::resource::element(desc.Format.0 as u32).map_or(0, |(bytes, _)| bytes)
    }
}

/// The title memory a buffer shader or unordered access view reads: its
/// address and length.
pub(crate) fn buffer_range(view: &View) -> Option<(u64, u64)> {
    let (base, words): (u64, &[u32; 10]) = match view {
        View::Shader(r, Some(desc)) => (
            crate::resource::buffer_bytes(*r as crate::object::This)?.0 as u64,
            desc,
        ),
        View::Placed(false, resource, desc) if resource[0] == 1 => (
            u64::from(desc[10]) | u64::from(desc[11]) << 32,
            desc[..10].try_into().ok()?,
        ),
        View::Unordered(r, _, Some(desc)) => {
            let base = crate::resource::buffer_bytes(*r as crate::object::This)?.0 as u64;
            return unordered_range(base, desc);
        }
        View::Placed(true, resource, desc) if resource[0] == 1 => {
            let base = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            return unordered_range(base, desc[..10].try_into().ok()?);
        }
        _ => return None,
    };
    let desc = srv_desc(words);
    let element = element_size(&desc);
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { desc.Anonymous.Buffer };
    Some((
        base.checked_add(buffer.FirstElement.checked_mul(element)?)?,
        u64::from(buffer.NumElements) * element,
    ))
}

/// The address a shader finds in a descriptor of title memory: where a
/// buffer view starts, or the ray-tracing structure of a structure's view
/// (no resource: the view's description holds the address, and the shader
/// walks the structure from there itself).
pub(crate) fn view_address(view: &View) -> Option<u64> {
    const STRUCTURE: u32 = D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32;
    const BUFFER: u32 = D3D12_SRV_DIMENSION_BUFFER.0 as u32;
    match view {
        View::Shader(_, Some(desc)) if desc[1] == STRUCTURE => {
            Some(u64::from(desc[4]) | u64::from(desc[5]) << 32)
        }
        View::Shader(_, Some(desc)) | View::Unordered(_, _, Some(desc)) if desc[1] == BUFFER => {
            buffer_range(view).map(|range| range.0)
        }
        View::Placed(_, resource, _) if resource[0] == BUFFER => {
            buffer_range(view).map(|range| range.0)
        }
        _ => None,
    }
}

/// The title memory the host slot of buffer view `view` is made on
/// (address, bytes): the whole buffer the view is of, which is what
/// [`make`] finds the host copy by. [`buffer_range`] is the part of it the
/// view reads.
pub(crate) fn buffer_extent(view: &View) -> Option<(u64, u64)> {
    match view {
        View::Shader(r, Some(_)) | View::Unordered(r, _, Some(_)) => {
            let (data, len) = crate::resource::buffer_bytes(*r as crate::object::This)?;
            Some((data as u64, len))
        }
        View::Placed(_, resource, desc) if resource[0] == 1 => Some((
            u64::from(desc[10]) | u64::from(desc[11]) << 32,
            u64::from(resource[4]) | u64::from(resource[5]) << 32,
        )),
        _ => None,
    }
}

/// Whether a buffer view is brought up to date in the host copy its slot
/// shows ([`buffer_copy`]). On by default; `VICTORY_VIEW_EXTENT=0` looks the
/// copy up by the view's range alone, as before.
fn view_extent() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_VIEW_EXTENT").is_none_or(|v| v != "0"))
}

// Explicitly typed, read-only SRVs are bounded by their element count.
// Do not change raw/structured views, UAVs, or a translator using raw
// twins. The old resource lookup remains the anchor for registered buffers.
fn bounded_view_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_VIEW_BOUNDED"))
        && crate::shadow::canonical_windows() && view_extent()
        && crate::shadow::bounded_view_compatible()
        && victory_shader::emit::raw_views() == 0
}
fn bounded_view_span(base: u64, width: u64, start: u64, bytes: u64, kind: (u32, bool, u32)) -> bool {
    const CELL: u64 = 4 << 20;
    let (stride, raw, format) = kind;
    if stride != 0 || raw || format == 0 || bytes <= 1 || start < base || width <= CELL { return false; }
    let (Some(end), Some(last)) = (base.checked_add(width), start.checked_add(bytes)) else { return false; };
    if last > end { return false; }
    // Require at least one whole canonical cell to be omitted. No tiny
    // allocation class, and no shrinking the root/unsized window policy.
    let cells = |a: u64, b: u64| (b-1) / CELL - a / CELL + 1;
    cells(start,last) < cells(base,end)
}

/// The host copy buffer view `view` reads, and the title range (address,
/// bytes) it reads there; `None` for other views and empty ranges.
///
/// The copy is the one the view's slot shows: [`make`] finds it by the
/// whole buffer the view is of ([`buffer_extent`]). Looked up by the range
/// the view reads, as it was, the copy is another one wherever the two
/// lookups differ: for memory outside buffer objects, a view of a part of a
/// buffer that crosses a window line (the buffer's window is two cells, the
/// part's one), and for buffer objects, a part that also lies in a smaller
/// buffer object. The slot then showed a copy nothing brought up to date,
/// and what shaders wrote through it was looked for in the other copy.
pub(crate) fn buffer_copy(view: &View) -> Option<(std::sync::Arc<crate::shadow::Shadow>, u64, u64)> {
    let (address, len) = buffer_range(view)?;
    if len == 0 {
        return None;
    }
    if bounded_view_on()
        && matches!(view, View::Shader(..) | View::Placed(false, ..))
        && let Some((base, width)) = buffer_extent(view).map(|(base,width)|
            (base,crate::shadow::stage66_view_extent(base,width,address,len)))
        && let Some(kind) = view_elements(view)
        && bounded_view_span(base, width, address, len, kind)
    {
        let shadow = crate::shadow::find_bounded_view(base, width, address, len)?;
        return Some((view_home(shadow, address, len, kind, true), address, len));
    }
    if view_extent()
        && let Some((base, width)) = buffer_extent(view)
        // (The console is lax: a view may begin past its buffer's end.)
        && address >= base
        && address - base < width.max(1)
        && let Some(shadow) = crate::shadow::find(base, crate::shadow::stage66_view_extent(base,width,address,len))
    {
        return Some((view_home(shadow, address, len, view_elements(view)?, matches!(view, View::Shader(..) | View::Placed(false, ..))), address, len));
    }
    let shadow = crate::shadow::find(address, len)?;
    Some((view_home(shadow, address, len, view_elements(view)?, matches!(view, View::Shader(..) | View::Placed(false, ..))), address, len))
}

/// Preserve evidence of the title's original descriptor shape, rather
/// than infer it from a host resource's extent. Rate-limited across workers.
pub(crate) fn stage59_log_uav(view:&View,address:u64,len:u64){
    static COUNT:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(0);
    let count=COUNT.fetch_add(1,std::sync::atomic::Ordering::Relaxed)+1;
    if count>8 && !count.is_power_of_two(){return;}
    let words:&[u32;10]=match view {
        View::Unordered(_,_,Some(d))=>d,
        View::Placed(true,_,d)=>d[..10].try_into().unwrap(),
        _=>return,
    };
    let desc=uav_desc(words);
    let b=unsafe{desc.Anonymous.Buffer};
    tracing::info!(address=format_args!("{address:#x}"),len,extent=?buffer_extent(view),first=b.FirstElement,elements=b.NumElements,stride=b.StructureByteStride,format=desc.Format.0,flags=b.Flags.0,raw_words=?words,count,"stage59 original sized UAV descriptor");
}

/// [`buffer_range`] of an unordered access view of memory at `base`.
fn unordered_range(base: u64, words: &[u32; 10]) -> Option<(u64, u64)> {
    let desc = uav_desc(words);
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { desc.Anonymous.Buffer };
    let element = if buffer.StructureByteStride > 0 {
        u64::from(buffer.StructureByteStride)
    } else if buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0 {
        4
    } else {
        crate::resource::element(desc.Format.0 as u32)?.0
    };
    Some((
        base.checked_add(buffer.FirstElement.checked_mul(element)?)?,
        u64::from(buffer.NumElements) * element,
    ))
}

/// The host resource a slot made by [`make`] views, if any.
type Kept = Option<ID3D12Resource>;

/// A structured buffer view (`first`, `count` elements of `stride` bytes,
/// `offset` bytes into its host copy) as a raw view of the same bytes:
/// its first dword and its dwords. Translated shaders read untyped buffers
/// as raw bytes at `element * stride + offset` (the stride from the
/// used-resource entry, or from the table by heap slot for a buffer picked
/// by index), and a raw read through a structured view gives zeros on
/// NVIDIA (reported upstream with PR #193; structured reads through raw
/// views were right there). So the host's view is raw whenever it can be:
/// the bytes must start on 16 (the host's raw view alignment) and be whole
/// dwords. A view that cannot stays structured.
fn raw_window(offset: u64, first: u64, count: u32, stride: u32) -> Option<(u64, u32)> {
    if stride == 0 {
        return None;
    }
    let start = first.checked_mul(u64::from(stride))?.checked_add(offset)?;
    let bytes = u64::from(count) * u64::from(stride);
    (start % 16 == 0 && bytes % 4 == 0)
        .then(|| u32::try_from(bytes / 4).ok().map(|dwords| (start / 4, dwords)))
        .flatten()
}

/// Whether the host accepts a buffer view with these fields of a buffer of
/// `width` bytes. It removes the device for one it does not (view creation
/// returns nothing), and the console is laxer: the title's heap holds
/// views past their memory's end, of no elements, of typeless formats
/// without the raw flag, with strides the host has no structured buffers
/// for. Since every buffer view of the heap is made for shaders that pick
/// them by index, one such view ended the run (2026-11-24, run 10).
fn buffer_view_ok(format: DXGI_FORMAT, first: u64, count: u32, stride: u32, raw: bool, width: u64) -> bool {
    use crate::resource::family;
    let f = format.0 as u32;
    let element = if raw {
        // raw: R32 typeless, counted in dwords, starting on 16 bytes
        if format != DXGI_FORMAT_R32_TYPELESS || stride != 0 || !first.is_multiple_of(4) {
            return false;
        }
        4
    } else if stride > 0 {
        // structured: no format, a stride the host takes
        if format != DXGI_FORMAT_UNKNOWN || stride > 2048 || !stride.is_multiple_of(4) {
            return false;
        }
        u64::from(stride)
    } else {
        // typed: a format with a size that is not typeless
        let typeless = family(f) == f && family(f + 1) == f;
        match crate::resource::element(f) {
            Some((bytes, 1)) if f != 0 && !typeless && bytes > 0 => bytes,
            _ => return false,
        }
    };
    count > 0
        && first
            .checked_add(u64::from(count))
            .and_then(|end| end.checked_mul(element))
            .is_some_and(|end| end <= width)
}

/// Raw twins ([`raw_twins`]) made since the last frame line, and those of them that
/// do not begin on 16 bytes, as a raw view must ([`move_raw`]), and those of
/// these that could not be moved there (null).
pub(crate) static TWINS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Moves the raw view at `at`, a slot of our heaps the card does not see,
/// which shows `bytes` from `start` on (GPU address), `by` bytes on: for a
/// twin whose view begins between two multiples of 16, where the host makes
/// no raw view. An AMD descriptor of a raw buffer is its address (48 bits),
/// its bytes and flags; only one that says just that is changed, and only
/// where what the handle points at is the descriptor. False: not moved.
pub(crate) fn move_raw(at: D3D12_CPU_DESCRIPTOR_HANDLE, start: u64, bytes: u32, by: u32) -> bool {
    // (Off dwords too, as the typed view it stands for begins there: a view
    // of 16 bit values at an odd one.)
    if by >= bytes {
        return false;
    }
    let mut words = [0u8; 16];
    if !crate::host::read_into(at.ptr as *const u8, &mut words) {
        return false;
    }
    let word = |i: usize| u32::from_le_bytes([words[4 * i], words[4 * i + 1], words[4 * i + 2], words[4 * i + 3]]);
    let address = u64::from(word(0)) | u64::from(word(1)) << 32;
    if address != start || word(2) != bytes || start >> 48 != 0 {
        return false;
    }
    let moved = start + u64::from(by);
    // SAFETY: this thread's own slot (it has slots of its own: the caller
    // asks only for those), read just now.
    unsafe {
        let words = at.ptr as *mut u32;
        words.write(moved as u32);
        words.add(1).write((moved >> 32) as u32);
        words.add(2).write(bytes - by);
    }
    true
}

/// The bytes a buffer view the host takes ([`buffer_view_ok`]) shows as a raw
/// view (first dword, dwords, and the bytes past that dword it begins: a raw
/// view begins on 16 bytes); of a buffer of `width` bytes.
fn twin_window(format: DXGI_FORMAT, first: u64, count: u32, stride: u32, raw: bool, width: u64) -> Option<(u64, u32, u32)> {
    use std::sync::atomic::Ordering::Relaxed;
    TWINS[0].fetch_add(1, Relaxed);
    let element = if raw {
        4
    } else if stride > 0 {
        u64::from(stride)
    } else {
        crate::resource::element(format.0 as u32).map_or(0, |(bytes, _)| bytes)
    };
    let (start, end) = (first * element, ((first + u64::from(count)) * element).next_multiple_of(4));
    let end = end.min(width & !3);
    let from = start & !15;
    if end <= start {
        return None;
    }
    let dwords = u32::try_from((end - from) / 4).ok()?;
    if from != start {
        TWINS[1].fetch_add(1, Relaxed);
    }
    Some((from / 4, dwords, (start - from) as u32))
}

fn buffer_srv(
    address: u64,
    len: u64,
    mut desc: D3D12_SHADER_RESOURCE_VIEW_DESC,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    twin: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
) -> Option<Kept> {
    let unit = element_size(&desc);
    // SAFETY: a buffer view's union member.
    let own = unsafe { &mut desc.Anonymous.Buffer };
    let start = address.checked_add(own.FirstElement.checked_mul(unit)?)?;
    let bytes = u64::from(own.NumElements).checked_mul(unit)?;
    let kind = (own.StructureByteStride, own.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0, desc.Format.0 as u32);
    let len=crate::shadow::stage66_view_extent(address,len,start,bytes);
    let bounded = bounded_view_on() && bounded_view_span(address, len, start, bytes, kind);
    let mut shadow = if bounded {
        crate::shadow::find_bounded_view(address, len, start, bytes)?
    } else { crate::shadow::find(address, len)? };
    let mut offset = shadow.offset(if bounded { start } else { address });
    if bounded { own.FirstElement = 0; }
    let home = view_home(shadow.clone(), start, bytes, kind, true);
    if view_bytes() && std::sync::Arc::ptr_eq(&home, &shadow)
        && let Some((first, count)) = stage61_byte_span(&shadow, start, bytes, kind)
        && let Some(h) = host()
        && crate::byteviews::supported(&h.device)
    {
        // FirstElement is not representable on the owner's 12-byte grid.
        // Use byte offsets directly, retaining its exact format and extent.
        let mapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
        if !crate::byteviews::srv(&h.device, &shadow.buffer, desc.Format, mapping,
            shadow.offset(start), bytes, at)
        {
            crate::heapfeed::stop("stage61 byte-offset typed SRV refused", start, bytes);
        }
        if let Some(twin) = twin {
            let raw = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: mapping,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV {
                    FirstElement: first, NumElements: count, StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                } },
            };
            // SAFETY: the range and 16-byte alignment were checked above.
            unsafe { h.device.CreateShaderResourceView(&shadow.buffer, Some(&raw), twin) };
        }
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 8 || n.is_power_of_two() {
            tracing::info!(start=format_args!("{start:#x}"), bytes, format=kind.2, count=n,
                "stage61 canonical typed byte-offset SRV created");
        }
        return Some(Some(shadow.buffer.clone()));
    }
    if !std::sync::Arc::ptr_eq(&home, &shadow) {
        // Its own bytes: it begins where they do.
        (shadow, offset) = (home, 0);
        own.FirstElement = 0;
    }
    // A structured view as a raw view of the same bytes (see `raw_window`).
    // SAFETY: a buffer view's union member.
    let structured = unsafe { desc.Anonymous.Buffer };
    let window = (desc.Format == DXGI_FORMAT_UNKNOWN)
        .then(|| raw_window(offset, structured.FirstElement, structured.NumElements, structured.StructureByteStride))
        .flatten();
    if let Some((first, count)) = window {
        desc.Format = DXGI_FORMAT_R32_TYPELESS;
        desc.Anonymous.Buffer = D3D12_BUFFER_SRV {
            FirstElement: first,
            NumElements: count,
            StructureByteStride: 0,
            Flags: D3D12_BUFFER_SRV_FLAG_RAW,
        };
    }
    let element = element_size(&desc);
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { &mut desc.Anonymous.Buffer };
    if window.is_none() {
        if element == 0 || offset % element != 0 {
            once!(
                offset,
                element,
                "buffer view not on an element of its host copy"
            );
            return None;
        }
        buffer.FirstElement += offset / element;
    }
    let (first, count, stride) = (buffer.FirstElement, buffer.NumElements, buffer.StructureByteStride);
    let raw = buffer.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0;
    let width = shadow.width();
    if !buffer_view_ok(desc.Format, first, count, stride, raw, width) {
        REFUSED_VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        once!(
            format = desc.Format.0,
            first,
            count,
            stride,
            raw,
            width,
            "buffer view the host would refuse left null"
        );
        return None;
    }
    // The console has no component mapping; one the host does not know is the default's.
    if desc.Shader4ComponentMapping != D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING {
        desc.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    }
    let host = host()?;
    // SAFETY: a live buffer and a slot of our heap.
    unsafe {
        host.device
            .CreateShaderResourceView(&shadow.buffer, Some(&desc), at)
    };
    if let Some(twin) = twin {
        let window = twin_window(desc.Format, first, count, stride, raw, width);
        if let Some((first, count, by)) = window {
            desc.Format = DXGI_FORMAT_R32_TYPELESS;
            desc.Anonymous.Buffer = D3D12_BUFFER_SRV {
                FirstElement: first,
                NumElements: count,
                StructureByteStride: 0,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
            };
            // SAFETY: a live buffer and a slot of our heap.
            let start = unsafe {
                host.device
                    .CreateShaderResourceView(&shadow.buffer, Some(&desc), twin);
                shadow.buffer.GetGPUVirtualAddress() + first * 4
            };
            if by > 0 && !(staged(false, 1).is_some_and(|s| s.ptr == twin.ptr) && move_raw(twin, start, count.saturating_mul(4), by)) {
                TWINS[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                null_buffer_view(twin);
            }
        } else {
            null_buffer_view(twin);
        }
    }
    Some(Some(shadow.buffer.clone()))
}

/// An unordered access view of title buffer memory at `address` (`len`
/// bytes) on its host copy, as [`buffer_srv`]; false if the copy cannot be
/// written by shaders (upload memory).
/// shortcut: what shaders write stays in the host copy; title memory (and
/// so the CPU, and copies run on the CPU) does not see it.
fn buffer_uav(
    address: u64,
    len: u64,
    mut desc: D3D12_UNORDERED_ACCESS_VIEW_DESC,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    twin: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
) -> Option<Kept> {
    let unit = {
        // SAFETY: a buffer view's union member.
        let b = unsafe { desc.Anonymous.Buffer };
        if b.StructureByteStride > 0 {
            u64::from(b.StructureByteStride)
        } else if b.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0 {
            4
        } else {
            crate::resource::element(desc.Format.0 as u32).map_or(0, |(bytes, _)| bytes)
        }
    };
    // SAFETY: a buffer view's union member.
    let own = unsafe { &mut desc.Anonymous.Buffer };
    let start = address.checked_add(own.FirstElement.checked_mul(unit)?)?;
    let bytes=u64::from(own.NumElements).checked_mul(unit)?;
    let len=crate::shadow::stage66_view_extent(address,len,start,bytes);
    let mut shadow = crate::shadow::find(address, len)?;
    let kind = (own.StructureByteStride, own.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0, desc.Format.0 as u32);
    let home = view_home(shadow.clone(), start, bytes, kind, false);
    let mut address = address;
    if !std::sync::Arc::ptr_eq(&home, &shadow) {
        // Its own bytes: it begins where they do.
        (shadow, address) = (home, start);
        own.FirstElement = 0;
    }
    // SAFETY: a live buffer.
    let flags = unsafe { shadow.buffer.GetDesc() }.Flags;
    if flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 == 0 {
        once!("unordered access to a buffer whose host copy shaders cannot write");
        return None;
    }
    // SAFETY: a buffer view's union member.
    let buffer = unsafe { &mut desc.Anonymous.Buffer };
    let element = if buffer.StructureByteStride > 0 {
        u64::from(buffer.StructureByteStride)
    } else if buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0 {
        4
    } else {
        crate::resource::element(desc.Format.0 as u32).map_or(0, |(bytes, _)| bytes)
    };
    let offset = shadow.offset(address);
    // A structured view as a raw view of the same bytes (see `raw_window`).
    let window = (desc.Format == DXGI_FORMAT_UNKNOWN)
        .then(|| raw_window(offset, buffer.FirstElement, buffer.NumElements, buffer.StructureByteStride))
        .flatten();
    if let Some((first, count)) = window {
        buffer.FirstElement = first;
        buffer.NumElements = count;
        buffer.StructureByteStride = 0;
        buffer.Flags = D3D12_BUFFER_UAV_FLAG_RAW;
    } else {
        if element == 0 || offset % element != 0 {
            once!(offset, element, "unordered buffer view not on an element of its host copy");
            return None;
        }
        buffer.FirstElement += offset / element;
    }
    buffer.CounterOffsetInBytes = 0;
    let (first, count, stride) = (buffer.FirstElement, buffer.NumElements, buffer.StructureByteStride);
    let raw = buffer.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0;
    if window.is_some() {
        // (Left out at first: every structured unordered access view was then
        // refused by `buffer_view_ok` and left null, runs 15 and 16.)
        desc.Format = DXGI_FORMAT_R32_TYPELESS;
    }
    // SAFETY: a live buffer.
    let width = shadow.width();
    if !buffer_view_ok(desc.Format, first, count, stride, raw, width) {
        REFUSED_VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        once!(
            format = desc.Format.0,
            first,
            count,
            stride,
            raw,
            width,
            "unordered buffer view the host would refuse left null"
        );
        return None;
    }
    let host = host()?;
    // SAFETY: a live buffer and a slot of our heap.
    unsafe {
        host.device
            .CreateUnorderedAccessView(&shadow.buffer, None::<&ID3D12Resource>, Some(&desc), at)
    };
    if let Some(twin) = twin {
        let window = twin_window(desc.Format, first, count, stride, raw, width);
        if let Some((first, count, by)) = window {
            desc.Format = DXGI_FORMAT_R32_TYPELESS;
            desc.Anonymous.Buffer = D3D12_BUFFER_UAV {
                FirstElement: first,
                NumElements: count,
                StructureByteStride: 0,
                CounterOffsetInBytes: 0,
                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
            };
            // SAFETY: a live buffer and a slot of our heap.
            let start = unsafe {
                host.device
                    .CreateUnorderedAccessView(&shadow.buffer, None::<&ID3D12Resource>, Some(&desc), twin);
                shadow.buffer.GetGPUVirtualAddress() + first * 4
            };
            if by > 0 && !(staged(false, 1).is_some_and(|s| s.ptr == twin.ptr) && move_raw(twin, start, count.saturating_mul(4), by)) {
                TWINS[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                null_buffer_view(twin);
            }
        } else {
            null_buffer_view(twin);
        }
    }
    Some(Some(shadow.buffer.clone()))
}

/// Whether the host can make a shader (or unordered access) view of
/// `texture` in `format` (none: the texture's own). The console allows any
/// view; the host refuses (and removes the device for) views without the
/// resource's permission, of typed depth, and in another format than a
/// typed resource's. A view of a typed texture in another format of its
/// family takes the texture's format.
/// shortcut: such a view (sRGB of UNORM, say) reads without its
/// conversion; cast with castable formats if colors come out wrong.
fn fits(texture: &ID3D12Resource, mut format: Option<&mut DXGI_FORMAT>, unordered: bool) -> bool {
    use crate::resource::{DEPTH_FORMATS, family};
    // SAFETY: a live resource.
    let d = unsafe { texture.GetDesc() };
    let allowed = if unordered {
        d.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 != 0
    } else {
        d.Flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0 == 0
    };
    let own = d.Format.0 as u32;
    if !allowed || DEPTH_FORMATS.iter().any(|&(typed, _)| typed == own) {
        if unordered {
            crate::resource::DEPTH_UNORDERED[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        once!(
            unordered,
            format = own,
            flags = d.Flags.0,
            "view the host does not allow"
        );
        return false;
    }
    // Every family has more than one format, its typeless one first.
    let typeless = family(own) == own && family(own + 1) == own;
    if let Some(format) = format.as_deref_mut()
        && unordered
        && let Some(&(_, linear)) = crate::resource::SRGB
            .iter()
            .find(|&&(s, _)| s == format.0 as u32)
    {
        format.0 = linear as i32;
    }
    let view = format.as_ref().map_or(0, |f| f.0 as u32);
    if view == 0 {
        return !typeless;
    }
    // A view of a target whose format the host refuses, in the title's
    // format: in the stand-in the host copy has.
    if view != own && crate::resource::target_format(view) == own {
        if let Some(format) = format {
            *format = d.Format;
        }
        return true;
    }
    if family(view) != family(own) {
        once!(view, own, "view format of another family");
        return false;
    }
    if let Some(format) = format
        && !typeless
    {
        crate::resource::note_cast(
            if unordered { "unordered access" } else { "shader resource" },
            own,
            view,
        );
        *format = d.Format;
    }
    true
}

/// The title's unordered access view of a depth texture, as a view of the
/// texture's colour twin `twin` ([`crate::resource::Twin`]): the same mip
/// and slices, in the colour format of the twin's family for a depth or
/// typeless format (R16_UNORM for 16-bit depth, R32_FLOAT for 32-bit; the
/// bits are the same). Without a description: mip 0 of every slice.
/// The twin of a stencil plane (R8) stands for the views of that plane
/// only, which become R8_UINT views of its one plane; `None` for a view of
/// the depth plane, which the twin does not stand for. The depth plane has
/// a twin of its own, viewed as a depth texture's without stencil: a view
/// in the format of the depth plane of a depth-stencil format (21, 46)
/// takes the twin's colour format too.
fn twin_uav(
    twin: &ID3D12Resource,
    desc: Option<&D3D12_UNORDERED_ACCESS_VIEW_DESC>,
) -> Option<D3D12_UNORDERED_ACCESS_VIEW_DESC> {
    // SAFETY: a live resource.
    let d = unsafe { twin.GetDesc() };
    let mut desc = desc.cloned().unwrap_or_else(|| {
        let mut all = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        if d.DepthOrArraySize > 1 {
            all.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2DARRAY;
            all.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_UAV {
                ArraySize: u32::from(d.DepthOrArraySize),
                ..Default::default()
            };
        }
        all
    });
    // A stencil plane's twin (R8 typeless, 60): the title's view is of the
    // stencil plane if it names plane 1 or a stencil view format (22, 47).
    if d.Format.0 == 60 {
        let mut plane = 0;
        match desc.ViewDimension {
            D3D12_UAV_DIMENSION_TEXTURE2D => {
                // SAFETY: the member the dimension names.
                let mut view = unsafe { desc.Anonymous.Texture2D };
                plane = std::mem::take(&mut view.PlaneSlice);
                desc.Anonymous.Texture2D = view;
            }
            D3D12_UAV_DIMENSION_TEXTURE2DARRAY => {
                // SAFETY: the member the dimension names.
                let mut view = unsafe { desc.Anonymous.Texture2DArray };
                plane = std::mem::take(&mut view.PlaneSlice);
                desc.Anonymous.Texture2DArray = view;
            }
            _ => {}
        }
        if plane != 1 && !matches!(desc.Format.0, 22 | 47) {
            return None;
        }
        desc.Format.0 = 62;
        return Some(desc);
    }
    // None, typeless and depth formats (R16: 0, 53, 55; R32: 0, 39, 40),
    // and those of a depth-stencil format's depth plane (19 to 21, 44 to
    // 46), for the twin of such a plane.
    desc.Format.0 = match (desc.Format.0, d.Format.0) {
        (0 | 53 | 55 | 19..=21 | 44..=46, 53) => 56,
        (0 | 39 | 40 | 19..=21 | 44..=46, 39) => 41,
        (other, _) => other,
    };
    Some(desc)
}

/// The bytes of the host's constant buffer view for a title's of `size`:
/// whole 256s, and at most the 64 KiB a shader can index. The host removes
/// the device for a larger view, and the title's heap holds such sizes in
/// slots it does not use.
fn constant_bytes(size: u32) -> u32 {
    const LARGEST: u32 = 64 << 10;
    size.min(LARGEST).next_multiple_of(256)
}

/// Makes the host descriptor for `view` at `at`: the host resource it
/// views, or `None` if it cannot.
fn make(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Option<Kept> {
    make_twinned(view, at, None)
}

/// [`make`]; `twin`: where the raw twin of a buffer view goes
/// ([`raw_twins`]; a constant buffer's is the same view again, other views
/// have none).
fn make_twinned(
    view: &View,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
    twin: Option<D3D12_CPU_DESCRIPTOR_HANDLE>,
) -> Option<Kept> {
    let host = host()?;
    let device = &host.device;
    match view {
        &View::Constant(address, size) => {
            let shadow = crate::shadow::find(address, u64::from(size))?;
            let gpu = shadow.gpu(address);
            if gpu % 256 != 0 {
                once!(
                    address = format_args!("{address:#x}"),
                    "constant buffer not 256-byte aligned on the host"
                );
                return None;
            }
            let desc = D3D12_CONSTANT_BUFFER_VIEW_DESC {
                BufferLocation: gpu,
                SizeInBytes: constant_bytes(size),
            };
            // SAFETY: slots of our heap; the range lies in the host copy.
            unsafe {
                device.CreateConstantBufferView(Some(&desc), at);
                if let Some(twin) = twin {
                    device.CreateConstantBufferView(Some(&desc), twin);
                }
            }
            Some(Some(shadow.buffer.clone()))
        }
        View::Shader(resource, desc) => {
            let resource = *resource as crate::object::This;
            if let Some(copy) = crate::resource::host_copy(resource) {
                let texture = &copy.texture;
                // The title's views of textures with a stencil plane, as it
                // describes them (format, dimension, component mapping, a
                // pad, then first level, levels, plane): each distinct one
                // once. They say how its shaders read the stencil plane
                // (the lighting takes each pixel's material class and its
                // "inside a room" bit from it).
                #[cfg(feature = "diagnostics")]
                {
                    // SAFETY: a live resource.
                    let own = unsafe { texture.GetDesc() }.Format.0;
                    if matches!(own, 19..=22 | 44..=47) {
                        static SEEN: Mutex<Vec<(i32, Option<[u32; 10]>)>> = Mutex::new(Vec::new());
                        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                        if seen.len() < 64 && !seen.contains(&(own, *desc)) {
                            seen.push((own, *desc));
                            tracing::info!(
                                ?resource,
                                texture_format = own,
                                view = ?desc,
                                "shader view of a depth-stencil texture"
                            );
                        }
                    }
                }
                let mut desc = desc.as_ref().map(srv_desc);
                if !fits(texture, desc.as_mut().map(|d| &mut d.Format), false) {
                    return None;
                }
                // Levels on demand (`crate::tiles`): a texture made level by
                // level is shown from the first level that is the title's
                // and has memory, if the title's view starts before it (a
                // level without memory reads zeros: a black texture). The
                // title's own view mostly starts there already.
                // And a texture not all mapped yet is shown from its first
                // whole level (`crate::resource::show_whole_from`).
                let first = crate::resource::first_shown(resource).unwrap_or(0).max(crate::resource::shown_whole_from(resource));
                if first > 0 {
                    // SAFETY: a live resource.
                    let own = unsafe { texture.GetDesc() };
                    // The texture's own view (the title gave none): all of it.
                    let whole = D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: own.Format,
                        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                        Shader4ComponentMapping: 5768,
                        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Texture2D: D3D12_TEX2D_SRV {
                                MostDetailedMip: 0,
                                MipLevels: u32::MAX,
                                PlaneSlice: 0,
                                ResourceMinLODClamp: 0.0,
                            },
                        },
                    };
                    // (In the title's levels: a host copy that begins at a later
                    // level has that many fewer, and is counted from below.)
                    crate::tiles::show_from(desc.get_or_insert(whole), first, u32::from(own.MipLevels) + copy.base);
                }
                if copy.base > 0
                    && let Some(desc) = &mut desc
                {
                    // SAFETY: a plain query of a live texture.
                    let levels = u32::from(unsafe { texture.GetDesc() }.MipLevels);
                    from_base(desc, copy.base, levels);
                }
                // SAFETY: a live texture and a slot of our heap.
                unsafe {
                    device.CreateShaderResourceView(
                        texture,
                        desc.as_ref().map(std::ptr::from_ref),
                        at,
                    )
                };
                Some(Some(texture.clone()))
            } else if let (Some((data, len)), Some(desc)) =
                (crate::resource::buffer_bytes(resource), desc)
            {
                buffer_srv(data as u64, len, srv_desc(desc), at, twin)
            } else {
                None
            }
        }
        View::Unordered(resource, _counter, desc) => {
            let resource = *resource as crate::object::This;
            let Some(texture) = crate::resource::host_resource(resource) else {
                return match (crate::resource::buffer_bytes(resource), desc) {
                    (Some((data, len)), Some(desc)) => {
                        buffer_uav(data as u64, len, uav_desc(desc), at, twin)
                    }
                    _ => None,
                };
            };
            // The first such views of depth textures are logged as the
            // title describes them (format, dimension, then mip, slices and
            // plane): they say which planes shaders write, and as what.
            if crate::resource::depth_and_unordered(resource) {
                static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                if LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 512 {
                    tracing::info!(
                        ?resource,
                        view = ?desc,
                        "unordered access view of a depth texture"
                    );
                }
            }
            let mut desc = desc.as_ref().map(uav_desc);
            // A depth texture's unordered access is its colour twin's: the
            // host gives a depth texture none.
            let twin = crate::resource::twin_resource(resource)
                .and_then(|twin| Some((twin, twin_uav(twin, desc.as_ref())?)))
                // A view of the depth plane of a texture with a stencil
                // plane: of that plane's own twin.
                .or_else(|| {
                    let twin = crate::resource::twin_plane_resource(resource)?;
                    Some((twin, twin_uav(twin, desc.as_ref())?))
                });
            let texture = match twin {
                Some((twin, view)) => {
                    desc = Some(view);
                    twin
                }
                None => texture,
            };
            if !fits(texture, desc.as_mut().map(|d| &mut d.Format), true) {
                return None;
            }
            // SAFETY: a live texture and a slot of our heap.
            unsafe {
                device.CreateUnorderedAccessView(
                    texture,
                    None::<&ID3D12Resource>,
                    desc.as_ref().map(std::ptr::from_ref),
                    at,
                )
            };
            Some(Some(texture.clone()))
        }
        View::Sampler(words) => {
            // SAFETY: 13 words in the host's layout.
            let desc = unsafe {
                std::ptr::from_ref(words)
                    .cast::<D3D12_SAMPLER_DESC>()
                    .read_unaligned()
            };
            // SAFETY: a slot of our sampler heap.
            unsafe { device.CreateSampler(&desc, at) };
            Some(None)
        }
        View::ConsoleSampler(words) => {
            let desc = crate::sampler::console(words);
            // SAFETY: a slot of our sampler heap.
            unsafe { device.CreateSampler(&desc, at) };
            Some(None)
        }
        View::Placed(unordered, resource, desc) => {
            if let Some(view) = placed_texture(view) {
                return make(&view, at);
            }
            const BUFFER: u32 = 1;
            if resource[0] != BUFFER {
                let at = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                if *unordered || at != 0 {
                    // shortcut: unordered access to a texture the title placed
                    // itself is not mirrored; give it a resource as shader
                    // views of such textures get when a dispatch writes one.
                    // Each texture is said once (the first 64), with how many times
                    // such a view was asked for so far: what shaders write through
                    // them is lost.
                    static SAID: Mutex<std::collections::BTreeSet<u64>> = Mutex::new(std::collections::BTreeSet::new());
                    static TIMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                    let times = TIMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
                    if (said.len() < 64 && said.insert(at)) || times.is_power_of_two() {
                        tracing::warn!(
                            address = format_args!("{at:#x}"),
                            unordered = *unordered,
                            times,
                            "placed texture view not mirrored (null): resource {resource:?}, view {:?}",
                            &desc[..10]
                        );
                    }
                }
                return None;
            }
            // The resource description's width, after the alignment.
            let len = u64::from(resource[4]) | u64::from(resource[5]) << 32;
            let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
            let words: &[u32; 10] = desc[..10].try_into().unwrap_or(&[0; 10]);
            // An empty title buffer: nothing to view, and no host copy to
            // look for (#70: such views were in flight at device removals).
            if len == 0 {
                return None;
            }
            if *unordered {
                buffer_uav(address, len, uav_desc(words), at, twin)
            } else {
                buffer_srv(address, len, srv_desc(words), at, twin)
            }
        }
    }
}

/// The view `desc` of a texture, of a host copy of its levels from `base`
/// on (`crate::resource::held_only`, or made small for want of room:
/// `crate::resource::make_small`), which has `levels` levels. What it shows
/// of larger ones is left out: a view that starts above the copy starts at
/// its level 0 and shows as many levels fewer, never more than the copy
/// has (a view past them the host refuses, and the slot read nothing). Of a
/// 2D view or a 2D array view (the title views 2D textures either way).
fn from_base(desc: &mut D3D12_SHADER_RESOURCE_VIEW_DESC, base: u32, levels: u32) {
    let levels = levels.max(1);
    let shift = |most: &mut u32, mips: &mut u32, min_lod: &mut f32| {
        let lost = base.saturating_sub(*most);
        *most = most.saturating_sub(base).min(levels - 1);
        if *mips != u32::MAX {
            *mips = mips.saturating_sub(lost).max(1).min(levels - *most);
        }
        *min_lod = (*min_lod - base as f32).max(0.0);
    };
    match desc.ViewDimension {
        D3D12_SRV_DIMENSION_TEXTURE2D => {
            // SAFETY: the member its dimension says.
            let t = unsafe { &mut desc.Anonymous.Texture2D };
            shift(&mut t.MostDetailedMip, &mut t.MipLevels, &mut t.ResourceMinLODClamp);
        }
        D3D12_SRV_DIMENSION_TEXTURE2DARRAY => {
            // SAFETY: the member its dimension says.
            let t = unsafe { &mut desc.Anonymous.Texture2DArray };
            shift(&mut t.MostDetailedMip, &mut t.MipLevels, &mut t.ResourceMinLODClamp);
        }
        _ => {}
    }
}

/// Writes of a slot with another view of the placed texture it showed,
/// since the start: the slot kept showing the old view.
pub(crate) static KEPT_VIEWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether a slot written with another view of the placed texture it
/// shows keeps showing the old one until the new is made;
/// `VICTORY_KEEP_VIEWS=0` makes it null at once, as before.
fn keep_views() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_KEEP_VIEWS").is_none_or(|v| v != "0"))
}

/// Diagnostics, `VICTORY_TEXTURE_AGES=1` (off; a flag read per event
/// otherwise; counted per thread and added up once a second, so that it
/// costs the list translators little): every 5 s, how long slots that showed the neutral texture
/// waited for their new one (frames from the slot's write to the texture
/// shown, a histogram), the neutral events by what the slot showed before,
/// and of those whose old and new views are of other dimensions, which
/// dimensions (the view's dimension number; 0: a buffer or not known).
mod ages {
    use super::{Kin, View, kin};
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    pub(super) fn on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_AGES").is_some_and(|v| v == "1"))
    }

    /// Frames waited, by bucket: 0, 1, 2, 3-4, 5-8, 9-16, 17-32, 33-64,
    /// 65-128, more.
    const BUCKETS: [&str; 10] = ["0", "1", "2", "3-4", "5-8", "9-16", "17-32", "33-64", "65-128", ">128"];
    static WAITED: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
    /// Neutral events by what the slot showed before: nothing, the same
    /// texture or one moved, another size, another texture of the same
    /// dimension, another dimension.
    const BEFORE: [&str; 5] = ["nothing", "same or moved", "another size", "another texture", "another dimension"];
    static NEUTRAL_BY: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
    /// Host copies made: of a title texture for the first time, of one that
    /// had a copy before (ours let go or replaced by one with more levels),
    /// and of a new title texture at memory another had (the title made it
    /// again).
    const MADE: [&str; 3] = ["first", "again (ours)", "new object, same memory (the title's)"];
    static MADE_BY: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

    /// The counts a thread keeps (waited, before, made) until it adds them to
    /// the shared ones, at most once a second: the list translators would
    /// otherwise all write the same counters at every event.
    #[derive(Default)]
    struct Local {
        waited: [u64; 10],
        before: [u64; 5],
        made: [u64; 3],
        flushed: u64,
    }

    thread_local! {
        static LOCAL: std::cell::RefCell<Local> = std::cell::RefCell::new(Local::default());
    }

    /// Counts into the thread's own, added to the shared ones once a second.
    fn count(add: impl FnOnce(&mut Local)) {
        LOCAL.with_borrow_mut(|l| {
            add(l);
            let now = crate::host::now_ms();
            if now >= l.flushed + 1000 {
                l.flushed = now;
                for (n, a) in WAITED.iter().zip(&mut l.waited) {
                    if *a != 0 {
                        n.fetch_add(std::mem::take(a), Relaxed);
                    }
                }
                for (n, a) in NEUTRAL_BY.iter().zip(&mut l.before) {
                    if *a != 0 {
                        n.fetch_add(std::mem::take(a), Relaxed);
                    }
                }
                for (n, a) in MADE_BY.iter().zip(&mut l.made) {
                    if *a != 0 {
                        n.fetch_add(std::mem::take(a), Relaxed);
                    }
                }
            }
        });
    }

    /// The title textures seen made, and the last one made at each address,
    /// in 64 parts by address (a lock each, not one for all).
    type Seen = (std::collections::HashSet<usize>, std::collections::HashMap<u64, usize>);
    static SEEN: [std::sync::Mutex<Option<Seen>>; 64] = [const { std::sync::Mutex::new(None) }; 64];

    pub(super) fn made(this: usize, address: u64) {
        if !on() {
            return;
        }
        // (By address: a texture made again is made at its own address, and
        // a new object at an old address lands in the part that knew it.)
        let part = ((address >> 16) as usize).wrapping_mul(0x9e37_79b9) >> 26 & 63;
        let class = {
            let mut seen = SEEN[part].lock().unwrap_or_else(|e| e.into_inner());
            let (objects, at) = seen.get_or_insert_with(Default::default);
            if objects.len() > 1 << 16 {
                objects.clear();
                at.clear();
            }
            let class = if !objects.insert(this) {
                1
            } else if at.get(&address).is_some_and(|&other| other != this) {
                2
            } else {
                0
            };
            at.insert(address, this);
            class
        };
        count(|l| l.made[class] += 1);
    }

    /// The highest title view slot written or read through a table since the
    /// start, and the title's share of the host heap (slots at or past it
    /// read the null slot): the headroom, on cards whose heap is capped.
    static HIGHEST: AtomicU64 = AtomicU64::new(0);
    static SHARE: AtomicU64 = AtomicU64::new(0);

    pub(super) fn slot(index: u32, share: u32, sampler: bool) {
        // Loads first: written only when the highest rises or the share
        // changes, not at every mirrored slot by every list translator.
        if !sampler && on() {
            if u64::from(index) > HIGHEST.load(Relaxed) {
                HIGHEST.fetch_max(u64::from(index), Relaxed);
            }
            if SHARE.load(Relaxed) != u64::from(share) {
                SHARE.store(u64::from(share), Relaxed);
            }
        }
    }

    /// Title view slots in written pages that lie wholly past the host heap's
    /// share (the heap sync cuts them off: their slots are our per-draw tables),
    /// since the last line, and the highest such slot since the start. A page
    /// that straddles the share is not counted (its writes may all be below).
    static PAST: AtomicU64 = AtomicU64::new(0);
    static PAST_HIGHEST: AtomicU64 = AtomicU64::new(0);

    pub(super) fn past(n: u64, highest: u64) {
        if on() {
            PAST.fetch_add(n, Relaxed);
            if highest > PAST_HIGHEST.load(Relaxed) {
                PAST_HIGHEST.fetch_max(highest, Relaxed);
            }
        }
    }

    /// Of "another dimension": (old, new) dimension pairs.
    static PAIRS: std::sync::Mutex<Vec<((u32, u32), u64)>> = std::sync::Mutex::new(Vec::new());

    fn bucket(frames: u64) -> usize {
        match frames {
            0..=2 => frames as usize,
            3..=4 => 3,
            5..=8 => 4,
            9..=16 => 5,
            17..=32 => 6,
            33..=64 => 7,
            65..=128 => 8,
            _ => 9,
        }
    }

    /// The dimension a shader reading `view` sees (0: a buffer, or not known).
    fn dimension(view: &View) -> u32 {
        match view {
            View::Placed(false, resource, desc) if resource[0] != 1 => desc[1],
            View::Shader(r, Some(desc)) if crate::resource::buffer_bytes(*r as crate::object::This).is_none() => desc[1],
            _ => 0,
        }
    }

    /// A slot written with `new` shows the neutral texture until it is made;
    /// it showed `old`.
    pub(super) fn neutral(old: Option<&View>, new: &View) {
        if !on() {
            return;
        }
        let class = match old.map(|old| kin(old, new)) {
            None => 0,
            Some(Kin::Same | Kin::Moved) => 1,
            Some(Kin::Sized) => 2,
            Some(Kin::Other) => 3,
            Some(Kin::None) => 4,
        };
        count(|l| l.before[class] += 1);
        if class == 4
            && let Some(old) = old
        {
            let pair = (dimension(old), dimension(new));
            let mut pairs = PAIRS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((_, n)) = pairs.iter_mut().find(|(p, _)| *p == pair) {
                *n += 1;
            } else if pairs.len() < 64 {
                pairs.push((pair, 1));
            }
        }
    }

    /// A slot that showed the neutral texture shows its new one, `frames`
    /// after its write.
    pub(super) fn shown(frames: u64) {
        if on() {
            count(|l| l.waited[bucket(frames)] += 1);
        }
    }

    /// Every 5 s: the counts since the last line.
    pub(super) fn line() {
        if !on() {
            return;
        }
        static AT: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms();
        let at = AT.load(Relaxed);
        if now < at + 5000 || AT.compare_exchange(at, now, Relaxed, Relaxed).is_err() {
            return;
        }
        let waited: Vec<String> =
            WAITED.iter().zip(BUCKETS).map(|(n, b)| format!("{b}: {}", n.swap(0, Relaxed))).collect();
        let before: Vec<String> =
            NEUTRAL_BY.iter().zip(BEFORE).map(|(n, b)| format!("{b} {}", n.swap(0, Relaxed))).collect();
        let made: Vec<String> = MADE_BY.iter().zip(MADE).map(|(n, b)| format!("{b} {}", n.swap(0, Relaxed))).collect();
        let mut pairs = std::mem::take(&mut *PAIRS.lock().unwrap_or_else(|e| e.into_inner()));
        pairs.sort_unstable_by_key(|&(_, n)| std::cmp::Reverse(n));
        let pairs: Vec<String> = pairs.iter().take(8).map(|((a, b), n)| format!("{a}->{b} x{n}")).collect();
        tracing::info!(
            "texture ages (VICTORY_TEXTURE_AGES), the last 5 s: slots shown after the neutral texture, by frames from their write: {}; neutral texture given, by what the slot showed before: {}; of another dimension, old->new dimension: {}; host copies made: {}; highest title view slot since the start {} of a share of {} (the heap sync cuts written ranges at the share, so that one counts the cut); title view slots in written pages wholly past the share, the last 5 s: {}, the highest since the start {}",
            waited.join(", "),
            before.join(", "),
            if pairs.is_empty() { "none".to_string() } else { pairs.join(", ") },
            made.join(", "),
            HIGHEST.load(Relaxed),
            SHARE.load(Relaxed),
            PAST.swap(0, Relaxed),
            PAST_HIGHEST.load(Relaxed)
        );
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn buckets_cover_the_frames() {
            let b = super::bucket;
            assert_eq!([b(0), b(1), b(2), b(3), b(4), b(5), b(8), b(9), b(16), b(17), b(32), b(33), b(64), b(65), b(128), b(129)], [
                0, 1, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9
            ]);
        }
    }
}

/// Since the last frame-rate line: title view slots in written pages past
/// the host heap's share; since the start: the highest of them, and the
/// share. Always counted ([`title_slots_past_share`]).
pub(crate) static PAST_SHARE: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// The heap sync found `n` written title view slots (records in written
/// pages, so at most this many changed) at or past the host heap's share
/// `share`, the highest `highest`. A shader that reads one reads what the
/// host heap holds there: our per-draw tables (`dynamic_slots`) up to the
/// heap's end, the null slot past it, not the title's view: wrong or empty
/// textures. Counted for the memory line. Log only. (Pages are counted
/// whole: one that only straddles the share counts its slots past it, which
/// need not hold anything; [`title_page_past_share`] says the first page
/// wholly past it.)
pub(crate) fn title_slots_past_share(n: u64, highest: u64, share: u32) {
    use std::sync::atomic::Ordering::Relaxed;
    PAST_SHARE[0].fetch_add(n, Relaxed);
    PAST_SHARE[1].fetch_max(highest, Relaxed);
    PAST_SHARE[2].store(u64::from(share), Relaxed);
}

/// The title wrote a page of view records wholly past the host heap's share (from slot `first`):
/// said once a run. 0.8.3 said it for any page that reached past the share, which every start on
/// a card with that share does at its edge, and advised a change of `VICTORY_DYNAMIC_SLOTS`, which
/// takes the slots from our per-draw tables.
pub(crate) fn title_page_past_share(first: u64, share: u32) {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::warn!(
            first,
            share,
            "the title wrote a page of view slots wholly past the host heap's share: shaders that read those slots get our per-draw tables or the null slot, not the title's view"
        )
    });
}

/// Buckets of [`PAST_BUCKETS`]: the title slots from the host heap's share
/// to the title heap's end, in 16 equal parts.
pub(crate) const PAST_PARTS: usize = 16;

/// Since the last frame-rate line, by part of the title slots past the
/// share ([`past_part`]): `[pages written, pages with a changed record,
/// records changed, of them views]`. Log only, always counted: where past
/// the share the title really writes (a region low and one at the top, or
/// all of it), before any remedy is chosen.
pub(crate) static PAST_BUCKETS: [[std::sync::atomic::AtomicU64; 4]; PAST_PARTS] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; 4] }; PAST_PARTS];

/// Since the last frame-rate line: the lowest and the highest title slot past
/// the share whose record changed (`u64::MAX`, 0: none).
pub(crate) static PAST_CHANGED: [std::sync::atomic::AtomicU64; 2] =
    [std::sync::atomic::AtomicU64::new(u64::MAX), std::sync::atomic::AtomicU64::new(0)];

/// Since the last frame-rate line: draws' and dispatches' descriptor tables
/// of title slots that reach past the line (the share, or where the adaptive
/// line has moved it: what the host heap holds for the title), and their slots (the table is
/// made in our per-draw slots from title memory all the same; what a shader
/// picks by index there it does not get).
pub(crate) static PAST_TABLES: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The part of [`PAST_BUCKETS`] title slot `slot` lies in, of the slots
/// `[share, end)`.
pub(crate) fn past_part(slot: u64, share: u64, end: u64) -> usize {
    let span = end.saturating_sub(share).max(1);
    ((slot.saturating_sub(share) * PAST_PARTS as u64 / span) as usize).min(PAST_PARTS - 1)
}

/// A record's mark for [`PAST_BUCKETS`]: 0 for a record of zeros, so a
/// record never seen and one of zeros are alike.
pub(crate) fn record_mark(record: &[u8]) -> u64 {
    record.chunks(8).enumerate().fold(0u64, |mark, (k, word)| {
        let mut w = [0u8; 8];
        w[..word.len()].copy_from_slice(word);
        mark ^ u64::from_le_bytes(w).rotate_left(17 * k as u32).wrapping_mul(0x9E37_79B9_7F4A_7C15)
    })
}

/// `n` title view slots written wholly past the host heap's share, the
/// highest `highest` ([`ages`]).
pub(crate) fn texture_slots_past_share(n: u64, highest: u64) {
    ages::past(n, highest);
}

/// A host copy of title texture `this` (at title memory `address`) was
/// made ([`ages`]).
pub(crate) fn texture_made(this: usize, address: u64) {
    ages::made(this, address);
}

/// What the texture view a slot is written with has to do with the one it
/// shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kin {
    /// A view of the same placed texture ([`same_placed_texture`]).
    Same,
    /// A texture of the same description placed elsewhere (moved, or one of
    /// its kind).
    Moved,
    /// One of the same format and shape in another size: the same texture
    /// with more or fewer levels, as a title streams it.
    Sized,
    /// A view of the same dimension, of another texture, read the same way:
    /// its format of the same family and the same component mapping, and
    /// neither texture one that is drawn into (0.8.3 took any of the same
    /// dimension, so that with `VICTORY_KEEP_SHOWN=2` a slot could go on
    /// showing a render target or a texture of another format: wrong colours
    /// while the new one loads).
    Other,
    /// A view no shader that reads the one can read.
    None,
}

impl Kin {
    /// Whether the slot goes on showing what it shows, by [`keep_shown`].
    fn kept(self, keep: u8) -> bool {
        match self {
            Kin::Same => true,
            Kin::Moved | Kin::Sized => keep >= 1,
            Kin::Other => keep >= 2,
            Kin::None => false,
        }
    }
}

/// [`Kin`] of the view `old`, which a slot shows, and `new`.
fn kin(old: &View, new: &View) -> Kin {
    /// `D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL`.
    const TARGET: u32 = 0x3;
    // (A view description's format is word 0, its component mapping word 2.)
    let read_alike = |from: &[u32], to: &[u32]| {
        crate::resource::family(crate::resource::pc_format(from[0])) == crate::resource::family(crate::resource::pc_format(to[0]))
            && from[2] == to[2]
    };
    if same_placed_texture(old, new) {
        return Kin::Same;
    }
    if let (View::Placed(false, a, from), View::Placed(false, b, to)) = (old, new) {
        if a[0] == 1 || b[0] == 1 || from[1] != to[1] {
            return Kin::None;
        }
        // (Width, 64 bits, height, depth and levels, format: words 4 to 8;
        // the flags word 12.)
        if a[0] == b[0] && a[2..13] == b[2..13] {
            return Kin::Moved;
        }
        let (wide, high) = ([a[4], b[4]].map(u64::from), [a[6], b[6]].map(u64::from));
        return if from[0] == to[0] && a[0] == b[0] && wide[0] * high[1] == wide[1] * high[0] {
            Kin::Sized
        } else if read_alike(from, to) && (a[12] | b[12]) & TARGET == 0 {
            Kin::Other
        } else {
            Kin::None
        };
    }
    // Dimension, the view's words, and whether its texture is drawn into.
    let look = |view: &View| -> Option<(u32, [u32; 3], bool)> {
        match view {
            View::Placed(false, resource, desc) if resource[0] != 1 => {
                Some((desc[1], [desc[0], desc[1], desc[2]], resource[12] & TARGET != 0))
            }
            View::Shader(r, Some(desc)) if crate::resource::buffer_bytes(*r as crate::object::This).is_none() => {
                Some((desc[1], [desc[0], desc[1], desc[2]], crate::resource::drawn_into(*r as crate::object::This)))
            }
            _ => None,
        }
    };
    match (look(old), look(new)) {
        (Some((a, from, old_target)), Some((b, to, new_target)))
            if a != 0 && a == b && read_alike(&from, &to) && !old_target && !new_target =>
        {
            Kin::Other
        }
        _ => Kin::None,
    }
}

/// Whether a slot that is written with a view of another texture goes on
/// showing the one it shows until the new one is made and its upload has run
/// (`VICTORY_KEEP_SHOWN`): 0: never, it reads as zeros, then as the neutral
/// texture; 1: one of the same kind in another place or size; 2: any of the
/// same dimension.
fn keep_shown() -> u8 {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_KEEP_SHOWN") {
        return if on { 2 } else { 0 };
    }
    static KEEP: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *KEEP.get_or_init(|| std::env::var("VICTORY_KEEP_SHOWN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1))
}

/// Slots that showed a texture and were written with a view of another,
/// since the start, by [`Kin`] (moved, sized, other, none), and those of
/// them that kept what they showed.
static REWRITTEN: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

fn rewritten(kin: Kin, kept: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    let class = match kin {
        Kin::Moved | Kin::Same => 0,
        Kin::Sized => 1,
        Kin::Other => 2,
        Kin::None => 3,
    };
    REWRITTEN[class].fetch_add(1, Relaxed);
    REWRITTEN[4].fetch_add(u64::from(kept), Relaxed);
    let n: u64 = REWRITTEN[..4].iter().map(|n| n.load(Relaxed)).sum();
    if n.is_multiple_of(5000) {
        tracing::info!(
            "slots that showed a texture and were written with another, since the start: {} of the same kind elsewhere, {} of another size, {} others, {} of another dimension; {} of them kept what they showed meanwhile (VICTORY_KEEP_SHOWN)",
            REWRITTEN[0].load(Relaxed),
            REWRITTEN[1].load(Relaxed),
            REWRITTEN[2].load(Relaxed),
            REWRITTEN[3].load(Relaxed),
            REWRITTEN[4].load(Relaxed)
        );
    }
}

/// Diagnostics: whether a texture that a slot showed until its new one came
/// holds the new one's bytes (the title moved it), by the bytes their host
/// copies were filled from: equal, different, not known.
#[cfg(feature = "diagnostics")]
fn same_bytes(old: u64, new: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    static SEEN: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];
    let view = |key: u64| view_at(key as u32, (key >> 32) as u32);
    let (Some(old), Some(new)) = (view(old), view(new)) else {
        return;
    };
    let held = |view: &View| {
        let View::Placed(false, resource, desc) = view else {
            return None;
        };
        let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
        crate::resource::texture_held(crate::resource::texture_at_made(address, resource)?)
    };
    let class = match kin(&old, &new) {
        Kin::Moved => 0,
        Kin::Same | Kin::None => return,
        _ => 3,
    };
    let which = match (held(&old), held(&new)) {
        (Some(a), Some(b)) if a == b => 0,
        (Some(a), Some(b)) if a.0 == b.0 => 1,
        _ => 2,
    };
    SEEN[class + which].fetch_add(1, Relaxed);
    let n: u64 = SEEN.iter().map(|n| n.load(Relaxed)).sum();
    if n.is_multiple_of(1000) {
        let seen: Vec<u64> = SEEN.iter().map(|n| n.load(Relaxed)).collect();
        tracing::info!(
            "slots that went on showing another texture until the new one came, since the start: of one of the same kind elsewhere {} had the new one's bytes, {} others, {} not known; of others {}, {}, {}",
            seen[0], seen[1], seen[2], seen[3], seen[4], seen[5]
        );
    }
}

/// For `crate::popwatch`, since the start: slots made null as they were
/// written with another texture, such that kept the old one, slots given the
/// neutral texture, slots made null as their memory was another's.
#[cfg(feature = "diagnostics")]
pub(crate) fn pop_causes() -> [u64; 4] {
    use std::sync::atomic::Ordering::Relaxed;
    let all: u64 = REWRITTEN[..4].iter().map(|n| n.load(Relaxed)).sum();
    let kept = REWRITTEN[4].load(Relaxed);
    [all.saturating_sub(kept), kept, LATE[3].load(Relaxed), STALE[0].load(Relaxed)]
}

/// Whether a slot already made from its record is told so without the lock
/// (`VICTORY_QUICK_MIRROR=0`: with it, as before).
fn quick_mirror() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_QUICK_MIRROR").is_none_or(|v| v != "0"))
}

/// The records last seen of a heap, held ([`HostHeap::copied_begin`]).
pub(crate) struct Copied<'a> {
    at: *mut u8,
    len: usize,
    step: usize,
    _held: std::sync::MutexGuard<'a, Vec<u8>>,
}

// SAFETY: the bytes are reached through `changes` alone, whose callers take
// parts apart from one another; the guard stays with the thread that has it.
unsafe impl Sync for Copied<'_> {}

impl Copied<'_> {
    /// The slots of `records` (as the title has them now, from slot `first`
    /// on) that are not the ones last seen, which they are from here on.
    /// (`records`: as the caller read them, through the kernel, which fails on
    /// a page the title unmapped meanwhile where a read in place would fault:
    /// the title unmaps heap pages too.)
    ///
    /// # Safety
    /// No other call beside this one has any of these slots.
    pub(crate) unsafe fn changes(&self, first: u32, records: &[u8], out: &mut Vec<u32>) {
        let at = first as usize * self.step;
        let end = (at + records.len()).min(self.len);
        if at >= end {
            return;
        }
        // SAFETY: within the records held; the caller's slots alone.
        let last = unsafe { std::slice::from_raw_parts_mut(self.at.add(at), end - at) };
        changed_records(last, &records[..end - at], self.step, first, out);
    }

    /// As [`Copied::changes`] for the `count` records of title memory at
    /// `title` (slot `first` on), 32 bytes each, read where they are, each
    /// once ([`crate::safecopy::changed`]); `bits` is room. False when a page
    /// of them could not be read: those before it are done, the others
    /// stay as last seen.
    ///
    /// # Safety
    /// As [`Copied::changes`]; `title` is title memory (read by a copy that
    /// fails where a page is not there).
    pub(crate) unsafe fn changes_in_place(&self, first: u32, title: *const u8, count: usize, bits: &mut Vec<u64>, out: &mut Vec<u32>) -> bool {
        let at = first as usize * self.step;
        let count = count.min(self.len.saturating_sub(at) / 32);
        if self.step != 32 || count == 0 {
            return true;
        }
        bits.clear();
        bits.resize(count.div_ceil(64), 0);
        // SAFETY: within the records held; the caller's slots alone.
        let whole = unsafe { crate::safecopy::changed(title, self.at.add(at), count, bits) };
        for (n, &word) in bits.iter().enumerate() {
            let mut word = word;
            while word != 0 {
                out.push(first + (n * 64) as u32 + word.trailing_zeros());
                word &= word - 1;
            }
        }
        whole
    }

    /// The `count` records last seen from slot `first` on (fewer where the
    /// heap ends).
    ///
    /// # Safety
    /// As [`Copied::changes`]: no other call beside this one has any of
    /// these slots.
    pub(crate) unsafe fn seen(&self, first: u32, count: usize) -> &[u8] {
        let at = (first as usize * self.step).min(self.len);
        let len = (count * self.step).min(self.len - at);
        // SAFETY: within the records held; the caller's slots alone.
        unsafe { std::slice::from_raw_parts(self.at.add(at), len) }
    }
}

/// The records (`step` bytes each, the first is slot `first`) that differ
/// between `last` and `records` (of one length) go into `out` and `last`.
/// Most of a changed page is as it was: it is looked at sixteen records at a
/// time.
fn changed_records(last: &mut [u8], records: &[u8], step: usize, first: u32, out: &mut Vec<u32>) {
    const AT_A_TIME: usize = 16;
    let block = AT_A_TIME * step;
    for (b, (old, new)) in last.chunks_mut(block).zip(records.chunks(block)).enumerate() {
        if old == new {
            continue;
        }
        for (n, (old, new)) in old.chunks_exact_mut(step).zip(new.chunks_exact(step)).enumerate() {
            if old != new {
                old.copy_from_slice(new);
                out.push(first + (b * AT_A_TIME + n) as u32);
            }
        }
    }
}

#[cfg(test)]
mod changed_records_tests {
    use super::changed_records;

    #[test]
    fn changed_records_are_those_that_differ_one_by_one() {
        for (step, count) in [(32usize, 128usize), (32, 2048), (16, 77), (32, 5), (32, 17)] {
            let mut seed = 7u64;
            let mut random = move || {
                seed = seed.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(0x1405_7B7E_F767_814F);
                (seed >> 33) as usize
            };
            let mut last: Vec<u8> = (0..step * count).map(|_| random() as u8).collect();
            let mut now = last.clone();
            let mut differ = Vec::new();
            for slot in 0..count {
                if random() % 9 == 0 {
                    now[slot * step + random() % step] ^= 1 + (random() % 255) as u8;
                    differ.push(1000 + slot as u32);
                }
            }
            let mut out = Vec::new();
            changed_records(&mut last, &now, step, 1000, &mut out);
            assert_eq!(out, differ);
            assert_eq!(last, now);
            out.clear();
            changed_records(&mut last, &now, step, 1000, &mut out);
            assert!(out.is_empty());
        }
    }
}

/// Whether both are shader views of one texture the title placed in
/// memory: the same address and the same resource description, whatever
/// part of it each shows.
fn same_placed_texture(a: &View, b: &View) -> bool {
    match (a, b) {
        (View::Placed(false, resource, desc), View::Placed(false, other, other_desc)) => {
            // (Words 1 and 13 are the filler of the description's layout, not
            // part of what a texture is: `crate::resource::texture_at`.)
            let same = |from: usize, to: usize| resource[from..to] == other[from..to];
            resource[0] != 1 && resource[0] == other[0] && same(2, 13) && desc[10..12] == other_desc[10..12]
        }
        _ => false,
    }
}

/// A shader view of a texture the title placed in memory itself, as a view
/// of the resource made for that memory (on first use).
pub(crate) fn placed_texture(view: &View) -> Option<View> {
    const BUFFER: u32 = 1;
    let View::Placed(false, resource, desc) = view else {
        return None;
    };
    if resource[0] == BUFFER {
        return None;
    }
    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    let texture = crate::resource::texture_at(address, resource)?;
    crate::resource::want_level(texture, crate::resource::first_mip(desc));
    Some(View::Shader(texture as usize, desc[..10].try_into().ok()))
}

/// A null view of the kind `view` is, for a slot whose view the host
/// cannot make: unordered access (to a buffer or a 2D texture) or a shader
/// view. Writes to it are dropped, reads give zeros.
fn null_for(view: &View, at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Some(host) = host() else { return };
    let is_buffer = |r: &usize| crate::resource::buffer_bytes(*r as crate::object::This).is_some();
    // Unordered views: whether a buffer, and the title's view dimension.
    let (buffer, dimension) = match view {
        View::Unordered(r, _, desc) => (
            is_buffer(r) || desc.is_some_and(|d| d[1] == 1),
            desc.map(|d| d[1]),
        ),
        View::Placed(true, resource, desc) => (resource[0] == 1, Some(desc[1])),
        // Shader views of buffers read nothing through a null buffer view:
        // a null 2D view where the shader expects a buffer is a mismatch
        // the hardware does not survive in general (GPU-based validation
        // reports it).
        View::Shader(r, desc) if is_buffer(r) || desc.is_some_and(|d| d[1] == 1) => {
            return null_buffer_view(at);
        }
        View::Placed(false, resource, _) if resource[0] == 1 => return null_buffer_view(at),
        // Textures: a null view of the title's dimension (1D, arrays, 3D,
        // cubes), not always 2D.
        View::Shader(_, Some(desc)) => return null_like(desc, at),
        View::Placed(false, _, desc) => {
            return null_like(desc[..10].try_into().unwrap_or(&[0; 10]), at);
        }
        View::Constant(..) => {
            let desc = D3D12_CONSTANT_BUFFER_VIEW_DESC::default();
            // SAFETY: a slot of our heap; a zero location makes a null view.
            return unsafe { host.device.CreateConstantBufferView(Some(&desc), at) };
        }
        _ => return null_view(at),
    };
    let desc = if buffer {
        D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_UINT,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            ..Default::default()
        }
    } else {
        null_uav_desc(dimension)
    };
    // SAFETY: a slot of our heap; a null resource is allowed with a desc.
    unsafe {
        host.device.CreateUnorderedAccessView(
            None::<&ID3D12Resource>,
            None::<&ID3D12Resource>,
            Some(&desc),
            at,
        )
    };
}

/// A null texture UAV of the title's view dimension (1D, 1D or 2D arrays,
/// 3D), 2D if it names none: a 2D null view where the shader writes a 3D
/// texture is a mismatch GPU-based validation reports (the world's wind
/// field's copy program, 2026-11-24).
fn null_uav_desc(dimension: Option<u32>) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    let mut desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_UINT,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        ..Default::default()
    };
    match dimension.map(|d| D3D12_UAV_DIMENSION(d as i32)) {
        Some(D3D12_UAV_DIMENSION_TEXTURE1D) => {
            desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE1D;
        }
        Some(D3D12_UAV_DIMENSION_TEXTURE1DARRAY) => {
            desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE1DARRAY;
            desc.Anonymous.Texture1DArray = D3D12_TEX1D_ARRAY_UAV {
                ArraySize: 1,
                ..Default::default()
            };
        }
        Some(D3D12_UAV_DIMENSION_TEXTURE2DARRAY) => {
            desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2DARRAY;
            desc.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_UAV {
                ArraySize: 1,
                ..Default::default()
            };
        }
        Some(D3D12_UAV_DIMENSION_TEXTURE3D) => {
            desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE3D;
            desc.Anonymous.Texture3D = D3D12_TEX3D_UAV {
                WSize: u32::MAX,
                ..Default::default()
            };
        }
        _ => {}
    }
    desc
}

/// A buffer view that reads zeros (raw, as translated shaders mostly read
/// buffers).
fn null_buffer_view(at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Some(host) = host() else { return };
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                NumElements: 1,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                ..Default::default()
            },
        },
    };
    // SAFETY: a slot of our heap; a null resource is allowed with a desc.
    unsafe {
        host.device
            .CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at)
    };
}

/// A texture view that reads zeros with the dimension (and mip and array
/// counts) of the title's description `words`; 2D if it names none.
fn null_like(words: &[u32; 10], at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    const TEXTURES: std::ops::RangeInclusive<u32> = 2..=10;
    if !TEXTURES.contains(&words[1]) {
        return null_view(at);
    }
    let Some(host) = host() else { return };
    // One mip, one slice or cube, plane 0: fields a null view still checks.
    let mut w = [0u32; 10];
    w[1] = words[1];
    match words[1] {
        6 => {}
        7 => w[5] = 1,
        3 | 5 | 10 => (w[5], w[7]) = (1, 1),
        _ => w[5] = 1,
    }
    let mut desc = srv_desc(&w);
    desc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    desc.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    // SAFETY: a slot of our heap; a null resource is allowed with a desc.
    unsafe {
        host.device
            .CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at)
    };
}

/// A view that reads zeros, for slots whose view the host cannot make.
/// shortcut: slots with no view at all (kind unknown) get this null 2D
/// view; null buffer views there did not stop the world's low-address
/// page faults (2026-11-24, run w10), so they are not the cause.
fn null_view(at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let Some(host) = host() else { return };
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MipLevels: 1,
                ..Default::default()
            },
        },
    };
    // SAFETY: a slot of our heap; a null resource is allowed with a desc.
    unsafe {
        host.device
            .CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at)
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A full list of kept ranges is joined; a join that frees less than an
    /// eighth drops the list, so the next pushes do not sort it again each.
    #[test]
    fn a_full_range_list_is_joined_or_dropped_never_sorted_at_each_push() {
        let most = 64;
        // Disjoint ranges: the join frees nothing, so all is dropped.
        let mut ranges: Vec<(u64, u64)> = (0..most as u64).map(|i| (i * 10, i * 10 + 1)).collect();
        assert_eq!(make_room(&mut ranges, true, most), Some(most as u64));
        assert!(ranges.is_empty());
        // Half of them repeats: the join frees half, kept.
        let mut ranges: Vec<(u64, u64)> = (0..most as u64).map(|i| ((i % 32) * 10, (i % 32) * 10 + 1)).collect();
        assert_eq!(make_room(&mut ranges, true, most), None);
        assert_eq!(ranges.len(), 32);
        // Not full: untouched.
        let mut ranges = vec![(5, 6), (1, 2)];
        assert_eq!(make_room(&mut ranges, true, most), None);
        assert_eq!(ranges, vec![(5, 6), (1, 2)]);
        // Without the join: dropped when full, as before.
        let mut ranges: Vec<(u64, u64)> = (0..most as u64).map(|i| (0, i)).collect();
        assert_eq!(make_room(&mut ranges, false, most), Some(most as u64));
    }

    fn rr(size: u64, offset: u64, len: u64) -> (Option<(u64, u32)>, Option<Cut>) {
        let (range, cut) = raw_range(size, offset, len);
        (range.map(|v| (v.first, v.elements)), cut)
    }

    fn range(size: u64, offset: u64, len: u64) -> Option<(u64, u32)> {
        rr(size, offset, len).0
    }

    /// The table of the first review, plus the counterexample it found: 100
    /// bytes of buffer, an offset of 112 — the clamp this replaced viewed bytes
    /// 96 to 99, which the request had asked nothing about.
    #[test]
    fn the_range_stays_inside_the_buffer() {
        assert_eq!(range(1024, 0, 256), Some((0, 64)));
        assert_eq!(range(1024, 768, 512), Some((192, 64)));
        assert_eq!(range(1024, 1024, 16), None, "a start at the end");
        assert_eq!(range(1024, 1040, 16), None, "a start past the end");
        assert_eq!(range(100, 112, 16), None, "no intersection: never the tail");
        assert_eq!(range(100, 96, 16), Some((24, 1)), "the last dword");
        assert_eq!(range(100, 96, 4), Some((24, 1)));
        assert_eq!(range(0, 0, 16), None, "an empty buffer");
        assert_eq!(range(3, 0, 16), None, "no whole dword");
        assert_eq!(range(1024, 0, 0), Some((0, 1)), "the floor of one element stands");
        assert_eq!(range(1024, 0, 1), Some((0, 1)), "as does a length under a dword");
        assert_eq!(range(1024, 3, 16), None, "not on 16 bytes");
        assert_eq!(range(1024, u64::MAX, 16), None, "no wrap, no clamp back");
        assert_eq!(range(1024, 0, u64::MAX), Some((0, 256)), "the length is cut");
    }

    /// Why a request was refused or cut, which is what the counters report.
    #[test]
    fn the_cause_is_the_one_the_counters_would_report() {
        assert_eq!(rr(100, 112, 16), (None, Some(Cut::Past)));
        assert_eq!(rr(1024, 3, 16), (None, Some(Cut::Unaligned)));
        assert_eq!(rr(1024, 0, 0), (Some((0, 1)), Some(Cut::Short)));
        assert_eq!(rr(1024, 768, 512), (Some((192, 64)), Some(Cut::Length)));
        // Nothing cut, nothing refused: no counter is touched at all.
        assert_eq!(rr(1024, 0, 256), (Some((0, 64)), None));
        assert_eq!(rr(1024, 0, 1020), (Some((0, 255)), None), "255 of 256 dwords");
    }

    /// `FirstElement` is 64-bit: a start past the 32-bit element index is kept
    /// as it is, not narrowed to `u32::MAX`.
    #[test]
    fn a_start_past_32_bits_is_kept() {
        let size = 1u64 << 40;
        let offset = (u64::from(u32::MAX) + 10) * 16;
        let range = range(size, offset, 64).expect("inside the buffer");
        assert_eq!(range.0, offset / 4);
        assert!(range.0 > u64::from(u32::MAX));
        assert_eq!(range.1, 16);
    }

    /// `NumElements` is 32-bit: the length alone is cut at `u32::MAX`.
    #[test]
    fn the_length_is_cut_at_32_bits() {
        let size = 1u64 << 40;
        assert_eq!(range(size, 0, u64::MAX), Some((0, u32::MAX)));
    }

    /// An aligned start far past a buffer is still refused: alignment is not a
    /// reason to accept a request, and the check is not reached by the
    /// unaligned case first.
    #[test]
    fn an_aligned_start_past_the_buffer_is_refused() {
        let size = 1u64 << 40;
        assert_eq!(rr(size, 1u64 << 60, 64), (None, Some(Cut::Past)));
        assert_eq!(rr(size, size, 64), (None, Some(Cut::Past)));
        assert_eq!(rr(size, size - 16, 64), (Some((size / 4 - 4, 4)), Some(Cut::Length)));
    }

    /// Every accepted range holds the four things the patch promises, and no
    /// request that the input rules allow is turned away for no reason.
    #[test]
    fn accepted_ranges_hold_their_invariant() {
        let sizes = [0u64, 1, 3, 4, 100, 1024, 4096, 1 << 30];
        let offsets = [0u64, 4, 16, 48, 96, 112, 1024, 1040, 4096, u64::MAX];
        let lens = [0u64, 1, 3, 4, 16, 512, 1 << 20, u64::MAX];
        for size in sizes {
            for offset in offsets {
                for len in lens {
                    let (range, _) = raw_range(size, offset, len);
                    let aligned = offset.is_multiple_of(16);
                    let inside = offset / 4 < size / 4;
                    match range {
                        Some(range) => {
                            assert!(range.elements > 0, "{size} {offset} {len}");
                            assert_eq!(
                                range.first,
                                offset / 4,
                                "{size} {offset} {len}: the start moved"
                            );
                            assert_eq!(range.first % 4, 0, "a raw view starts on 16 bytes");
                            assert!(
                                range.first + u64::from(range.elements) <= size / 4,
                                "{size} {offset} {len}: {} + {} past the buffer",
                                range.first,
                                range.elements
                            );
                        }
                        None => assert!(
                            !(aligned && inside),
                            "{size} {offset} {len}: refused though the rules allow it"
                        ),
                    }
                }
            }
        }
    }

    /// A view of a host copy that begins at a later level shows the same
    /// levels of it.
    #[test]
    fn views_count_from_the_first_level_of_the_host_copy() {
        let view = |first, levels, clamp| {
            let mut desc = srv_desc(&[98, 4, 5768, 0, first, levels, 0, 0, 0, 0]);
            desc.Anonymous.Texture2D.ResourceMinLODClamp = clamp;
            from_base(&mut desc, 3, 9);
            // SAFETY: the member its dimension says.
            let t = unsafe { desc.Anonymous.Texture2D };
            (t.MostDetailedMip, t.MipLevels, t.ResourceMinLODClamp)
        };
        assert_eq!(view(3, 4, 0.0), (0, 4, 0.0));
        assert_eq!(view(5, u32::MAX, 5.5), (2, u32::MAX, 2.5));
        // (Two levels the copy has not.)
        assert_eq!(view(1, 4, 0.0), (0, 2, 0.0));
        // Never more levels than the copy has (9).
        assert_eq!(view(3, 12, 0.0), (0, 9, 0.0));
        // A copy made small for want of room (`resource::make_small`): the
        // title's level 8 on, 4 levels; a view of the whole texture shows
        // all of it, one of its last level that one.
        let small = |first, levels| {
            let mut desc = srv_desc(&[98, 4, 5768, 0, first, levels, 0, 0, 0, 0]);
            from_base(&mut desc, 8, 4);
            // SAFETY: the member its dimension says.
            let t = unsafe { desc.Anonymous.Texture2D };
            (t.MostDetailedMip, t.MipLevels)
        };
        assert_eq!(small(0, 12), (0, 4));
        assert_eq!(small(0, u32::MAX), (0, u32::MAX));
        assert_eq!(small(11, 1), (3, 1));
        assert_eq!(small(13, 1), (3, 1), "past the copy: its last level");
        // A 2D array view of it shifts the same way.
        let mut array = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_BC7_UNORM,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
            Shader4ComponentMapping: 5768,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2DArray: D3D12_TEX2D_ARRAY_SRV {
                    MostDetailedMip: 2,
                    MipLevels: 10,
                    FirstArraySlice: 0,
                    ArraySize: 1,
                    PlaneSlice: 0,
                    ResourceMinLODClamp: 0.0,
                },
            },
        };
        from_base(&mut array, 8, 4);
        // SAFETY: the member its dimension says.
        let t = unsafe { array.Anonymous.Texture2DArray };
        assert_eq!((t.MostDetailedMip, t.MipLevels), (0, 4));
    }

    /// 2D textures and arrays have a neutral stand-in, others a null view.
    #[test]
    fn a_texture_not_there_yet_has_a_neutral_stand_in() {
        let Some(host) = host() else { return };
        // SAFETY: plain heap creation and queries.
        unsafe {
            let heap: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 1,
                    ..Default::default()
                })
                .unwrap();
            let at = heap.GetCPUDescriptorHandleForHeapStart();
            let view = |dimension| View::Shader(0, Some([98, dimension, 5768, 0, 0, 1, 0, 1, 0, 0]));
            assert!(neutral_for(&view(4), at).is_some());
            assert!(neutral_for(&view(5), at).is_some());
            // 1D, 3D and cube views: a stand-in of their kind
            // (`VICTORY_NEUTRAL_ALL_KINDS`), else a null view.
            for dimension in [2, 3, 8, 9, 10] {
                assert_eq!(neutral_for(&view(dimension), at).is_some(), neutral_all_kinds(), "dimension {dimension}");
            }
            // Multisampled views never.
            assert!(neutral_for(&view(6), at).is_none());
            assert!(host.device.GetDeviceRemovedReason().is_ok());
        }
    }

    #[test]
    fn invalidated_compressed_texture_slots_keep_a_neutral_stand_in() {
        let Some(host) = host() else { return };
        let heap = HostHeap::new(false, 4).expect("a descriptor heap");
        let fallback = neutral().expect("the neutral texture");
        let srv = |format: DXGI_FORMAT, dimension: D3D12_SRV_DIMENSION| {
            View::Shader(0, Some([format.0 as u32, dimension.0 as u32, 5768, 0, 0, 1, 0, 1, 0, 0]))
        };
        for (view, expected) in [
            (srv(DXGI_FORMAT_BC3_UNORM, D3D12_SRV_DIMENSION_TEXTURE2D), Some(fallback)),
            (srv(DXGI_FORMAT_BC5_UNORM, D3D12_SRV_DIMENSION_TEXTURE2DARRAY), Some(fallback)),
            (srv(DXGI_FORMAT_R8G8B8A8_UINT, D3D12_SRV_DIMENSION_TEXTURE2D), None),
        ] {
            let [record, generation] = super::super::words_for(view);
            let key = u64::from(record) | (u64::from(generation) << 32);
            let _slot = heap.made.lock(1);
            heap.made.set(1, key);
            heap.unmake(1);
            assert!(heap.shows_none(1));
            assert_eq!(heap.kept_in(1).as_ref(), expected);
        }
        // SAFETY: a plain device query.
        assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
    }

    /// Memory past the levels a slot's view shows is not its texture's.
    #[test]
    fn a_view_of_smaller_levels_is_not_told_of_memory_past_them() {
        let mut spans = Spans::default();
        spans.note(1, 0x10000, 0x50000, true);
        spans.shows(1, 3, 0x12000);
        spans.note(2, 0x10000, 0x50000, true);
        spans.shows(2, 0, 0x50000);
        assert_eq!(spans.slots_holding(0x11000, 0x11800), vec![1, 2]);
        assert_eq!(spans.slots_holding(0x20000, 0x21000), vec![2]);
        assert_eq!(spans.slots_in(0x20000, 0x21000), vec![2]);
        spans.forget(2);
        assert!(spans.slots_in(0x20000, 0x21000).is_empty());
        assert_eq!(spans.slots_in(0x0, 0x10001), vec![1]);
    }

    /// A texture filled with less than was mapped is looked at again, but
    /// not for ever: memory that is shown and cannot be read ends it, and a
    /// filling that got everything starts the count anew.
    #[test]
    fn a_short_filling_is_looked_at_again_a_few_times() {
        // An address no other test names.
        let start = 0x7fee_1234_0000u64;
        let pending = || super::SHORT.lock().unwrap().0.remove(&start);
        for _ in 0..super::SHORT_IN_A_ROW {
            super::read_short(start);
            assert!(pending());
        }
        super::read_short(start);
        assert!(!pending());
        super::read_all(start);
        super::read_short(start);
        assert!(pending());
        super::read_all(start);
    }

    /// A null texture UAV keeps the title's dimension (3D for the world's
    /// wind field), and is 2D when the title names none.
    #[test]
    fn null_uavs_keep_the_titles_dimension() {
        let d = null_uav_desc(Some(8));
        assert_eq!(d.ViewDimension, D3D12_UAV_DIMENSION_TEXTURE3D);
        // SAFETY: the member the dimension names.
        assert_eq!(unsafe { d.Anonymous.Texture3D.WSize }, u32::MAX);
        let d = null_uav_desc(Some(5));
        assert_eq!(d.ViewDimension, D3D12_UAV_DIMENSION_TEXTURE2DARRAY);
        // SAFETY: the member the dimension names.
        assert_eq!(unsafe { d.Anonymous.Texture2DArray.ArraySize }, 1);
        let dimension = |d| null_uav_desc(d).ViewDimension;
        assert_eq!(dimension(Some(2)), D3D12_UAV_DIMENSION_TEXTURE1D);
        assert_eq!(dimension(Some(4)), D3D12_UAV_DIMENSION_TEXTURE2D);
        assert_eq!(dimension(None), D3D12_UAV_DIMENSION_TEXTURE2D);
        // Multisampled UAVs need a cap; they stay 2D.
        assert_eq!(dimension(Some(6)), D3D12_UAV_DIMENSION_TEXTURE2D);
    }

    /// What the texture code asks of the spans (levels on demand): where
    /// the next texture starts inside a span, the lowest level a view of a
    /// texture shows, and a texture's slots.
    #[test]
    fn spans_say_the_next_start_and_the_lowest_level_viewed() {
        let mut spans = Spans::default();
        // A 512x512 texture of 0x56000 bytes viewed from levels 3 and 1,
        // and the next one 0x6000 after it (run 188).
        spans.note(1, 0x1_0000, 0x1_0000 + 0x5_6000, true);
        spans.shows(1, 3, u64::MAX);
        spans.note(2, 0x1_0000, 0x1_0000 + 0x5_6000, true);
        spans.shows(2, 1, u64::MAX);
        spans.note(3, 0x1_6000, 0x1_6000 + 0x5_6000, true);
        assert_eq!(spans.next_start(0x1_0000, 0x1_0000 + 0x5_6000), Some(0x1_6000));
        assert_eq!(spans.next_start(0x1_6000, 0x1_6000 + 0x5_6000), None);
        assert_eq!(spans.first_viewed(0x1_0000), Some(1));
        assert_eq!(spans.first_viewed(0x1_6000), None);
        assert_eq!(spans.slots_at(0x1_0000), vec![1, 2]);
        // The view from level 1 goes: the texture is viewed from level 3.
        spans.forget(2);
        assert_eq!(spans.first_viewed(0x1_0000), Some(3));
    }

    /// Views of one placed texture are told from views of others by the
    /// address and the resource description, not by what they show.
    #[test]
    fn views_of_one_placed_texture_are_told_by_address_and_description() {
        let texture = [3, 0, 0, 0, 512, 0, 512, 0x8_0001, 98, 1, 0, 0x105, 0, 0];
        let view = |resource: [u32; 14], first_mip: u32, address: u32| {
            let mut desc = [0u32; 16];
            (desc[0], desc[1], desc[4], desc[5], desc[10], desc[11]) = (98, 4, first_mip, 8 - first_mip, address, 0xb);
            View::Placed(false, resource, desc)
        };
        let low = view(texture, 3, 0x1000_0000);
        // more mips of the same texture
        assert!(same_placed_texture(&low, &view(texture, 0, 0x1000_0000)));
        // another address, another description, a buffer, an unordered view
        assert!(!same_placed_texture(&low, &view(texture, 3, 0x2000_0000)));
        let mut wider = texture;
        wider[4] = 1024;
        assert!(!same_placed_texture(&low, &view(wider, 3, 0x1000_0000)));
        let mut buffer = texture;
        buffer[0] = 1;
        assert!(!same_placed_texture(&view(buffer, 3, 0x1000_0000), &view(buffer, 3, 0x1000_0000)));
        let View::Placed(_, resource, desc) = low.clone() else { unreachable!() };
        assert!(!same_placed_texture(&low, &View::Placed(true, resource, desc)));
        assert!(!same_placed_texture(&low, &View::Shader(0, None)));
    }

    #[test]
    fn ranges_that_touch_are_one() {
        let mut ranges = vec![(40, 50), (30, 40), (35, 40), (10, 20), (45, 60), (60, 61), (1, 1)];
        join(&mut ranges);
        assert_eq!(ranges, [(1, 1), (10, 20), (30, 61)]);
        join(&mut ranges);
        assert_eq!(ranges.len(), 3);
    }

    /// Typed buffer views of integer formats are marked in the table of
    /// strides; float, normalized, raw and structured ones are not.
    #[test]
    fn integer_typed_buffer_views_are_marked_in_the_table_of_strides() {
        use victory_shader::emit::{VIEW_INTEGER, VIEW_SIGNED};
        // Format, dimension (buffer), first element, count, stride, counter, flags.
        let uav = |format, stride, flags| View::Unordered(0, 0, Some([format, 1, 0, 0, 64, stride, 0, 0, flags, 0]));
        assert_eq!(view_kind(&uav(12, 0, 0)), VIEW_INTEGER, "R16G16B16A16_UINT");
        assert_eq!(view_kind(&uav(59, 0, 0)), VIEW_INTEGER | VIEW_SIGNED, "R16_SINT");
        assert_eq!(view_kind(&uav(10, 0, 0)), 0, "R16G16B16A16_FLOAT");
        assert_eq!(view_kind(&uav(58, 0, 0)), 0, "R16_SNORM");
        assert_eq!(view_kind(&uav(39, 0, 1)), 0, "raw");
        assert_eq!(view_kind(&uav(0, 16, 0)), 0, "structured");
        assert_eq!(view_stride(&uav(12, 0, 0)), Some(8));
    }

    #[test]
    fn view_heap_slot_metadata_tracks_replaced_and_cleared_addresses() {
        use std::sync::atomic::{AtomicU64, Ordering};
        use victory_shader::emit::SLOT_VIEW_ADDRESSES_OFFSET;

        let Some(heap) = HostHeap::new(false, 8) else {
            return;
        };
        let (_, _, data) = heap.strides.as_ref().expect("view heap metadata");
        let read = |slot: usize| {
            let offset = SLOT_VIEW_ADDRESSES_OFFSET as usize + slot * 8;
            // SAFETY: these slots are inside the initialized, aligned address table.
            unsafe {
                AtomicU64::from_ptr((*data as *mut u8).add(offset).cast()).load(Ordering::Relaxed)
            }
        };
        let structure = |at: u64| {
            let mut desc = [0u32; 10];
            desc[1] = D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32;
            (desc[4], desc[5]) = (at as u32, (at >> 32) as u32);
            View::Shader(0, Some(desc))
        };
        let (first, second) = (0x12_3456_7800, 0x03_89ab_cd00);
        assert_eq!(read(1), 0);
        assert!(
            heap.note_buffer(1, Some(&structure(first)), false)
                .is_empty()
        );
        assert!(
            heap.note_buffer(2, Some(&structure(second)), false)
                .is_empty()
        );
        assert_eq!([read(1), read(2)], [first, second]);
        assert!(
            heap.note_buffer(1, Some(&structure(second)), false)
                .is_empty()
        );
        assert!(heap.note_buffer(2, None, false).is_empty());
        assert_eq!([read(1), read(2)], [second, 0]);
    }

    /// Views read as integers get no gray stand-in; float, UNORM, SNORM and
    /// block-compressed views do.
    #[test]
    fn integer_views_get_no_gray_stand_in() {
        for format in [42, 43, 30, 62, 47, 22, 25] {
            assert!(integer_format(format), "{format}");
        }
        for format in [2, 10, 26, 28, 29, 31, 41, 46, 61, 71, 83, 95, 98] {
            assert!(!integer_format(format), "{format}");
        }
    }

    /// What may stand for a texture that is not there yet: one of its kind in
    /// another place or size; another one only if asked; nothing a shader
    /// cannot read in its place.
    #[test]
    fn a_slot_shows_on_what_can_stand_for_its_new_texture() {
        let texture = [3, 0, 0, 0, 512, 0, 256, 0x8_0001, 98, 1, 0, 0x105, 0, 0];
        let view = |resource: [u32; 14], format: u32, dimension: u32, address: u32| {
            let mut desc = [0u32; 16];
            (desc[0], desc[1], desc[10], desc[11]) = (format, dimension, address, 0xb);
            View::Placed(false, resource, desc)
        };
        let old = view(texture, 98, 4, 0x1000_0000);
        let mut twice = texture;
        (twice[4], twice[6], twice[7]) = (1024, 512, 0x9_0001);
        let mut square = texture;
        square[6] = 512;
        let mut buffer = texture;
        buffer[0] = 1;
        assert_eq!(kin(&old, &view(texture, 98, 4, 0x1000_0000)), Kin::Same);
        assert_eq!(kin(&old, &view(texture, 98, 4, 0x2000_0000)), Kin::Moved);
        assert_eq!(kin(&old, &view(twice, 98, 4, 0x2000_0000)), Kin::Sized);
        assert_eq!(kin(&old, &view(square, 98, 4, 0x2000_0000)), Kin::Other);
        // Another texture stands in only if it is read the same way: a format of the same
        // family (the sRGB view of 98 is 99), the same mapping, and not drawn into.
        assert_eq!(kin(&old, &view(square, 99, 4, 0x2000_0000)), Kin::Other);
        assert_eq!(kin(&old, &view(twice, 83, 4, 0x2000_0000)), Kin::None);
        let mut swizzled = view(square, 98, 4, 0x2000_0000);
        if let View::Placed(_, _, desc) = &mut swizzled {
            desc[2] = 0x1688;
        }
        assert_eq!(kin(&old, &swizzled), Kin::None);
        let mut target = square;
        target[12] = 0x1;
        assert_eq!(kin(&old, &view(target, 98, 4, 0x2000_0000)), Kin::None);
        assert_eq!(kin(&old, &view(texture, 98, 9, 0x2000_0000)), Kin::None);
        assert_eq!(kin(&old, &view(buffer, 98, 1, 0x2000_0000)), Kin::None);
        for (kin, kept) in [(Kin::Same, [true; 3]), (Kin::Moved, [false, true, true]), (Kin::Sized, [false, true, true]), (Kin::Other, [false, false, true]), (Kin::None, [false; 3])] {
            assert_eq!([0, 1, 2].map(|keep| kin.kept(keep)), kept, "{kin:?}");
        }
    }

    /// A constant buffer view larger than the host takes is cut to what it
    /// takes: the device, which such a view removes, stays.
    #[test]
    fn an_oversized_constant_buffer_view_leaves_the_device_alive() {
        let Some(host) = host() else {
            return; // no host GPU
        };
        let Some(heap) = HostHeap::new(false, 4) else {
            return;
        };
        // SAFETY: a plain device query.
        let alive = || unsafe { host.device.GetDeviceRemovedReason() }.is_ok();
        // Made first: an allocation that fails on a removed device must not
        // end the test early.
        let (buffer, _) = host.upload_buffer(1 << 20).expect("an upload buffer");
        let memory = vec![0u8; 2 << 20];
        let at = (memory.as_ptr() as u64).next_multiple_of(64 << 10);
        for size in [969_472u32, 896_256] {
            assert!(make(&View::Constant(at, size), heap.cpu(0)).is_some());
            assert!(alive(), "a view of {size} bytes");
        }
        // SAFETY: a live upload buffer.
        heap.constant_at_into(1, &buffer, unsafe { buffer.GetGPUVirtualAddress() }, 969_472, &mut TableBatch::default());
        assert!(alive(), "a view of the list's own memory");
        assert_eq!(constant_bytes(480), 512);
        assert_eq!(constant_bytes(64 << 10), 64 << 10);
        assert_eq!(constant_bytes(u32::MAX), 64 << 10);
    }

    /// A null 3D UAV made on the real device leaves it alive.
    #[test]
    fn null_3d_uav_is_accepted_by_the_device() {
        let Some(host) = host() else {
            return; // no host GPU
        };
        let Some(heap) = HostHeap::new(false, 4) else {
            return;
        };
        let view = View::Unordered(0, 0, Some([28, 8, 0, 0, 0, 0, 0, 0, 0, 0]));
        null_for(&view, heap.cpu(0));
        // SAFETY: a plain device query.
        assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
    }

    /// Dynamic slots stay taken until given back, and runs do not wrap.
    #[test]
    fn a_structured_view_made_raw_passes_the_host_check() {
        // 100 elements of 20 bytes from element 8, in a copy that starts 32
        // bytes before the view's memory: bytes 192..2192.
        let (first, count) = raw_window(32, 8, 100, 20).unwrap();
        assert_eq!((first, count), (48, 500));
        assert!(buffer_view_ok(DXGI_FORMAT_R32_TYPELESS, first, count, 0, true, 4096));
        // the format a raw view must name; the structured one's is refused
        assert!(!buffer_view_ok(DXGI_FORMAT_UNKNOWN, first, count, 0, true, 4096));
        // past the buffer, not on 16 bytes, no elements
        assert!(!buffer_view_ok(DXGI_FORMAT_R32_TYPELESS, first, count, 0, true, 2000));
        assert!(raw_window(4, 0, 100, 20).is_none());
        assert!(!buffer_view_ok(DXGI_FORMAT_R32_TYPELESS, 0, 0, 0, true, 4096));
        // a structured view the host takes as it is
        assert!(buffer_view_ok(DXGI_FORMAT_UNKNOWN, 1, 10, 12, false, 4096));
    }

    /// The raw twin of a view shows the same bytes: typed and structured ones
    /// that begin on 16 bytes, whole dwords, none past the buffer.
    #[test]
    fn raw_twins_show_the_views_bytes() {
        let (u16s, u32s, none) = (DXGI_FORMAT(57), DXGI_FORMAT(42), DXGI_FORMAT_UNKNOWN);
        assert_eq!(twin_window(u32s, 4, 10, 0, false, 4096), Some((4, 10, 0)));
        assert_eq!(twin_window(u16s, 8, 7, 0, false, 4096), Some((4, 4, 0)));
        // the last dword would reach past the buffer
        assert_eq!(twin_window(u16s, 8, 7, 0, false, 30), Some((4, 3, 0)));
        assert_eq!(twin_window(none, 2, 3, 24, false, 4096), Some((12, 18, 0)));
        assert_eq!(twin_window(DXGI_FORMAT_R32_TYPELESS, 8, 5, 0, true, 4096), Some((8, 5, 0)));
        // where no raw view begins: from the 16 bytes below
        assert_eq!(twin_window(none, 1, 3, 24, false, 4096), Some((4, 20, 8)));
        assert_eq!(twin_window(u32s, 1, 10, 0, false, 4096), Some((0, 11, 4)));
        assert_eq!(twin_window(u32s, 1, 10, 0, false, 4), None);
    }

    /// What a slot is made as is made beside the heap and copied in whole: the
    /// slot's descriptor is the one the view has, and each thread makes its
    /// own.
    #[test]
    fn views_are_made_beside_the_heap_and_copied_in() {
        let Some(host) = host() else {
            return; // no host GPU here
        };
        let Some(heap) = HostHeap::new(false, 4) else {
            return;
        };
        let (Some(a), Some(b)) = (staged(false, 0), staged(false, 1)) else {
            return;
        };
        assert_ne!(a.ptr, b.ptr);
        assert_ne!(Some(a.ptr), std::thread::spawn(|| staged(false, 0).map(|h| h.ptr)).join().unwrap());
        let (buffer, _) = host.shared_buffer(1 << 16).unwrap();
        let index = heap.dynamic(1).unwrap();
        let bytes = |at: D3D12_CPU_DESCRIPTOR_HANDLE| {
            let mut bytes = [0u8; 32];
            crate::host::read_into(at.ptr as *const u8, &mut bytes).then_some(bytes)
        };
        heap.raw_at(index, &buffer, 64, 1024);
        let (slot, beside) = (bytes(heap.cpu(index)), bytes(staged(false, 0).unwrap()));
        assert_eq!(slot, beside, "copied as it was made");
        heap.null_raw_at(index);
        assert_ne!(bytes(heap.cpu(index)), slot, "another view since");
        // SAFETY: a plain query.
        assert!(unsafe { host.device.GetDeviceRemovedReason() }.is_ok());
    }

    /// A raw view moved on by some dwords says so in its descriptor, on a
    /// card whose descriptors are what we take them for; on another nothing
    /// is changed.
    #[test]
    fn a_raw_view_is_moved_only_where_its_descriptor_says_where_it_is() {
        let (Some(host), Some(at)) = (host(), staged(false, 1)) else {
            return; // no host GPU here
        };
        let (buffer, _) = host.shared_buffer(1 << 16).unwrap();
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: 8,
                    NumElements: 100,
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        };
        // SAFETY: this thread's slot, a live buffer.
        let start = unsafe {
            host.device.CreateShaderResourceView(&buffer, Some(&desc), at);
            buffer.GetGPUVirtualAddress() + 32
        };
        let words = || {
            let mut bytes = [0u8; 32];
            assert!(crate::host::read_into(at.ptr as *const u8, &mut bytes));
            bytes
        };
        let before = words();
        assert!(!move_raw(at, start + 16, 400, 8), "another address");
        assert!(!move_raw(at, start, 404, 8), "another size");
        assert!(!move_raw(at, start, 400, 400), "nothing left");
        assert_eq!(words(), before);
        if move_raw(at, start, 400, 8) {
            let moved = words();
            assert_eq!(moved[..8], (start + 8).to_le_bytes());
            assert_eq!(moved[8..12], 392u32.to_le_bytes());
            assert_eq!(moved[12..], before[12..]);
        } else {
            assert_eq!(words(), before);
        }
    }

    /// Views that begin where no host view can: raw ones off 16 bytes,
    /// structured ones off their elements (and off 16 bytes, where they are
    /// made raw), typed ones off theirs.
    #[test]
    fn views_off_their_elements_are_told() {
        // the colour table bakes' parameter block: raw, 8 bytes into its window
        assert!(off_elements(8, 0, true, 4));
        assert!(!off_elements(0, 0, true, 4));
        assert!(!off_elements(48, 0, true, 4));
        // 456-byte elements: at one of them, on 16 bytes, at neither
        assert!(!off_elements(456, 456, false, 0));
        assert!(!off_elements(32, 456, false, 0));
        assert!(off_elements(100, 456, false, 0));
        // A typed view of 12-byte elements on 16 bytes and not on an element.
        assert!(off_elements(23_702_896, 0, false, 12));
        assert!(!off_elements(48, 0, false, 12));
        assert!(!off_elements(12, 0, false, 4));
        assert!(off_elements(12, 0, false, 8));
    }

    /// Such a view is made on a copy of its own bytes, and that copy is the one
    /// brought up to date for it; another's is its buffer's.
    #[test]
    fn views_off_their_elements_get_a_copy_of_their_bytes() {
        let Some(host) = host() else {
            return; // no host GPU here
        };
        // From the start of a 4 MiB window of title memory: whether a view lies on
        // an element goes by its offset in the window's copy, which an address
        // merely on 4,096 bytes left to the allocator (at `4096 * j + 8` the view
        // below at 8 is on a 456-byte element where `j % 57 == 1`).
        let memory = vec![0u64; 1 << 20];
        let start = (memory.as_ptr() as u64).next_multiple_of(4 << 20);
        // SAFETY: a plain CPU-side heap of one view.
        let cpu: ID3D12DescriptorHeap = unsafe {
            host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1,
                ..Default::default()
            })
        }
        .unwrap();
        // SAFETY: a live heap.
        let at = unsafe { cpu.GetCPUDescriptorHandleForHeapStart() };
        // Memory placed at `address`, seen as the title passes it: raw, 32
        // dwords, or four 456-byte elements.
        let view = |address: u64, raw: bool| {
            let resource: [u32; 14] = [1, 0, 0, 0, 4 * 456, 0, 1, 1 | 1 << 16, 0, 1, 0, 1, 0, 0];
            let mut desc = [0u32; 16];
            let words = if raw {
                [39, 1, 5768, 0, 0, 0, 32, 0, 1, 0]
            } else {
                [0, 1, 5768, 0, 0, 0, 4, 456, 0, 0]
            };
            desc[..10].copy_from_slice(&words);
            (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
            View::Placed(false, resource, desc)
        };
        let width = |v: &View| {
            let made = make(v, at).expect("a view").expect("a buffer");
            // SAFETY: a live buffer.
            unsafe { made.GetDesc() }.Width
        };
        for (off, raw, len) in [(8, true, 128u64), (8, false, 4 * 456)] {
            let v = view(start + off, raw);
            assert_eq!(width(&v), crate::shadow::exact_alloc_size(len));
            let (copy, address, bytes) = buffer_copy(&v).unwrap();
            assert_eq!((copy.span(), address, bytes), ((start + off, len), start + off, len));
        }
        for (off, raw) in [(16, true), (32, false)] {
            let v = view(start + off, raw);
            let (copy, ..) = buffer_copy(&v).unwrap();
            assert_ne!(copy.span().0, start + off, "its buffer's copy");
            // SAFETY: a live buffer.
            assert_eq!(width(&v), unsafe { copy.buffer.GetDesc() }.Width);
        }
    }

    /// The queue of textures picked by index serves the slots looked at
    /// before first, then the newest write and the oldest in turns; a
    /// slot whose memory is not there is looked at again after
    /// 1, 2, 4 frames up to the limit; and what the pass reports about a
    /// slot written again meanwhile is dropped.
    /// A slot given up as streamed out whose memory comes back is taken
    /// first, ahead of slots written later and never looked at; one noted as
    /// changed the usual way keeps its place among them. (Upstream's test.)
    #[test]
    fn a_streamed_out_slot_whose_memory_came_back_goes_first() {
        let mut q = TextureQueue::default();
        for i in 0..8u32 {
            q.written(10 + i, u64::from(i) + 1, 0, false);
        }
        q.changed_soon(3, 9, 9);
        q.changed(4, 9, 9);
        let order: Vec<u32> = q.due(9, 100).into_iter().map(|d| d.0).collect();
        assert_eq!(order[0], 3);
        assert_eq!(order.len(), 10);
        assert_eq!(q.due(9, 1)[0].0, 3);
        // Written again the usual way, it loses its place in front.
        q.changed(3, 10, 10);
        q.written(20, 11, 0, false);
        assert_eq!(q.due(11, 100)[0].0, 20);
    }

    #[test]
    fn the_texture_queue_serves_the_newest_writes_first() {
        let mut q = TextureQueue::default();
        // Slots 10..18 written in frames 1..9, slot 5 last.
        for i in 0..8u32 {
            q.written(10 + i, u64::from(i) + 1, 0, false);
        }
        q.written(5, 9, 0, false);
        let order: Vec<u32> = q.due(9, 100).into_iter().map(|d| d.0).collect();
        // newest, oldest, newest, oldest, and so on
        assert_eq!(order, [5, 10, 17, 11, 16, 12, 15, 13, 14]);
        assert_eq!(q.due(9, 2).len(), 2);
        assert_eq!(q.census(9), [9, 9, 0, 0, 8, 0]);
        // Slot 17's memory is not mapped: again next frame, then in 2, 4, 4.
        let write = |q: &TextureQueue, index: u32| q.due(u64::MAX, 100).iter().find(|d| d.0 == index).unwrap().1;
        let w17 = write(&q, 17);
        let mut frame = 9;
        for wait in [1, 2, 4, 4] {
            q.later(17, w17, frame, 4);
            assert!(!q.due(frame + wait - 1, 100).iter().any(|d| d.0 == 17));
            frame += wait;
            // Due again, and ahead of every slot never looked at.
            assert_eq!(q.due(frame, 100)[0].0, 17);
        }
        assert_eq!(q.census(9)[2], 1);
        // The census made with the slots due is the census.
        for at in [0, 9, frame, u64::MAX] {
            assert_eq!(q.due_and_census(at).1, q.census(at));
        }
        q.done(17, w17);
        assert!(!q.due(u64::MAX, 100).iter().any(|d| d.0 == 17));
        // Uploaded with part of its memory there: kept, with what was there.
        let w16 = write(&q, 16);
        q.partly(16, w16, 12, 4096);
        assert_eq!(q.mapped(16), 4096);
        assert_eq!(q.due(12, 100)[0].0, 16);
        // The title writes slot 16 again while the pass works on it: what
        // the pass then says about the old write changes nothing.
        q.written(16, 13, 0, false);
        q.done(16, w16);
        q.later(16, w16, 13, 4);
        assert_eq!(q.mapped(16), 0);
        assert_eq!(q.due(13, 100)[0].0, 16);
        // A draw that makes the host slot (`seen`) keeps what the queue knows,
        let w15 = write(&q, 15);
        q.partly(15, w15, 20, 8192);
        q.written(15, 14, 0, true);
        assert_eq!(q.mapped(15), 8192);
        // and queues a slot the queue did not hold.
        q.written(99, 14, 0, true);
        assert!(q.due(14, 100).iter().any(|d| d.0 == 99));
        // A write due later (a table's slot) is not handed out before.
        q.written(98, 14, 16, false);
        assert!(!q.due(15, 100).iter().any(|d| d.0 == 98));
        assert!(q.due(16, 100).iter().any(|d| d.0 == 98));
    }

    /// A slot uploaded whole that waits for a look again is counted apart:
    /// not as waiting for its memory, and not as the oldest due slot.
    #[test]
    fn slots_waiting_for_a_look_again_are_not_waiting_for_their_memory() {
        let mut q = TextureQueue::default();
        q.written(1, 1, 0, false);
        q.written(2, 5, 0, false);
        let write = |q: &TextureQueue, index: u32| q.due(u64::MAX, 100).iter().find(|d| d.0 == index).unwrap().1;
        let (w1, w2) = (write(&q, 1), write(&q, 2));
        // Slot 1 uploaded whole at frame 10, looked at again from frame 14;
        // slot 2's memory not there at frame 10.
        q.recheck(1, w1, 14, (0x1_0000, 4096), 7, 0, 10);
        q.later(2, w2, 10, 4);
        let c = q.census(20);
        assert_eq!((c[2], c[5]), (1, 1));
        assert_eq!(c[4], 15, "the oldest is slot 2's write, not slot 1's");
        for at in [0, 12, 20] {
            assert_eq!(q.due_and_census(at).1, q.census(at));
        }
    }

    /// Slots held back for lack of room on the card are not handed out
    /// until their frame, keep their place, are not counted as waiting
    /// for their memory, and all come back at once when the card has room;
    /// a slot written again meanwhile is the title's new write.
    #[test]
    fn slots_held_for_lack_of_room_come_back_when_there_is_room() {
        let mut q = TextureQueue::default();
        for i in 0..4u32 {
            q.written(20 + i, 1, 0, false);
        }
        let due = q.due(1, 100);
        assert_eq!(due.len(), 4);
        // The card is full: slots 20 and 21 are held back until frame 101.
        for &(index, write) in due.iter().filter(|d| d.0 < 22) {
            q.hold(index, write, 101);
        }
        let now: Vec<u32> = q.due(2, 100).into_iter().map(|d| d.0).collect();
        assert!(!now.contains(&20) && !now.contains(&21));
        assert!(now.contains(&22) && now.contains(&23));
        assert_eq!(q.census(2)[2], 0, "held slots do not wait for their memory");
        // Due again at their frame, in the order they had.
        assert_eq!(q.due(101, 100), due);
        // Slot 21 is written again while held: due as written.
        q.written(21, 3, 0, false);
        assert!(q.due(3, 100).iter().any(|d| d.0 == 21));
        // Room again at frame 5: slot 20 is due at once, and only it was
        // still held as it was.
        assert_eq!(q.room(5), 1);
        assert!(q.due(5, 100).iter().any(|d| d.0 == 20));
        assert_eq!(q.room(6), 0);
    }

    /// Textures of which only the smallest levels are held, packed into
    /// one another's address range (the three of run 188: 0x2c000 bytes
    /// each at full size, their starts 0x2000 and 0x4000 apart): writing
    /// any of them, in any order and again, leaves the others.
    #[test]
    fn packed_neighbours_stay() {
        let mut spans = Spans::default();
        assert_eq!(spans.rule, Rule::Start);
        let at = 0xb_86bf_8000u64;
        let (a, b, c) = (at, at + 0x2000, at + 0x6000);
        assert!(spans.note(105_998, a, a + 0x2c000, true).is_empty());
        assert!(spans.note(106_004, b, b + 0x2c000, true).is_empty());
        assert!(spans.note(108_521, c, c + 0x2c000, true).is_empty());
        // The first written again (as a title does when levels arrive),
        // from another slot too: its span reaches over the other two.
        assert!(spans.note(7, a, a + 0x2c000, true).is_empty());
        assert!(spans.note(106_004, b, b + 0x2c000, true).is_empty());
        let mut all = spans.slots_in(0, u64::MAX);
        all.sort_unstable();
        assert_eq!(all, [7, 105_998, 106_004, 108_521]);
        // A draw makes a slot of the second texture: it is one of them.
        assert!(spans.note(9, b, b + 0x2c000, false).is_empty());
        assert_eq!(spans.by_slot.get(&9), Some(&b));
    }

    /// A texture written where another starts replaces it: at the same
    /// address with another length, or inside the block of its smallest
    /// levels. The packed neighbours of the one replaced stay.
    #[test]
    fn a_texture_written_at_the_start_of_another_replaces_it() {
        let mut spans = Spans::default();
        let at = 0x7_0000_0000u64;
        assert!(spans.note(1, at, at + 0x2c000, true).is_empty());
        assert!(spans.note(2, at + 0x2000, at + 0x2e000, true).is_empty());
        // Another length from the same start: slot 1 is stale, slot 2 not.
        assert_eq!(spans.note(3, at, at + 0xb000, true), [1]);
        // A start inside the first 4 KiB of slot 3's texture: stale too.
        assert_eq!(spans.note(4, at + 0x800, at + 0x1800, true), [3]);
        // And the other way: a texture that starts just before one.
        assert_eq!(spans.note(5, at + 0x1800, at + 0x4800, true), [2]);
        let mut left = spans.slots_in(0, u64::MAX);
        left.sort_unstable();
        assert_eq!(left, [4, 5]);
        // Exactly 4 KiB apart: both there.
        assert!(spans.note(6, at + 0x2800, at + 0x3800, true).is_empty());
        // A draw's view that clashes is left out, and nothing is stale.
        assert!(spans.note(8, at + 0x900, at + 0x2900, false).is_empty());
        assert_eq!(spans.by_slot.get(&8), None);
        assert_eq!(spans.by_slot.len(), 3);
    }

    /// A slot written with another texture leaves its old span; the same
    /// view written again changes nothing.
    #[test]
    fn a_slot_rewritten_moves_to_its_new_span() {
        let mut spans = Spans::default();
        assert!(spans.note(1, 0x10000, 0x3c000, true).is_empty());
        assert!(spans.note(2, 0x12000, 0x3e000, true).is_empty());
        assert!(spans.note(1, 0x10000, 0x3c000, true).is_empty());
        assert_eq!(spans.slots_in(0x10000, 0x10001), [1]);
        // Slot 1 now views a texture far away.
        assert!(spans.note(1, 0x90000, 0x91000, true).is_empty());
        assert_eq!(spans.slots_in(0x10000, 0x10001), [] as [u32; 0]);
        assert_eq!(spans.slots_in(0x12000, 0x12001), [2]);
        assert_eq!(spans.slots_in(0x90000, 0x90001), [1]);
        spans.forget(1);
        spans.forget(2);
        assert!(spans.by_start.is_empty() && spans.by_slot.is_empty());
    }

    /// Memory the runtime maps, unmaps or writes names the textures that
    /// are there: among packed neighbours the one whose held levels the
    /// range lies in (it ends where the next one starts), and the ones
    /// that start inside the range.
    #[test]
    fn memory_changed_under_packed_neighbours_names_the_ones_there() {
        let mut spans = Spans::default();
        let at = 0x7_0000_0000u64;
        assert!(spans.note(1, at, at + 0x2c000, true).is_empty());
        assert!(spans.note(2, at + 0x2000, at + 0x2e000, true).is_empty());
        assert!(spans.note(3, at + 0x6000, at + 0x32000, true).is_empty());
        // Inside the first one's held levels.
        assert_eq!(spans.slots_in(at + 0x1000, at + 0x2000), [1]);
        // Inside the second's: not the first, which ends where it starts.
        assert_eq!(spans.slots_in(at + 0x3000, at + 0x4000), [2]);
        // Past the last start: the last one.
        assert_eq!(spans.slots_in(at + 0x20000, at + 0x21000), [3]);
        // A range over all of them.
        assert_eq!(spans.slots_in(at, at + 0x8000), [1, 2, 3]);
        // Past the end of all: none.
        assert_eq!(spans.slots_in(at + 0x32000, at + 0x33000), [] as [u32; 0]);
    }

    /// A write names the textures that hold its bytes: the one that
    /// starts where the write starts, not the neighbour before it, whose
    /// held levels end there.
    #[test]
    fn a_write_at_the_start_of_a_packed_texture_names_it_alone() {
        let mut spans = Spans::default();
        let at = 0x7_0000_0000u64;
        assert!(spans.note(1, at, at + 0x2c000, true).is_empty());
        assert!(spans.note(2, at + 0x2000, at + 0x2e000, true).is_empty());
        assert!(spans.note(3, at + 0x6000, at + 0x32000, true).is_empty());
        // A request that fills the second texture's held levels.
        assert_eq!(spans.slots_in(at + 0x2000, at + 0x6000), [1, 2]);
        assert_eq!(spans.slots_holding(at + 0x2000, at + 0x6000), [2]);
        // From inside the first one's held levels on: both.
        assert_eq!(spans.slots_holding(at + 0x1000, at + 0x3000), [1, 2]);
        // A whole 64 KiB page: every texture that starts in it.
        assert_eq!(spans.slots_holding(at, at + 0x10000), [1, 2, 3]);
        // Past the last start, the last one; past all, or no bytes, none.
        assert_eq!(spans.slots_holding(at + 0x20000, at + 0x21000), [3]);
        assert_eq!(spans.slots_holding(at + 0x32000, at + 0x33000), [] as [u32; 0]);
        assert_eq!(spans.slots_holding(at + 0x2000, at + 0x2000), [] as [u32; 0]);
    }

    /// A write behind the guards' back under a placed texture: a slot
    /// waiting for its first upload is left alone, one uploaded before is
    /// counted, and made due two frames on when that is asked for. (The
    /// ranges are handed over here, not through the list all heaps share.)
    #[test]
    fn a_page_write_makes_an_uploaded_texture_slot_due_when_asked() {
        let Some(heap) = HostHeap::new(false, 8) else {
            return; // no host GPU
        };
        let slots = |at: u64| -> Vec<u32> { heap.texture_slots_due(at, 8).0.into_iter().map(|d| d.0).collect() };
        // 64x64 BC7, one mip, at an address no test and no title uses.
        let at = 0x7fed_0000_0000u64;
        let mut desc = [0u32; 16];
        (desc[10], desc[11]) = (at as u32, (at >> 32) as u32);
        let view = View::Placed(false, [3, 0, 0, 0, 64, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0], desc);
        assert!(heap.note_buffer(1, Some(&view), false).is_empty());
        let written = [(at, at + 0x1000)];
        // Waiting for its first upload: held, not uploaded, nothing done.
        assert_eq!(heap.slots_written_under(&written, 50, true), [1, 0, 0]);
        let (queued, write) = heap.texture_slots_due(u64::MAX, 8).0[0];
        assert_eq!(queued, 1);
        heap.texture_slot_done(1, write, None);
        assert_eq!(slots(u64::MAX), []);
        // Uploaded and out of the queue. Memory elsewhere: nothing.
        assert_eq!(heap.slots_written_under(&[(at + 0x10_0000, at + 0x10_1000)], 60, true), [0, 0, 0]);
        // Under it, counted only: it stays out of the queue.
        assert_eq!(heap.slots_written_under(&written, 60, false), [1, 1, 0]);
        assert_eq!(slots(u64::MAX), []);
        // Under it, asked for: due two frames on, not before.
        assert_eq!(heap.slots_written_under(&written, 60, true), [1, 1, 1]);
        assert_eq!(slots(61), []);
        assert_eq!(slots(62), [1]);
    }

    /// Textures smaller than a block packed side by side in it (0x300 bytes
    /// each, 0xd00 apart): writing either, in any order and again, leaves
    /// the other. Under the rule before (`VICTORY_STALE_TEXTURES=head`) each
    /// made the other stale. (Upstream's test, VIctory 6a5eb567.)
    #[test]
    fn small_textures_beside_one_another_in_a_block_stay() {
        let (a, b) = (0xb_4945_e300u64, 0xb_4945_f000u64);
        let mut spans = Spans::default();
        for _ in 0..3 {
            assert!(spans.note(11_863, a, a + 0x300, true).is_empty());
            assert!(spans.note(11_931, b, b + 0x300, true).is_empty());
        }
        let mut all = spans.slots_in(0, u64::MAX);
        all.sort_unstable();
        assert_eq!(all, [11_863, 11_931]);
        // One that does overlap the first still replaces it.
        assert_eq!(spans.note(7, a + 0x100, a + 0x400, true), [11_863]);
        let mut head = Spans { rule: Rule::Head, ..Default::default() };
        assert!(head.note(11_863, a, a + 0x300, true).is_empty());
        assert_eq!(head.note(11_931, b, b + 0x300, true), [11_863]);
        assert_eq!(head.note(11_863, a, a + 0x300, true), [11_931]);
    }

    /// Views at address 0 (no memory placed yet) have no span: they make
    /// nothing stale, and nothing makes them stale. (Upstream's test.)
    #[test]
    fn views_at_address_zero_have_no_span() {
        for rule in [Rule::Start, Rule::Head, Rule::Overlap] {
            let mut spans = Spans { rule, ..Default::default() };
            assert!(spans.note(501, 0, 0x40_0000, true).is_empty());
            assert!(spans.note(502, 0, 0x60_0000, true).is_empty());
            assert!(spans.note(503, 0, 0x4000, true).is_empty());
            assert!(spans.by_slot.is_empty() && spans.by_start.is_empty(), "{rule:?}");
            // A slot that had a span and is written with such a view leaves it.
            assert!(spans.note(504, 0x10000, 0x20000, true).is_empty());
            assert!(spans.note(504, 0, 0x20000, true).is_empty());
            assert!(spans.by_slot.is_empty(), "{rule:?}");
        }
    }

    /// A texture that covers a range at full size is found even when another span starts
    /// between its start and the range ([`Spans::covering`]); the nearest-only look misses it.
    #[test]
    fn every_span_that_covers_a_range_is_found() {
        let mut spans = Spans { rule: Rule::Never, ..Default::default() };
        // A big texture, and a small one inside its first bytes' block that starts later.
        assert!(spans.note(1, 0x10_0000, 0x50_0000, true).is_empty());
        spans.by_start.entry(0x10_8000).or_insert_with(|| (0x10_9000, Default::default())).1.insert(2);
        spans.by_slot.insert(2, 0x10_8000);
        assert_eq!(spans.overlapping(0x20_0000, 0x20_1000), [] as [u64; 0]);
        assert_eq!(spans.covering(0x20_0000, 0x20_1000), [0x10_0000]);
    }

    /// `VICTORY_STALE_TEXTURES=0`: nothing is ever stale, and a view that
    /// overlaps others is left out of the spans, as before.
    #[test]
    fn never_stale_leaves_overlapping_views_out() {
        let mut spans = Spans { rule: Rule::Never, ..Default::default() };
        assert!(spans.note(1, 0x1000, 0x3000, true).is_empty());
        assert!(spans.note(2, 0x2000, 0x4000, true).is_empty());
        assert!(spans.note(3, 0x1000, 0x2000, true).is_empty());
        assert_eq!(spans.slots_in(0, u64::MAX), [1]);
    }

    /// The rule until run 188 (`VICTORY_STALE_TEXTURES=overlap`): a view
    /// written over memory that older views describe otherwise makes
    /// those stale; views of the same span are one texture's.
    #[test]
    fn a_newer_view_of_other_memory_makes_the_older_stale() {
        let mut spans = Spans { rule: Rule::Overlap, ..Default::default() };
        // Three textures side by side, the first in two slots.
        assert!(spans.note(1, 0x1000, 0x3000, true).is_empty());
        assert!(spans.note(2, 0x1000, 0x3000, true).is_empty());
        assert!(spans.note(3, 0x3000, 0x4000, true).is_empty());
        assert!(spans.note(4, 0x8000, 0x9000, true).is_empty());
        // The same slot written with the same span again: nothing changes.
        assert!(spans.note(2, 0x1000, 0x3000, true).is_empty());
        assert_eq!(spans.slots_in(0x2000, 0x3800), [1, 2, 3]);
        assert_eq!(spans.slots_in(0x4000, 0x8000), [] as [u32; 0]);
        // A draw makes a slot whose view overlaps them: left out, nothing stale.
        assert!(spans.note(9, 0x2000, 0x3800, false).is_empty());
        assert_eq!(spans.slots_in(0x2000, 0x3800), [1, 2, 3]);
        // The title writes a texture over the end of the first and all of
        // the second: their three slots are stale.
        let mut stale = spans.note(5, 0x2000, 0x4000, true);
        stale.sort_unstable();
        assert_eq!(stale, [1, 2, 3]);
        assert_eq!(spans.slots_in(0, u64::MAX), [5, 4]);
        // Another start in the same memory: stale in turn. Another length
        // from the same start too.
        assert_eq!(spans.note(6, 0x2800, 0x3000, true), [5]);
        assert_eq!(spans.note(7, 0x2800, 0x2c00, true), [6]);
        // A slot that moves to another texture leaves its span behind.
        assert!(spans.note(7, 0x8000, 0x9000, true).is_empty());
        assert_eq!(spans.slots_in(0x2800, 0x2c00), [] as [u32; 0]);
        assert_eq!(spans.slots_in(0x8000, 0x8001), [4, 7]);
        spans.forget(4);
        spans.forget(7);
        assert!(spans.by_start.is_empty() && spans.by_slot.is_empty());
    }

    /// Memory the runtime maps under a slot's texture makes the slot due
    /// again from the next frame; a stale slot leaves the queue.
    #[test]
    fn remapped_memory_makes_its_texture_slots_due() {
        let Some(heap) = HostHeap::new(false, 8) else {
            return; // no host GPU
        };
        let slots = |at: u64| -> Vec<u32> { heap.texture_slots_due(at, 8).0.into_iter().map(|d| d.0).collect() };
        // 64x64 BC7, one mip, at an address no test and no title uses.
        let at = 0x7fee_0000_0000u64;
        let view = |address: u64, width: u32| {
            let mut desc = [0u32; 16];
            (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
            View::Placed(false, [3, 0, 0, 0, width, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0], desc)
        };
        let len = crate::resource::placed_bytes(&[3, 0, 0, 0, 64, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0]).unwrap();
        assert!(heap.note_buffer(1, Some(&view(at, 64)), false).is_empty());
        let (queued, write) = heap.texture_slots_due(u64::MAX, 8).0[0];
        assert_eq!(queued, 1);
        heap.texture_slot_done(1, write, None);
        assert_eq!(slots(u64::MAX), []);
        // Memory elsewhere: nothing. Under the texture: due from the next frame.
        remapped((at + 2 * len) as usize, 0x1000);
        remapped(at as usize, 0x1000);
        assert_eq!(heap.texture_slots_remapped(50), 1);
        assert_eq!(slots(50), []);
        assert_eq!(slots(51), [1]);
        // A wider texture written at the same address: slot 1 is stale.
        assert_eq!(heap.note_buffer(2, Some(&view(at, 128)), false), [(1, 0)]);
        assert_eq!(slots(u64::MAX), [2]);
    }

    /// A write of no placed texture view forgets the slot in the spans
    /// whether it goes by their lock or not (`spans_quick`): slots that are
    /// in them stay marked, also one another's view made stale.
    #[test]
    fn writes_of_other_views_leave_the_spans_as_under_their_lock() {
        let Some(heap) = HostHeap::new(false, 8) else {
            return; // no host GPU
        };
        let marked = |slot: u32| heap.spanned.all(|_| true).contains(&slot);
        let at = 0x7fed_0000_0000u64;
        let view = |address: u64, width: u32| {
            let mut desc = [0u32; 16];
            (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
            View::Placed(false, [3, 0, 0, 0, width, 0, 64, 0x1_0001, 98, 1, 0, 0x105, 0, 0], desc)
        };
        assert!(heap.note_buffer(1, Some(&view(at, 64)), false).is_empty());
        assert!(marked(1) && !marked(2));
        // Slot 1 made stale by slot 2: out of `by_slot`, still in `first`.
        assert_eq!(heap.note_buffer(2, Some(&view(at, 128)), false), [(1, 0)]);
        assert!(marked(1) && marked(2));
        assert!(heap.placed.lock().unwrap().first.contains_key(&1));
        // Written with no view: forgotten, under the lock, and unmarked.
        assert!(heap.note_buffer(1, None, false).is_empty());
        assert!(!marked(1) && !heap.placed.lock().unwrap().first.contains_key(&1));
        // A slot never in the spans: nothing there to change.
        assert!(heap.note_buffer(3, None, false).is_empty());
        assert!(heap.note_buffer(2, None, false).is_empty());
        let spans = heap.placed.lock().unwrap();
        assert!(spans.by_slot.is_empty() && spans.by_start.is_empty() && spans.first.is_empty());
        assert!(heap.spanned.all(|_| true).is_empty());
    }

    #[test]
    fn a_set_of_slots_holds_what_was_put_in() {
        let set = Slots::new(200);
        for slot in [199, 0, 64, 63, 130, 64] {
            set.put(slot);
        }
        assert_eq!(set.all(|_| true), [0, 63, 64, 130, 199]);
        assert_eq!(set.all(|slot| slot % 2 == 0), [0, 64, 130]);
        assert!(set.remove(64) && !set.remove(64) && !set.remove(5));
        assert_eq!(set.take(), [0, 63, 130, 199]);
        assert!(set.take().is_empty());
    }

    /// A slot a draw read through a table leaves the queue; the title's
    /// next write of it waits for its draw, and is due after the grace
    /// frames if none reads it.
    #[test]
    fn slots_read_through_tables_leave_the_texture_queue() {
        let Some(heap) = HostHeap::new(false, 8) else {
            return; // no host GPU
        };
        let frame = 100;
        let slots = |at: u64| -> Vec<u32> { heap.texture_slots_due(at, 8).0.into_iter().map(|d| d.0).collect() };
        let texture = View::Placed(false, [3, 0, 0, 0, 4, 0, 4, 0x1_0001, 28, 1, 0, 0x105, 0, 0], [0; 16]);
        assert!(is_texture_view(&texture));
        heap.queue_texture(2, true, false, frame);
        heap.queue_texture(3, true, false, frame);
        assert_eq!(slots(frame), [3, 2]);
        heap.tabled_in(3, true, frame);
        assert_eq!(slots(frame), [2]);
        // Made in place by the draw that read it: still out.
        heap.queue_texture(3, true, true, frame);
        assert_eq!(slots(frame), [2]);
        // Written again in the next frame: due once the grace frames have
        // passed without a draw that reads it.
        heap.queue_texture(3, true, false, frame + 1);
        assert_eq!(slots(frame + TABLED_GRACE), [2]);
        assert_eq!(slots(frame + 1 + TABLED_GRACE), [3, 2]);
        // The draw comes after all: out again.
        heap.tabled_in(3, true, frame + 1);
        assert_eq!(slots(u64::MAX), [2]);
        // A slot of a table no draw read stays queued; its next write waits.
        heap.tabled_in(2, false, frame + 1);
        assert_eq!(slots(frame + 1), [2]);
        heap.queue_texture(2, true, false, frame + 2);
        assert_eq!(slots(frame + 2), []);
        // Long after the last table, a write is due at once.
        heap.queue_texture(2, true, false, frame + 3 + TABLED_FRAMES);
        assert_eq!(slots(frame + 3 + TABLED_FRAMES), [2]);
        // Notes that change nothing (taken out of a queue that does not
        // hold the slot, made as the queue holds it) leave it as it is,
        // and its marks say what it holds.
        let marks = |heap: &HostHeap| (0..8).map(|i| heap.queued(i)).collect::<Vec<_>>();
        let held = |queued: &[u32]| (0..8).map(|i| queue_marks().then_some(queued.contains(&i))).collect::<Vec<_>>();
        assert_eq!(marks(&heap), held(&[2]));
        heap.queue_texture(5, false, false, frame + 4 + TABLED_FRAMES);
        heap.queue_texture(2, true, true, frame + 4 + TABLED_FRAMES);
        heap.tabled_in(6, true, frame + 4 + TABLED_FRAMES);
        assert_eq!(slots(u64::MAX), [2]);
        assert_eq!(marks(&heap), held(&[2]));
        heap.queue_texture(2, false, false, frame + 5 + TABLED_FRAMES);
        assert_eq!(slots(u64::MAX), []);
        assert_eq!(marks(&heap), held(&[]));
    }

    /// A slot written after its first table read of a frame waits for its
    /// grace frames; a later read in that frame takes it out only with
    /// `VICTORY_TABLED_REREAD=1` (`tabled_in_as`'s `reread`).
    #[test]
    fn a_slot_written_after_its_read_leaves_at_the_next_read_when_asked() {
        let Some(heap) = HostHeap::new(false, 8) else {
            return; // no host GPU
        };
        if !tabled_out() || !queue_marks() {
            return;
        }
        let frame = 200;
        let slots = |at: u64| -> Vec<u32> { heap.texture_slots_due(at, 8).0.into_iter().map(|d| d.0).collect() };
        heap.tabled_in_as(4, true, frame, true);
        heap.queue_texture(4, true, false, frame);
        assert_eq!(slots(frame + TABLED_GRACE - 1), []);
        assert_eq!(slots(frame + TABLED_GRACE), [4]);
        // Read again in that frame, as before: it stays.
        heap.tabled_in_as(4, true, frame, false);
        assert_eq!(slots(frame + TABLED_GRACE), [4]);
        // With the re-read: out, and counted.
        let before = TABLED_WRITES[2].load(std::sync::atomic::Ordering::Relaxed);
        heap.tabled_in_as(4, true, frame, true);
        assert_eq!(slots(u64::MAX), []);
        assert!(TABLED_WRITES[2].load(std::sync::atomic::Ordering::Relaxed) > before);
        assert!(!heap.texture_slot_queued(4));
        // A slot not queued: nothing to take out.
        heap.tabled_in_as(5, true, frame, true);
        heap.tabled_in_as(5, true, frame, true);
        assert_eq!(slots(u64::MAX), []);
    }

    /// The slots due come in their order with what the queue knew of each
    /// (a slot uploaded whole and waiting for a look again), as asked slot
    /// by slot.
    #[test]
    fn the_slots_due_come_with_what_is_known_of_them() {
        let mut q = TextureQueue::default();
        for i in 0..4u32 {
            q.written(30 + i, 1, 0, false);
        }
        let write = |q: &TextureQueue, index: u32| q.due(u64::MAX, 100).iter().find(|d| d.0 == index).unwrap().1;
        let w31 = write(&q, 31);
        q.recheck(31, w31, 5, (0x2000, 4096), 9, 0, 2);
        let w32 = write(&q, 32);
        q.later(32, w32, 2, 4);
        let (order, known) = q.due_and_census(u64::MAX).0.ordered(100);
        assert_eq!(order, q.due(u64::MAX, 100));
        assert_eq!(known.len(), order.len());
        for (&(index, _), knew) in order.iter().zip(&known) {
            assert_eq!(*knew, q.checked(index));
        }
        assert_eq!(known.iter().filter(|k| k.is_some()).count(), 1);
        let (order, known) = q.due_and_census(u64::MAX).0.ordered(1);
        assert_eq!((order.len(), known.len()), (1, 1));
    }

    /// What the pass tells of several slots under one take of the lock ends
    /// as told slot by slot.
    #[test]
    fn slots_told_together_end_as_told_one_at_a_time() {
        let (Some(a), Some(b)) = (HostHeap::new(false, 8), HostHeap::new(false, 8)) else {
            return; // no host GPU
        };
        for heap in [&a, &b] {
            for i in 0..6 {
                heap.queue_texture(i, true, false, 10);
            }
        }
        let due = |heap: &HostHeap, at: u64| heap.texture_slots_due(at, 8).0;
        let handed = due(&a, u64::MAX);
        assert_eq!(handed, due(&b, u64::MAX));
        let w = |i: u32| handed.iter().find(|d| d.0 == i).unwrap().1;
        let what = [
            (0, Told::Done(None)),
            (1, Told::Done(Some((12, 4096)))),
            (2, Told::Recheck(14, (0x1000, 64), 7, 0, 10)),
            (3, Told::Later(10, 4)),
            (4, Told::Held(30)),
            // A write the queue does not hold any more: dropped.
            (5, Told::Done(None)),
        ];
        let mut told: Vec<_> = what.iter().map(|&(i, t)| (i, if i == 5 { 0 } else { w(i) }, 10, t)).collect();
        a.texture_slots_told(&mut told);
        assert!(told.is_empty());
        b.texture_slot_done(0, w(0), None);
        b.texture_slot_done(1, w(1), Some((12, 4096)));
        b.texture_slot_recheck(2, w(2), 14, (0x1000, 64), 7, 0, 10);
        b.texture_slot_later(3, w(3), 10, 4);
        b.texture_slot_held(4, w(4), 30);
        b.texture_slot_done(5, 0, None);
        for at in [10, 11, 12, 14, 30, u64::MAX] {
            assert_eq!(due(&a, at), due(&b, at), "due at {at}");
        }
        for i in 0..6 {
            assert_eq!(a.texture_slot_checked(i), b.texture_slot_checked(i));
            assert_eq!(a.texture_slot_mapped(i), b.texture_slot_mapped(i));
            assert_eq!(a.texture_slot_write(i).map(|w| w != 0), b.texture_slot_write(i).map(|w| w != 0));
        }
    }

    /// The queue's marks say which slots it holds, by the write of each
    /// entry: set by writes and memory made due, kept by looks, uploads in
    /// part and makes of a slot it holds, cleared when the slot leaves.
    #[test]
    fn the_texture_queue_marks_what_it_holds() {
        let marks = std::sync::Arc::new(QueueMarks::new(32));
        let mut q = TextureQueue::with_marks(marks.clone());
        let write = |q: &TextureQueue, index: u32| q.due(u64::MAX, 100).iter().find(|d| d.0 == index).unwrap().1;
        q.written(1, 1, 0, false);
        q.written(2, 1, 0, false);
        let w1 = write(&q, 1);
        assert_eq!(marks.get(1), Some(w1));
        // Made as it is held: the entry and its mark stay.
        q.written(1, 2, 0, true);
        assert_eq!(marks.get(1), Some(w1));
        q.done(1, w1);
        assert_eq!(marks.get(1), Some(0));
        // Written again; a done of the old write changes nothing.
        q.written(1, 3, 0, false);
        let w1b = write(&q, 1);
        q.done(1, w1);
        assert_eq!(marks.get(1), Some(w1b));
        // Made due by memory: the new write is marked.
        q.changed(1, 4, 5);
        assert_eq!(marks.get(1), Some(write(&q, 1)));
        assert_ne!(marks.get(1), Some(w1b));
        // Looks, uploads in part and looks again keep entry and mark.
        let w2 = write(&q, 2);
        q.later(2, w2, 4, 4);
        q.partly(2, w2, 6, 4096);
        q.recheck(2, w2, 8, (0x1000, 4096), 7, 0, 6);
        q.hold(2, w2, 9);
        assert_eq!(marks.get(2), Some(w2));
        q.remove(2);
        assert_eq!(marks.get(2), Some(0));
        assert!(q.take_out(1));
        assert!(!q.take_out(1));
        assert_eq!(marks.get(1), Some(0));
        // Past the marks: not known.
        assert_eq!(marks.get(32), None);
        // A queue made without marks works as one with them.
        let mut plain = TextureQueue::default();
        plain.written(40, 1, 0, false);
        assert!(plain.take_out(40));
    }

    /// Dense swap-remove, in-place overwrite, cold `checked` (both `print != 0`
    /// and `print == 0`) and `mapped` side maps, and lock-free `QueueMarks`
    /// shadows (`writes`, `has_held`) all stay strictly consistent.
    #[test]
    fn dense_texture_queue_invariants_and_cold_maps() {
        let marks = std::sync::Arc::new(QueueMarks::new(64));
        let mut q = TextureQueue::with_marks(marks.clone());
        let check_invariants = |q: &TextureQueue| {
            assert_eq!(q.entries.len(), q.by_slot.len());
            assert_eq!(q.marks.writes(), q.writes);
            assert_eq!(q.marks.has_held(), !q.held.is_empty());
            let mut checked_count = 0usize;
            let mut mapped_count = 0usize;
            for (pos, e) in q.entries.iter().enumerate() {
                assert_eq!(q.by_slot.get(&e.index), Some(&(pos as u32)));
                assert_eq!(q.marks.get(e.index), Some(e.write));
                if e.flags & FLAG_CHECKED != 0 {
                    checked_count += 1;
                    let c = q.checked.get(&e.index).expect("FLAG_CHECKED must be in checked map");
                    assert_ne!(c.2, 0);
                } else {
                    assert!(!q.checked.contains_key(&e.index));
                }
                if e.flags & FLAG_MAPPED != 0 {
                    mapped_count += 1;
                    let &m = q.mapped.get(&e.index).expect("FLAG_MAPPED must be in mapped map");
                    assert!(m >= 1);
                } else {
                    assert!(!q.mapped.contains_key(&e.index));
                }
            }
            assert_eq!(q.checked.len(), checked_count);
            assert_eq!(q.mapped.len(), mapped_count);
            for at in [0, 5, 10, 25, u64::MAX] {
                assert_eq!(q.due_and_census(at).1, q.census(at));
            }
        };

        for slot in [10u32, 20, 30, 40, 50] {
            q.written(slot, 1, 0, false);
        }
        check_invariants(&q);
        assert!(!marks.has_held());

        // `partly` sets FLAG_MAPPED; `recheck(print != 0)` clears FLAG_MAPPED and sets FLAG_CHECKED.
        let w10 = q.entry(10).unwrap().write;
        q.partly(10, w10, 6, 4096);
        assert_eq!(q.mapped(10), 4096);
        assert_eq!(q.checked(10), None);
        assert!(q.was_uploaded(10));
        check_invariants(&q);

        q.recheck(10, w10, 8, (0x1000, 4096), 0xabc, 1, 5);
        assert_eq!(q.mapped(10), 0);
        assert_eq!(q.checked(10), Some((0x1000, 4096, 0xabc, 1, 5)));
        check_invariants(&q);

        // `partly` after `recheck` keeps `checked` untouched (exact parity).
        q.partly(10, w10, 9, 8192);
        assert_eq!(q.mapped(10), 8192);
        assert_eq!(q.checked(10), Some((0x1000, 4096, 0xabc, 1, 5)));
        check_invariants(&q);

        // In-place overwrite reuses slot position and clears both cold maps.
        let pos10 = q.by_slot[&10];
        q.written(10, 10, 10, false);
        assert_eq!(q.by_slot[&10], pos10);
        assert_eq!(q.mapped(10), 0);
        assert_eq!(q.checked(10), None);
        assert!(!q.was_uploaded(10));
        check_invariants(&q);

        // `recheck` with `print == 0` clears FLAG_CHECKED and removes from cold `checked` map.
        let w20 = q.entry(20).unwrap().write;
        q.recheck(20, w20, 12, (0x2000, 1024), 99, 0, 5);
        assert!(q.checked(20).is_some());
        check_invariants(&q);
        q.recheck(20, w20, 14, (0x2000, 1024), 0, 1, 5);
        assert_eq!(q.checked(20), None);
        assert_eq!(q.entry(20).unwrap().flags & FLAG_CHECKED, 0);
        check_invariants(&q);

        // `hold` / `room` toggle `marks.has_held()`.
        let w30 = q.entry(30).unwrap().write;
        q.hold(30, w30, 100);
        assert!(marks.has_held());
        check_invariants(&q);
        assert_eq!(q.room(10), 1);
        assert!(!marks.has_held());
        check_invariants(&q);

        // `changed` overwrites in place, clears cold maps, and preserves min `due`.
        let w40 = q.entry(40).unwrap().write;
        q.partly(40, w40, 3, 2048);
        let pos40 = q.by_slot[&40];
        q.changed(40, 11, 20);
        assert_eq!(q.by_slot[&40], pos40);
        assert_eq!(q.entry(40).unwrap().due, 3);
        assert_eq!(q.mapped(40), 0);
        check_invariants(&q);

        // Swap-remove from front (moves last element into pos 0), middle, and back.
        let w50 = q.entry(50).unwrap().write;
        q.recheck(50, w50, 5, (0x5000, 512), 55, 0, 2);
        check_invariants(&q);
        assert!(q.take_out(10)); // front
        assert_eq!(marks.get(10), Some(0));
        check_invariants(&q);
        assert!(q.take_out(30)); // middle
        assert_eq!(marks.get(30), Some(0));
        check_invariants(&q);
        assert!(q.take_out(50)); // moved element with checked metadata
        assert_eq!(marks.get(50), Some(0));
        assert_eq!(q.checked(50), None);
        check_invariants(&q);
        assert!(q.take_out(40));
        assert!(q.take_out(20));
        assert!(!q.take_out(20));
        assert!(q.entries.is_empty());
        check_invariants(&q);
    }

    /// `Due::ordered` truncation matches a naive full-sort reference across
    /// `again.len() > max`, `fresh.len() > max`, mixed queues, and edge `max`.
    #[test]
    fn due_ordered_truncation_matches_full_sort() {
        let reference = |q: &TextureQueue, frame: u64, max: usize| -> (Vec<(u32, u64)>, Vec<Option<Checked>>) {
            let mut again: Vec<(u32, u64, Option<Checked>)> = Vec::new();
            let mut fresh: Vec<(u32, u64)> = Vec::new();
            for e in &q.entries {
                if e.due <= frame {
                    let mapped = e.flags & FLAG_MAPPED != 0;
                    if e.looks > 0 || mapped || e.flags & FLAG_SOON != 0 {
                        again.push((e.index, e.write, q.checked(e.index)));
                    } else {
                        fresh.push((e.index, e.write));
                    }
                }
            }
            again.sort_unstable_by_key(|e| std::cmp::Reverse(e.1));
            fresh.sort_unstable_by_key(|e| std::cmp::Reverse(e.1));
            let mut order: Vec<(u32, u64)> = again.iter().map(|&(i, w, _)| (i, w)).collect();
            let mut known: Vec<Option<Checked>> = again.iter().map(|a| a.2).collect();
            let (mut new, mut old) = (0, fresh.len());
            while new < old && order.len() < max {
                order.push(fresh[new]);
                new += 1;
                if new < old && order.len() < max {
                    old -= 1;
                    order.push(fresh[old]);
                }
            }
            order.truncate(max);
            known.resize(order.len(), None);
            (order, known)
        };

        // Mixed queue: 11 `again` (recheck, partly, later) + 17 `fresh`, scrambled write order.
        let mut mixed = TextureQueue::default();
        for i in 0..28u32 {
            mixed.written(100 + i, 1, 0, false);
        }
        // Rewrite a subset to scramble entry order vs write order.
        for i in [3u32, 19, 7, 25, 11, 0, 14] {
            mixed.written(100 + i, 2, 0, false);
        }
        for (k, i) in [0u32, 2, 5, 7, 9, 11, 13, 15, 17, 19, 21].into_iter().enumerate() {
            let slot = 100 + i;
            let w = mixed.entry(slot).unwrap().write;
            match k % 3 {
                0 => mixed.recheck(slot, w, 5, (0x1000 * (u64::from(i) + 1), 4096), u64::from(i) + 1, k as u8, 2),
                1 => mixed.partly(slot, w, 5, 1024 * (u64::from(i) + 1)),
                _ => mixed.later(slot, w, 3, 2),
            }
        }
        for max in 0..=32 {
            let got = mixed.due_and_census(20).0.ordered(max);
            let want = reference(&mixed, 20, max);
            assert_eq!(got, want, "mixed mismatch at max={max}");
        }

        // Pure fresh queue (`fresh.len() > max` for odd/even `max`, `max == 1`, etc.).
        let mut fresh_only = TextureQueue::default();
        for i in 0..23u32 {
            fresh_only.written(200 + ((i * 7) % 23), 1, 0, false);
        }
        for max in 0..=25 {
            let got = fresh_only.due_and_census(10).0.ordered(max);
            let want = reference(&fresh_only, 10, max);
            assert_eq!(got, want, "fresh-only mismatch at max={max}");
        }

        // Pure again queue (`again.len() > max`).
        let mut again_only = TextureQueue::default();
        for i in 0..15u32 {
            again_only.written(300 + i, 1, 0, false);
            let w = again_only.entry(300 + i).unwrap().write;
            again_only.recheck(300 + i, w, 4, (0x8000, 4096), u64::from(i) + 1, 0, 1);
        }
        for max in 0..=17 {
            let got = again_only.due_and_census(10).0.ordered(max);
            let want = reference(&again_only, 10, max);
            assert_eq!(got, want, "again-only mismatch at max={max}");
        }
    }

    /// `QueueBatch` safety: a deferred `RemoveIf` with a stale write number
    /// never removes a newer concurrent write, and batched `Write`/`RemoveIf`
    /// sequences match unbatched updates identically.
    #[test]
    fn queue_batch_remove_if_never_clobbers_newer_write_and_matches_unbatched() {
        let marks = std::sync::Arc::new(QueueMarks::new(32));
        let mut q = TextureQueue::with_marks(marks.clone());
        for slot in 1..=5u32 {
            q.written(slot, 10, 0, false);
        }
        let w2_old = marks.get(2).unwrap();
        let w3_cur = marks.get(3).unwrap();
        let w4_cur = marks.get(4).unwrap();

        // Concurrent newer write on slot 2 before the batch flushes.
        q.written(2, 11, 0, false);
        let w2_new = marks.get(2).unwrap();
        assert_ne!(w2_new, w2_old);

        let mut batch = QueueBatch::default();
        for op in [
            QueueOp::RemoveIf { index: 2, write: w2_old },
            QueueOp::RemoveIf { index: 3, write: w3_cur },
            QueueOp::Write { index: 4, frame: 12, due: 0, seen: true },
            QueueOp::Write { index: 6, frame: 12, due: 15, seen: false },
        ] {
            batch.seen_bits |= 1u64 << (op.index() & 63);
            batch.ops.push(op);
        }
        assert!(batch.has_slot(2) && batch.has_slot(6) && !batch.has_slot(7));
        batch.apply(&mut q);
        assert!(batch.ops.is_empty() && batch.seen_bits == 0);

        // Slot 2 survived because `w2_old != w2_new`; slot 3 was removed;
        // slot 4 kept its original write (`seen = true`); slot 6 was inserted.
        assert_eq!(marks.get(2), Some(w2_new));
        assert_eq!(marks.get(3), Some(0));
        assert_eq!(q.entry(3), None);
        assert_eq!(marks.get(4), Some(w4_cur));
        assert_eq!(q.entry(6).map(|e| e.due), Some(15));

        // Full batched vs unbatched parity through `HostHeap::queue_texture_inner`
        // across > `QueueBatch::LIMIT` ops including same-slot transitions.
        let (Some(a), Some(b)) = (HostHeap::new(false, 128), HostHeap::new(false, 128)) else {
            return; // no host GPU
        };
        let mut heap_batch = QueueBatch::default();
        for i in 0..100u32 {
            let slot = i % 80;
            let texture = i % 5 != 0;
            let seen = i % 7 == 0;
            let frame = 50 + u64::from(i / 20);
            a.queue_texture_inner(slot, texture, seen, frame, Some(&mut heap_batch));
            b.queue_texture_inner(slot, texture, seen, frame, None);
        }
        // Same-slot Write -> Remove -> Write within a single un-flushed batch.
        for &(slot, texture, seen) in &[
            (5u32, true, false),
            (5, false, false),
            (6, true, false),
            (6, true, true),
            (6, false, false),
            (6, true, false),
        ] {
            a.queue_texture_inner(slot, texture, seen, 60, Some(&mut heap_batch));
            b.queue_texture_inner(slot, texture, seen, 60, None);
        }
        heap_batch.flush(&a);

        for at in [50, 60, 100, u64::MAX] {
            let (oa, ka, ca) = a.texture_slots_due_known(at, 200);
            let (ob, kb, cb) = b.texture_slots_due_known(at, 200);
            assert_eq!(oa, ob, "order mismatch at frame {at}");
            assert_eq!(ka, kb, "known mismatch at frame {at}");
            assert_eq!(ca, cb, "census mismatch at frame {at}");
        }
        assert_eq!(a.texture_news().0, b.texture_news().0);
        for slot in 0..80u32 {
            assert_eq!(a.texture_slot_write(slot), b.texture_slot_write(slot));
        }
    }

    #[test]
    fn dynamic_slots_are_held_until_released() {
        let Some(heap) = HostHeap::new(false, 4) else {
            return; // no host GPU
        };
        let a = heap.dynamic(heap.dynamic - 100).unwrap();
        let b = heap.dynamic(60).unwrap();
        assert_eq!((a, b), (4, 4 + heap.dynamic - 100));
        // 40 left at the end: 50 do not fit until something is given back.
        assert_eq!(heap.dynamic(50), None);
        heap.release_many(heap.id(), &[(a, 50)]);
        assert_eq!(heap.dynamic(50), Some(4));
        assert_eq!(heap.dynamic(40), Some(4 + heap.dynamic - 40));
    }

    #[test]
    fn dynamic_slots_are_given_back_only_to_the_heap_that_took_them() {
        let (Some(a), Some(b)) = (HostHeap::new(false, 4), HostHeap::new(false, 4)) else {
            return; // no host GPU
        };
        assert_ne!(a.id(), b.id());
        let first = a.dynamic(2).unwrap();
        let after_alloc = a.free.load(std::sync::atomic::Ordering::Relaxed);
        a.release_many(b.id(), &[(first, 2)]);
        assert_eq!(
            a.free.load(std::sync::atomic::Ordering::Relaxed),
            after_alloc,
            "releasing with another heap's identity must not free slots"
        );
        a.release_many(a.id(), &[(first, 2)]);
        assert_eq!(a.free.load(std::sync::atomic::Ordering::Relaxed), after_alloc + 2);
    }

    #[test]
    fn dynamic_search_can_find_a_run_across_the_cursor() {
        let Some(heap) = HostHeap::new(false, 4) else {
            eprintln!("no host descriptor heap; skipped");
            return;
        };
        let first = heap.dynamic(1).unwrap();
        let left = heap.dynamic(2).unwrap();
        let right = heap.dynamic(2).unwrap();
        let rest = heap.dynamic(heap.dynamic - 5).unwrap();
        assert_eq!((first, left, right, rest), (4, 5, 7, 9));

        // Reallocating the left half puts the cursor back in the middle.
        heap.release_many(heap.id(), &[(left, 2)]);
        assert_eq!(heap.dynamic(2), Some(left));
        heap.release_many(heap.id(), &[(left, 2)]);
        heap.release_many(heap.id(), &[(right, 2)]);
        assert_eq!(heap.dynamic(4), Some(left));
        assert_eq!(heap.dynamic(1), None);

        // A free slot at each physical end does not form a two-slot range.
        heap.release_many(heap.id(), &[(first, 1)]);
        let last = first + heap.dynamic - 1;
        heap.release_many(heap.id(), &[(last, 1)]);
        assert_eq!(heap.dynamic(2), None);
    }

    #[test]
    fn dynamic_slots_populate_and_clear_view_metadata() {
        use victory_shader::emit::{SLOT_VIEW_ADDRESSES_OFFSET, VIEW_INTEGER, VIEW_SIGNED};
        let Some(heap) = HostHeap::new(false, 4) else {
            return; // no host GPU
        };
        let Some((_, _, data)) = heap.strides else {
            panic!("view heap should allocate strides table");
        };
        let read_stride = |slot: u32| -> u32 {
            // SAFETY: inside `SLOT_STRIDES_COUNT` mapping of `heap.strides`.
            unsafe { *(data as *const u32).add(slot as usize) }
        };
        let read_address = |slot: u32| {
            let offset = SLOT_VIEW_ADDRESSES_OFFSET as usize + slot as usize * 8;
            // SAFETY: these dynamic slots are inside the aligned address table.
            unsafe {
                AtomicU64::from_ptr((data as *mut u8).add(offset).cast()).load(Ordering::Relaxed)
            }
        };
        let memory = vec![0u64; 1 << 11];
        let addr = (memory.as_ptr() as u64).next_multiple_of(4096);
        let placed_typed = |uav: bool, dxgi_fmt: u32, elems: u32| {
            let resource: [u32; 14] = [1, 0, 0, 0, 4096, 0, 1, 1 | 1 << 16, 0, 1, 0, 1, 0, 0];
            let mut desc = [0u32; 16];
            // [format, dim=1 (buffer), mapping/pad, ..., num_elements @6, stride @7, flags @8]
            let words = if uav {
                [dxgi_fmt, 1, 0, 0, elems, 0, 0, 0, 0, 0]
            } else {
                [dxgi_fmt, 1, 5768, 0, 0, 0, elems, 0, 0, 0]
            };
            desc[..10].copy_from_slice(&words);
            (desc[10], desc[11]) = (addr as u32, (addr >> 32) as u32);
            View::Placed(uav, resource, desc)
        };

        let s0 = heap.dynamic(4).unwrap();
        // R16G16B16A16_UINT (12): 8 bytes + VIEW_INTEGER
        let u16x4 = placed_typed(true, 12, 64);
        heap.make_at_into(s0, &u16x4, &mut TableBatch::default());
        assert_eq!(read_stride(s0), 8 | VIEW_INTEGER);

        // R16_SINT (59): 2 bytes + VIEW_INTEGER | VIEW_SIGNED
        let s16 = placed_typed(false, 59, 64);
        heap.make_at_into(s0 + 1, &s16, &mut TableBatch::default());
        assert_eq!(read_stride(s0 + 1), 2 | VIEW_INTEGER | VIEW_SIGNED);

        // R16G16B16A16_FLOAT (10): 8 bytes, no integer bits
        let f16x4 = placed_typed(true, 10, 64);
        heap.make_at_into(s0 + 2, &f16x4, &mut TableBatch::default());
        assert_eq!(read_stride(s0 + 2), 8);

        assert_eq!(
            [read_address(s0), read_address(s0 + 1), read_address(s0 + 2)],
            [addr; 3]
        );

        // Clearing / nulling / raw views overwrite stale metadata.
        heap.make_null(s0);
        assert_eq!(read_stride(s0), 0);
        heap.null_raw_at(s0 + 1);
        assert_eq!(read_stride(s0 + 1), 0);
        heap.null_raw_uav_at(s0 + 2);
        assert_eq!(read_stride(s0 + 2), 0);

        assert_eq!(
            [read_address(s0), read_address(s0 + 1), read_address(s0 + 2)],
            [0; 3]
        );

        // Both the first copy and the cache hit must populate the destination's metadata.
        let mut slot_mem = [0u32; 8];
        crate::descriptor::record(slot_mem.as_mut_ptr() as u64, u16x4);
        let rec = [slot_mem[0], slot_mem[1], slot_mem[2]];
        assert!(heap.make_listed(0x1234, rec, s0).is_some());
        assert_eq!(read_stride(s0), 8 | VIEW_INTEGER);
        heap.make_null(s0 + 3);
        assert_eq!(read_stride(s0 + 3), 0);
        assert!(heap.make_listed(0x1234, rec, s0 + 3).is_some());
        assert_eq!(read_stride(s0 + 3), 8 | VIEW_INTEGER);
        assert_eq!([read_address(s0), read_address(s0 + 3)], [addr; 2]);
    }
}

/// Reusable scratch buffers for batching descriptor copies and resource
/// retirements across a fresh descriptor table's slots ([`HostHeap::flush_table_batch`]).
#[derive(Default)]
pub(crate) struct TableBatch {
    dsts: Vec<D3D12_CPU_DESCRIPTOR_HANDLE>,
    srcs: Vec<D3D12_CPU_DESCRIPTOR_HANDLE>,
    retired: Vec<ID3D12Resource>,
}

impl TableBatch {
    /// Clears all buffered handles and retired resources while keeping capacity.
    pub(crate) fn clear(&mut self) {
        self.dsts.clear();
        self.srcs.clear();
        self.retired.clear();
    }
}

/// What is known of a record a list's tables hold, in that recording of the
/// list ([`HostHeap::make_listed`]).
#[derive(Clone, Copy)]
pub(crate) struct Listed {
    pub(crate) kind: Option<victory_shader::native::ResourceType>,
    pub(crate) texture: bool,
    /// Read at this epoch of the list ([`crate::host::HostList::epoch`]) with
    /// this depth target tested: up to date; and whether it is that target's.
    pub(crate) ready: (u64, usize, bool),
    /// The title's slot last noted for it, and whether the draw read it.
    pub(crate) tabled: Option<(u32, bool)>,
}

struct ListView {
    view: View,
    /// Its descriptor's slot in [`ListViews`]; its raw twin's is the next.
    at: u32,
    twin: bool,
    stride_word: u32,
    address: u64,
    kept: Kept,
    listed: Listed,
}

/// The descriptors a thread made for one recording of a list, by the record
/// they were made from, in a heap the card does not see.
///
/// The title's culling and lighting dispatches each bind a table of their own
/// that differs in one constant buffer, and the same thirty views beside it:
/// each was found, checked, made and brought up to date anew for every
/// dispatch, some 2,500 indirect dispatches in the one recording job the
/// frame waits for last (timeline waits-2: 24 of 65 ms). Here a list makes a
/// view once, as it makes a table once (`crate::draw::State::tables`), and
/// copies its descriptor.
struct ListViews {
    recording: u64,
    heap: ID3D12DescriptorHeap,
    step: usize,
    start: usize,
    made: std::collections::HashMap<[u32; 3], ListView, std::hash::BuildHasherDefault<crate::host::AddressHash>>,
}

impl ListViews {
    const SLOTS: u32 = 8192;

    fn new() -> Option<ListViews> {
        let host = host()?;
        // SAFETY: plain object creation.
        unsafe {
            let heap: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: Self::SLOTS,
                    ..Default::default()
                })
                .ok()?;
            let step = host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            Some(ListViews { recording: 0, heap, step, start, made: Default::default() })
        }
    }

    fn slot(&self, i: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        debug_assert!(i < Self::SLOTS && !windows::core::Interface::as_raw(&self.heap).is_null());
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.start + i as usize * self.step }
    }
}

thread_local! {
    static LIST_VIEWS: std::cell::RefCell<Option<ListViews>> = const { std::cell::RefCell::new(None) };
}

/// Notes what is known of the record `words` in `recording`.
pub(crate) fn note_listed(recording: u64, words: [u32; 3], listed: Listed) {
    LIST_VIEWS.with(|views| {
        if let Some(views) = views.borrow_mut().as_mut().filter(|v| v.recording == recording)
            && let Some(made) = views.made.get_mut(&words)
        {
            made.listed = listed;
        }
    });
}

/// Whether a list makes a view its tables hold once (`VICTORY_LIST_VIEWS=0`:
/// for every table).
pub(crate) fn list_views() -> bool {
    crate::toggled!("VICTORY_LIST_VIEWS")
}

#[cfg(test)]
mod zero_alloc_tests {
    use super::*;

    #[test]
    fn keep_ref_skips_clone_on_identity_and_retires_on_replacement() {
        use windows::core::Interface;

        let Some(h) = host() else {
            return; // no host GPU
        };
        let Some(heap) = HostHeap::new(false, 4) else {
            return;
        };
        let s0 = heap.dynamic(1).unwrap();
        let (buf_a, _) = h.upload_buffer(256).expect("upload buffer A");
        let (buf_b, _) = h.upload_buffer(256).expect("upload buffer B");

        assert_eq!(crate::host::references(&buf_a), 1);
        assert_eq!(crate::host::references(&buf_b), 1);

        // First bind takes one COM reference into `kept[s0]`.
        heap.keep_ref(s0, Some(&buf_a));
        assert_eq!(crate::host::references(&buf_a), 2);
        assert_eq!(
            heap.kept_in(s0).as_ref().map(Interface::as_raw),
            Some(buf_a.as_raw())
        );
        #[cfg(feature = "diagnostics")]
        assert_eq!(heap.shows(s0, &buf_a), Some(true));

        // Repeated binds of the same COM resource short-circuit without cloning
        // or pushing duplicates into the retirement queue.
        for _ in 0..16 {
            heap.keep_ref(s0, Some(&buf_a));
        }
        assert_eq!(crate::host::references(&buf_a), 2);
        assert_eq!(
            heap.kept_in(s0).as_ref().map(Interface::as_raw),
            Some(buf_a.as_raw())
        );

        // Replacing with `buf_b` swaps the slot and retires `buf_a`.
        heap.keep_ref(s0, Some(&buf_b));
        assert_eq!(
            heap.kept_in(s0).as_ref().map(Interface::as_raw),
            Some(buf_b.as_raw())
        );
        assert_eq!(crate::host::references(&buf_b), 2);
        // `buf_a` is no longer held by the slot: refcount is 1 (dropped
        // immediately if bury_lag == 0) or 2 (local + retirement queue).
        assert!(matches!(crate::host::references(&buf_a), 1 | 2));
        #[cfg(feature = "diagnostics")]
        {
            assert_eq!(heap.shows(s0, &buf_b), Some(true));
            assert_eq!(heap.shows(s0, &buf_a), Some(false));
        }

        // Clearing to `None` retires `buf_b`; clearing again is a no-op.
        heap.keep_ref(s0, None);
        assert!(heap.kept_in(s0).is_none());
        heap.keep_ref(s0, None);
        assert!(heap.kept_in(s0).is_none());
        assert!(matches!(crate::host::references(&buf_b), 1 | 2));

        heap.release_many(heap.id(), &[(s0, 1)]);
    }

    /// The adaptive split's side of the allocator (VICTORY_VIEW_SPLIT_ADAPTIVE): a slot held
    /// back for the title is never given to a table again, whether it was free (taken at once)
    /// or held by a table (kept when that table gives it back, and listed to be mirrored); the
    /// allocator itself is unchanged, so finding a table's slots costs what it did.
    #[test]
    fn slots_held_back_for_the_title_never_go_to_a_table() {
        let mut slots = DynamicSlots::new(64);
        let split = Split::new(64);
        // A table holds 4..8 when the title's line rises over 0..16.
        slots.take_range(4, 4);
        let taken = split.hold_back(&mut slots, 0, 16);
        assert_eq!(taken, 12, "the free slots under the line are taken for the title at once");
        assert_eq!(split.outstanding.load(std::sync::atomic::Ordering::Relaxed), 4);
        // No run of the allocator starts under the line.
        for n in [1, 2, 7] {
            let first = slots.find_free_run(0, n).unwrap();
            assert!(first >= 16, "a table was given slot {first}, under the title's line");
        }
        // The table gives its slots back: they stay taken, listed for the title.
        let given = slots.release_range(4, 8);
        let mut for_title = Vec::new();
        let kept = split.keep_released(&mut slots, 4, 8, &mut for_title);
        assert_eq!((given, kept), (4, 4));
        assert_eq!(for_title, [4, 5, 6, 7]);
        assert!((0..16).all(|i| slots.taken(i)), "every slot under the line is the title's");
        assert_eq!(split.outstanding.load(std::sync::atomic::Ordering::Relaxed), 0);
        // A second giving back of slots past the line is the allocator's, as before.
        slots.take_range(20, 2);
        let mut none = Vec::new();
        assert_eq!(split.keep_released(&mut slots, 20, 22, &mut none), 0);
        assert!(none.is_empty());
        // The line only rises: title_reaches asks from the old line on, never under it.
        assert_eq!(split.hold_back(&mut slots, 16, 16), 0);
        assert_eq!(split.outstanding.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    /// A title view deferred while a table gives its slot back at the same moment is never lost:
    /// either the view saw the flag clear (and is mirrored directly), or the giving back found
    /// its kept record. Run many times under a barrier.
    #[test]
    fn a_view_deferred_while_its_slot_comes_free_is_never_lost() {
        use std::sync::{Arc, Barrier, Mutex};
        for round in 0..2000u64 {
            let slots = Arc::new(Mutex::new(DynamicSlots::new(64)));
            let split = Arc::new(Split::new(64));
            {
                let mut s = slots.lock().unwrap();
                s.take_range(0, 1); // a table holds slot 0
                split.hold_back(&mut s, 0, 1); // the line rises over it: held back
            }
            let barrier = Arc::new(Barrier::new(2));
            let (base, handle) = (1000u32, 0x5000 + round);
            let viewer = {
                let (split, barrier) = (split.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    split.defer(0, base, handle)
                })
            };
            let releaser = {
                let (split, slots, barrier) = (split.clone(), slots.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    let mut out = Vec::new();
                    {
                        let mut s = slots.lock().unwrap();
                        s.release_range(0, 1);
                        split.keep_released(&mut s, 0, 1, &mut out);
                    }
                    split.take_handles(base, &out)
                })
            };
            let deferred = viewer.join().unwrap();
            let found = releaser.join().unwrap();
            if deferred {
                assert_eq!(found, [(base, handle)], "round {round}: a deferred view's record was not found when its slot came free");
            }
            assert!(split.handles.lock().unwrap().is_empty(), "round {round}: a record was left behind");
            assert!(slots.lock().unwrap().taken(0), "round {round}: the title's slot went back to the tables");
        }
    }

    /// The parts of the slots past the share cover them all, the last slot in the last part,
    /// and a record of zeros has the mark of one never seen.
    #[test]
    fn past_share_parts_and_marks() {
        assert_eq!(past_part(606_783, 606_783, 1_245_184), 0);
        assert_eq!(past_part(1_245_183, 606_783, 1_245_184), PAST_PARTS - 1);
        assert_eq!(past_part(9, 10, 20), 0, "under the share: the first part");
        assert_eq!(past_part(99, 10, 20), PAST_PARTS - 1, "past the end: the last part");
        assert_eq!(past_part(5, 5, 5), 0, "no slots past the share");
        assert_eq!(record_mark(&[0; 32]), 0);
        let mut a = [0u8; 32];
        a[0] = 1;
        let mut b = [0u8; 32];
        b[8] = 1;
        assert_ne!(record_mark(&a), 0);
        assert_ne!(record_mark(&a), record_mark(&b), "the same word in another place is another mark");
    }

    /// The sweep of stale slots never undoes a write the title made in between: a slot seen made
    /// from a dead record but written again (another record) before its lock was taken is left
    /// as it is; one still made from the dead record is made null; one whose record is alive is
    /// not.
    #[test]
    fn a_stale_slot_written_again_keeps_the_new_write() {
        let dead = 7u64 << 32 | 42;
        let new = 8u64 << 32 | 42;
        assert!(stale_release(dead, dead, false), "still the dead record: made null");
        assert!(!stale_release(dead, new, false), "written again in between: the new write wins");
        assert!(!stale_release(dead, new, true), "written again with a live record: kept");
        assert!(!stale_release(dead, dead, true), "the record is alive after all: kept");
        assert!(!stale_release(0, 0, false), "never made from a record");
        assert!(!stale_release(42, 42, false), "a key with no generation is not a view record");
        // Made from a record, then written as a constant view (its key cleared), then the record
        // dies: the sweep leaves the constant view alone.
        assert!(!stale_release(dead, 0, false), "a constant view written over a dead record's slot is kept");
    }

    #[test]
    fn find_free_run_handles_single_multi_wrap_and_fragmentation() {
        let from_bools = |bits: &[bool]| {
            let mut slots = DynamicSlots::new(bits.len());
            for (i, &taken) in bits.iter().enumerate() {
                if taken {
                    slots.take_range(i, 1);
                }
            }
            slots
        };

        // n == 1 from cursor, wrapping around
        let mut taken = from_bools(&[false, true, false, false]);
        assert_eq!(taken.find_free_run(1, 1), Some(2));
        taken.take_range(2, 2);
        assert_eq!(taken.find_free_run(2, 1), Some(0));
        taken.take_range(0, 1);
        assert_eq!(taken.find_free_run(2, 1), None);

        // n > 1 must not wrap across the end of `taken`
        let wrap_blocked = from_bools(&[false, true, true, false, true, false]);
        assert_eq!(wrap_blocked.find_free_run(4, 2), None);
        let wrap_allowed = from_bools(&[false, false, true, false, false, true]);
        assert_eq!(wrap_allowed.find_free_run(4, 2), Some(0));

        // Run crossing cursor from before cursor into second_end
        let cross_cursor = from_bools(&[true, false, false, false, true]);
        assert_eq!(cross_cursor.find_free_run(2, 3), Some(1));

        // Fragmented buffer with no run of length 3
        let fragmented = from_bools(&[false, false, true, false, false, true, false, false]);
        assert_eq!(fragmented.find_free_run(0, 3), None);
    }

    #[test]
    fn dynamic_slots_matches_bool_reference_across_word_boundaries() {
        fn ref_find_in_slice(slice: &[bool], n: usize) -> Option<usize> {
            let mut i = 0;
            while i + n <= slice.len() {
                if let Some(pos) = slice[i..i + n].iter().rposition(|&t| t) {
                    i += pos + 1;
                } else {
                    return Some(i);
                }
            }
            None
        }

        fn ref_find_free_run(taken: &[bool], cursor: usize, n: usize) -> Option<usize> {
            if n == 0 || n > taken.len() || cursor > taken.len() {
                return None;
            }
            if n == 1 {
                return taken[cursor..]
                    .iter()
                    .position(|&t| !t)
                    .map(|p| cursor + p)
                    .or_else(|| taken[..cursor].iter().position(|&t| !t));
            }
            ref_find_in_slice(&taken[cursor..], n)
                .map(|p| cursor + p)
                .or_else(|| {
                    let second_end = cursor.saturating_add(n - 1).min(taken.len());
                    ref_find_in_slice(&taken[..second_end], n)
                })
        }

        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next_u64 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        for len in [0usize, 1, 4, 63, 64, 65, 127, 128, 129, 200, 320] {
            let mut bits = DynamicSlots::new(len);
            let mut expected = vec![false; len];

            assert_eq!(bits.find_free_run(0, 0), None);
            assert_eq!(bits.find_free_run(0, len + 1), None);
            assert_eq!(bits.find_free_run(len + 1, 1), None);
            if len == 0 {
                assert_eq!(bits.release_range(0, 10), 0);
                continue;
            }

            let mut cursor = 0usize;
            for step in 0..400 {
                if step % 3 != 0 {
                    let n = match next_u64() % 10 {
                        0 => 1,
                        1..=5 => (next_u64() % 16) as usize + 1,
                        6..=7 => (next_u64() % 64) as usize + 1,
                        _ => (next_u64() % 140) as usize + 1,
                    };
                    let probe_cursor = if step % 17 == 0 {
                        len
                    } else if step % 11 == 0 {
                        (next_u64() as usize) % (len + 1)
                    } else {
                        cursor
                    };
                    let got = bits.find_free_run(probe_cursor, n);
                    let want = ref_find_free_run(&expected, probe_cursor, n);
                    assert_eq!(
                        got, want,
                        "mismatch len={len} cursor={probe_cursor} n={n} step={step}"
                    );
                    if let Some(first) = got {
                        bits.take_range(first, n);
                        expected[first..first + n].fill(true);
                        cursor = (first + n) % len;
                    }
                } else {
                    let start = (next_u64() as usize) % (len + 8);
                    let count = (next_u64() as usize) % (len.min(150) + 1);
                    let end = start.saturating_add(count);
                    let got_cleared = bits.release_range(start, end);
                    let clamped_end = end.min(len);
                    let want_cleared = if start < clamped_end {
                        let s = &mut expected[start..clamped_end];
                        let c = s.iter().filter(|t| **t).count() as u32;
                        s.fill(false);
                        c
                    } else {
                        0
                    };
                    assert_eq!(
                        got_cleared, want_cleared,
                        "release mismatch len={len} start={start} end={end} step={step}"
                    );
                }
            }

            let got_all = bits.release_range(0, len + 16);
            let want_all = expected.iter().filter(|t| **t).count() as u32;
            assert_eq!(got_all, want_all);
            assert_eq!(bits.get(len), None);
            assert_eq!(bits.release_range(0, len), 0);
            assert_eq!(bits.find_free_run(0, len), Some(0));
            assert_eq!(bits.get(0), Some(false));
            bits.take_range(0, 1);
            assert_eq!(bits.get(0), Some(true));
        }
    }

    #[test]
    fn table_batch_copies_and_retires_in_one_flush() {
        let Some(h) = host() else {
            return; // no host GPU
        };
        let Some(heap) = HostHeap::new(false, 4) else {
            return;
        };
        let s0 = heap.dynamic(4).unwrap();
        let (buf_a, _) = h.upload_buffer(256).expect("upload buffer A");
        let (buf_b, _) = h.upload_buffer(256).expect("upload buffer B");
        let gpu_a = unsafe { buf_a.GetGPUVirtualAddress() };
        let gpu_b = unsafe { buf_b.GetGPUVirtualAddress() };

        let mut batch = TableBatch::default();
        heap.constant_at_into(s0, &buf_a, gpu_a, 64, &mut batch);
        heap.constant_at_into(s0 + 1, &buf_a, gpu_a, 64, &mut batch);
        heap.flush_table_batch(&mut batch);
        assert!(batch.retired.is_empty());

        // Replacing both with `buf_b` accumulates both `buf_a` refs into `batch.retired`.
        heap.constant_at_into(s0, &buf_b, gpu_b, 64, &mut batch);
        heap.constant_at_into(s0 + 1, &buf_b, gpu_b, 64, &mut batch);
        assert_eq!(batch.retired.len(), 2);
        heap.flush_table_batch(&mut batch);
        assert!(batch.retired.is_empty());

        // Clearing via `make_null_into` retires `buf_b` refs on flush.
        heap.make_null_into(s0, &mut batch);
        heap.make_null_into(s0 + 1, &mut batch);
        assert_eq!(batch.retired.len(), 2);
        heap.flush_table_batch(&mut batch);
        assert!(batch.retired.is_empty());
        assert!(heap.kept_in(s0).is_none());
        assert!(heap.kept_in(s0 + 1).is_none());

        heap.release_many(heap.id(), &[(s0, 4)]);
    }
}

#[cfg(test)]
mod bake_flip_tests {
    use super::*;

    #[test]
    fn stage30_pending_scope_preserves_other_slots_heaps_and_order() {
        let make = |id, heap, index| PendingListFlip {
            id, origin: (id as usize, 7),
            flip: Flip { after: 0, heap, index, handle: 0, key: id, late: Some(1) },
        };
        let mut queue = vec![make(1, 10, 3), make(2, 10, 4), make(3, 11, 3), make(4, 10, 3), make(5, 10, 8)];
        let (selected, deferred) = take_bake_pending(&mut queue, 10, Some(&[3, 8]));
        assert_eq!(selected.iter().map(|p| p.id).collect::<Vec<_>>(), vec![1, 4, 5]);
        assert_eq!(selected[1].origin, (4, 7));
        assert_eq!(deferred, 1);
        assert_eq!(queue.iter().map(|p| p.id).collect::<Vec<_>>(), vec![2, 3]);
        let (none, deferred) = take_bake_pending(&mut queue, 10, Some(&[]));
        assert!(none.is_empty());
        assert_eq!(deferred, 1);
        let (all, deferred) = take_bake_pending(&mut queue, 10, None);
        assert_eq!(all[0].id, 2);
        assert_eq!(deferred, 0);
        assert_eq!(queue[0].id, 3);
    }

    #[test]
    fn pending_list_flips_promote_once_and_clean_up() {
        let heap = 0xdead_beefusize;
        let id1 = NEXT_PENDING_FLIP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let id2 = NEXT_PENDING_FLIP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        {
            let mut pending = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            pending.push(PendingListFlip {
                id: id1,
                origin: (1, 1),
                flip: Flip { after: 0, heap, index: 7, handle: 0, key: 11, late: Some(1) },
            });
            pending.push(PendingListFlip {
                id: id2,
                origin: (2, 1),
                flip: Flip { after: 0, heap, index: 8, handle: 0, key: 12, late: Some(1) },
            });
            PENDING_LIST_COUNT.store(pending.len(), std::sync::atomic::Ordering::Release);
        }
        let taken = take_pending_list_flip(id1).expect("id1 should be present");
        assert_eq!(taken.index, 7);
        assert!(take_pending_list_flip(id1).is_none(), "second take must be a no-op");
        remove_pending_list_flip(id2);
        assert!(take_pending_list_flip(id2).is_none(), "removed entry must be gone");
    }

    #[test]
    fn deferred_flip_closure_keeps_pending_entry_alive_until_called_or_dropped() {
        let heap = 0xcafe_babeusize;
        let id1 = NEXT_PENDING_FLIP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let id2 = NEXT_PENDING_FLIP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        {
            let mut pending = PENDING_LIST_FLIPS.lock().unwrap_or_else(|e| e.into_inner());
            for (id, idx) in [(id1, 10), (id2, 11)] {
                pending.push(PendingListFlip {
                    id,
                    origin: (3, 1),
                    flip: Flip { after: 0, heap, index: idx, handle: 0, key: 20, late: Some(1) },
                });
            }
            PENDING_LIST_COUNT.store(pending.len(), std::sync::atomic::Ordering::Release);
        }
        struct TestGuard(u64);
        impl TestGuard {
            fn id(&self) -> u64 {
                self.0
            }
        }
        impl Drop for TestGuard {
            fn drop(&mut self) {
                remove_pending_list_flip(self.0);
            }
        }
        let make_cb = |id: u64| -> Box<dyn Fn() -> Option<u32> + Send + 'static> {
            let guard = TestGuard(id);
            Box::new(move || take_pending_list_flip(guard.id()).map(|f| f.index))
        };
        let cb1 = make_cb(id1);
        let cb2 = make_cb(id2);
        // Must still be present after make_cb returns (guard moved, not dropped).
        assert_eq!(cb1(), Some(10));
        assert_eq!(cb1(), None);
        drop(cb2);
        assert!(take_pending_list_flip(id2).is_none(), "dropping uncalled closure cleans up entry");
    }
}

#[cfg(all(test, windows))]
mod audit_regressions {
    use super::*;
    #[test]
    fn audit_shared_copy_table() {
        audit_shared_copy(false);
    }

    #[test]
    fn audit_shared_copy_stale() {
        audit_shared_copy(true);
    }

    fn audit_shared_copy(stale: bool) {
        use crate::descriptor::{
            FUNCTIONS, Heap, HeapDesc, SHADER_HEAPS, SHADER_VISIBLE, VIEW_TAG, mirror_range,
            words_for,
        };
        use crate::object::Object;
        let bytes = vec![0u8; 65536];
        let address = bytes.as_ptr() as u64;
        let view = |width| {
            let mut desc = [0; 16];
            (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
            View::Placed(
                false,
                [3, 0, 0, 0, width, 0, 64, 0x10001, 98, 1, 0, 0x105, 0, 0],
                desc,
            )
        };
        let words = words_for(view(64));
        let mut records = [0u32; 64];
        records[..3].copy_from_slice(&[VIEW_TAG, words[0], words[1]]);
        let start = records.as_ptr() as u64;
        let heap = Box::new(Heap {
            object: Object::new(&FUNCTIONS),
            desc: HeapDesc {
                kind: 0,
                count: 8,
                flags: SHADER_VISIBLE,
                nodes: 0,
            },
            start,
            memory: None,
            host: Default::default(),
            pending: Default::default(),
            written: None,
        });
        let Some(host_heap) = HostHeap::new(false, 8) else {
            return; // no host GPU
        };
        heap.host.set(Some(host_heap)).ok().unwrap();
        SHADER_HEAPS
            .write()
            .unwrap()
            .push((start, start + 256, &*heap as *const Heap as usize));
        let h = heap.host.get().unwrap().as_ref().unwrap();
        std::thread::scope(|s| {
            // Pause the copy at slot 1 so the observer runs after slot 0 was mirrored.
            let second = h.made.lock(1);
            let a = s.spawn(move || mirror_range(start, 2, 32));
            let limit = std::time::Instant::now() + std::time::Duration::from_secs(8);
            let mut reached = false;
            while std::time::Instant::now() < limit {
                if !h.spanned.all(|i| i == 0).is_empty() {
                    reached = true;
                    break;
                }
                std::thread::yield_now();
            }
            if reached {
                // Wait until the producer has released the first slot.
                drop(h.made.lock(0));
                if stale {
                    let victims = h.note_buffer(2, Some(&view(128)), false);
                    assert!(victims.iter().any(|&(slot, _)| slot == 0));
                    h.unmake_stale(2, victims);
                } else {
                    h.texture_slot_tabled(0, true);
                }
            }
            drop(second);
            a.join().unwrap();
            assert!(reached);
        });
        let order = h.texture_slots_due(u64::MAX, 16).0;
        assert!(
            !order.iter().any(|&(i, _)| i == 0),
            "shared bulk mirror left slot 0 queued: {order:?}"
        );
    }
}

#[cfg(test)]
mod stage11_bounded_tests {
    use super::*;
    #[test]
    fn stage11_bounded_view_requires_complete_typed_range() {
        let m = 1 << 20;
        assert!(bounded_view_span(0, 8*m, 5*m, 256, (0,false,41)));
        assert!(!bounded_view_span(0, 8*m, 5*m, 256, (16,false,0)));
        assert!(!bounded_view_span(0, 8*m, 5*m, 256, (0,true,39)));
        assert!(!bounded_view_span(0, 8*m, 8*m-32, 64, (0,false,41)));
        assert!(!bounded_view_span(0, 8*m, 3*m, 2*m, (0,false,41)));
        assert!(!bounded_view_span(u64::MAX-8*m, 16*m, u64::MAX-4*m, 64, (0,false,41)));
    }
}
