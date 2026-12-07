//! The sizes of root views, as the engine has them, and the use of them.
//!
//! The title binds a root view by address alone, so a view is taken as all
//! that is left of its buffer (`crate::draw`: `root_srv`, `root_uav`,
//! `root_view`), and all of that is brought up to date for every draw. The
//! engine knows the size: its setters store it beside the address before
//! the bind. The front end replaces those setters (`apps/larp`
//! `pieces.rs`) and passes on what each stores ([`learned`]): the address
//! as it will be bound, the size, and whether it is the compute setter or
//! the graphics one.
//!
//! **Carried, not looked up.** What a setter stored is kept for the thread
//! that ran it and for its kind (compute or graphics), and the next root
//! shader resource view bind of that kind on that thread takes it if it
//! binds that very address, in the same frame or the next ([`bound`]); it
//! is then used up. The size travels with the bound root
//! (`crate::draw::Root::View`) to every draw or dispatch that uses it. An
//! address-to-size map, as this module first kept, gave sizes to binds the
//! setters never saw: the structure builder's compute binds (pulls1: 74 of
//! its 620 slot 7 binds a frame) matched an address some other view of
//! some other size once had. The binds are counted both ways in the report
//! (diagnostics). What is left to chance: code of the title other than the
//! engine's view setup binding, on the same thread, the same address
//! between the setter and the engine's own bind; it would take the
//! engine's size.
//!
//! **What it is used for.** A root shader resource view with a size is
//! brought up to date for exactly that many bytes, copied whole from title
//! memory with nothing asked of the guards or the write watch
//! (`crate::host`'s `Step::Exact`, `Shadow::take_exact`); the view itself
//! still runs to the copy's end. Without a size (no setter ran for it,
//! another address, a bind on another thread, an unordered access view, a
//! constant buffer, a build without the hooks) the view is brought up to
//! date as before, all that is left of its buffer, and counted as a
//! fallback (diagnostics). With submissions sent ahead the checks of what
//! flights in the air may write take the exact ranges as reads of title
//! memory, as they take plain refreshes (`crate::host`: `blocked_by_steps`,
//! `stale_under_flights`); they are never done on the card behind the
//! flights.
//!
//! What a size cannot cover: memory a shader reaches through a descriptor
//! table (the title's buffer views there run to the heap's end), through an
//! unsized root view (the compute views but slot 0, the builder's, every
//! unordered access view), through a root constant buffer (taken as 64
//! KiB), through the directory of title memory by address
//! (`crate::memory`, which takes every copy it names whole), or through
//! offsets the shader reads from a buffer and adds to an address. All of
//! that is brought up to date as before.
//!
//! What it assumes: a shader reads no further than the engine's size. A
//! console root view has no bound, and the size is the engine's own
//! bookkeeping. If a shader reads past it, the bytes there stay what they
//! were at an earlier refresh, and nothing here can see that. Cutting root
//! views at 1 MiB once left mesh streams stale ("meshes without bodies,
//! exploded triangles"); the sizes seen so far reach 0.58 MB.

use std::cell::Cell;
#[cfg(feature = "diagnostics")]
use std::collections::{BTreeMap, HashMap};
#[cfg(feature = "diagnostics")]
use std::sync::Mutex;
#[cfg(feature = "diagnostics")]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

static HOOKED: AtomicBool = AtomicBool::new(false);
/// Diagnostics: sizes by address, the last one stored for each: only to
/// count the binds the old rule would have given a size and the carried
/// one does not.
#[cfg(feature = "diagnostics")]
static SIZES: Mutex<Option<HashMap<u64, u64>>> = Mutex::new(None);
#[cfg(feature = "diagnostics")]
static LEARNED: AtomicU64 = AtomicU64::new(0);
/// Diagnostics: sizes stored by a setter and never taken by a bind
/// (another stored over them first).
#[cfg(feature = "diagnostics")]
static UNCONSUMED: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
static TALLY: Mutex<Option<Tally>> = Mutex::new(None);

thread_local! {
    /// What the setters of each kind (graphics, compute) last stored on
    /// this thread and no bind has taken yet: (address, size, frame);
    /// address 0 for none.
    static SET: [Cell<(u64, u64, u64)>; 2] = const { [Cell::new((0, 0, 0)), Cell::new((0, 0, 0))] };
}

#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Tally {
    /// By (compute, unordered access, root parameter).
    binds: BTreeMap<(bool, bool, u32), Binds>,
    /// Shader resource views, then unordered access views.
    uses: [Uses; 2],
    past: u64,
    /// The view reaching furthest past its buffer's end: address, size and
    /// the bytes left there.
    worst: Option<(u64, u64, u64)>,
    /// Ranges brought up to date by size, their bytes,
    /// the bytes of them left alone under shader writes, the time.
    exact: u64,
    exact_bytes: u64,
    exact_busy: u64,
    exact_us: u64,
}

#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Binds {
    sized: u64,
    unknown: u64,
    null: u64,
    /// Of `unknown`, those the old rule (any size ever stored for the
    /// address) would have given a size.
    by_address: u64,
}

/// Views made ready for a draw or a dispatch.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
struct Uses {
    sized: u64,
    /// Bytes of the sized ones by the engine's sizes, and as taken (by
    /// size for a shader resource view, else all that is left of the
    /// buffer).
    engine: u64,
    taken: u64,
    smallest: u64,
    largest: u64,
    unknown: u64,
    unknown_taken: u64,
}

/// The setters are replaced: binds take the sizes they store from here on
/// (and binds and uses are counted, diagnostics).
pub fn hooked() {
    HOOKED.store(true, Relaxed);
}

/// Whether the setters are replaced.
#[cfg(feature = "diagnostics")]
pub(crate) fn is_hooked() -> bool {
    HOOKED.load(Relaxed)
}

/// A setter of the compute kind (`compute`) or the graphics one stored
/// `address` for a bind to come on this thread, with the view's `size` in
/// bytes.
pub fn learned(compute: bool, address: u64, size: u64) {
    if address == 0 {
        return;
    }
    let frame = crate::frame::current();
    let before = SET.with(|set| set[usize::from(compute)].replace((address, size, frame)));
    #[cfg(feature = "diagnostics")]
    {
        LEARNED.fetch_add(1, Relaxed);
        if before.0 != 0 {
            UNCONSUMED.fetch_add(1, Relaxed);
        }
        let mut sizes = SIZES.lock().unwrap_or_else(|e| e.into_inner());
        sizes.get_or_insert_with(HashMap::new).insert(address, size);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = before;
}

#[cfg(feature = "diagnostics")]
fn size_of_view(address: u64) -> Option<u64> {
    let sizes = SIZES.lock().unwrap_or_else(|e| e.into_inner());
    sizes.as_ref()?.get(&address).copied()
}

/// The title bound a root shader resource view (or, with `uav`, an
/// unordered access view) at `address` at root parameter `slot`, on this
/// thread. Returns the size the engine's setter of that kind stored on
/// this thread for this address in this frame or the last, if one did and
/// no bind took it yet (it is used up now); never for an unordered access
/// view. Nothing without the hooks.
pub(crate) fn bound(compute: bool, uav: bool, slot: u32, address: u64) -> Option<u64> {
    if !HOOKED.load(Relaxed) {
        return None;
    }
    let size = if uav || address == 0 {
        None
    } else {
        SET.with(|set| {
            let entry = &set[usize::from(compute)];
            let (at, size, frame) = entry.get();
            (at == address && crate::frame::current().saturating_sub(frame) <= 1).then(|| {
                entry.set((0, 0, 0));
                size
            })
        })
        .filter(|&size| size > 0)
    };
    #[cfg(feature = "diagnostics")]
    tally_bind(compute, uav, slot, address, size);
    #[cfg(not(feature = "diagnostics"))]
    let _ = slot;
    size
}

/// Diagnostics: a bind as [`bound`] answered it, counted.
#[cfg(feature = "diagnostics")]
fn tally_bind(compute: bool, uav: bool, slot: u32, address: u64, size: Option<u64>) {
    let by_address = address != 0 && size.is_none() && size_of_view(address).is_some();
    let mut tally = TALLY.lock().unwrap_or_else(|e| e.into_inner());
    let binds = tally.get_or_insert_with(Tally::default).binds.entry((compute, uav, slot)).or_default();
    match (address, size) {
        (0, _) => binds.null += 1,
        (_, Some(_)) => binds.sized += 1,
        (_, None) => {
            binds.unknown += 1;
            binds.by_address += u64::from(by_address);
        }
    }
}

/// A draw or a dispatch reads (or, with `uav`, writes) the root view at
/// `address`, bound with the engine's `size` (0: none): `taken` bytes are
/// brought up to date for it, of the `left` that our copy of its buffer
/// holds from there on (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn used(uav: bool, address: u64, size: u64, taken: u64, left: u64) {
    if !HOOKED.load(Relaxed) {
        return;
    }
    let mut tally = TALLY.lock().unwrap_or_else(|e| e.into_inner());
    let tally = tally.get_or_insert_with(Tally::default);
    let uses = &mut tally.uses[usize::from(uav)];
    if size == 0 {
        uses.unknown += 1;
        uses.unknown_taken += taken;
        return;
    }
    if uses.sized == 0 {
        uses.smallest = size;
    }
    uses.sized += 1;
    uses.engine += size;
    uses.taken += taken;
    uses.smallest = uses.smallest.min(size);
    uses.largest = uses.largest.max(size);
    if size > left {
        tally.past += 1;
        if tally.worst.is_none_or(|(_, s, l)| size - left > s - l) {
            tally.worst = Some((address, size, left));
        }
    }
}

/// Diagnostics: a submission brought `ranges` ranges of a copy up to date
/// by size, `bytes` of them copied and `busy` left alone under shader
/// writes, in `us`.
#[cfg(feature = "diagnostics")]
pub(crate) fn taken_exact(ranges: usize, bytes: u64, busy: u64, us: u64) {
    let mut tally = TALLY.lock().unwrap_or_else(|e| e.into_inner());
    let tally = tally.get_or_insert_with(Tally::default);
    tally.exact += ranges as u64;
    tally.exact_bytes += bytes;
    tally.exact_busy += busy;
    tally.exact_us += us;
}

/// Logs what was counted since the last report, per frame, and starts
/// over. Nothing without the hooks (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if !HOOKED.load(Relaxed) {
        return;
    }
    let held = SIZES.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, HashMap::len);
    let tally = TALLY.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    tracing::debug!(
        "  root view sizes: used, sized views by size; {:.0} a frame stored by the engine's setters, {:.1} a frame \
         stored over before a bind took them; {held} addresses seen",
        LEARNED.swap(0, Relaxed) as f64 / frames,
        UNCONSUMED.swap(0, Relaxed) as f64 / frames
    );
    for ((compute, uav, slot), b) in &tally.binds {
        tracing::debug!(
            "  root view binds, {} {} slot {slot}: {:.1} a frame with a size carried from the setter on the bind's \
             thread, {:.1} without ({:.1} of them with a size by address alone), {:.1} null",
            if *compute { "compute" } else { "graphics" },
            if *uav { "UAV" } else { "SRV" },
            b.sized as f64 / frames,
            b.unknown as f64 / frames,
            b.by_address as f64 / frames,
            b.null as f64 / frames
        );
    }
    let mb = |bytes: u64| bytes as f64 / 1e6 / frames;
    for (kind, u) in ["SRV", "UAV"].iter().zip(&tally.uses) {
        tracing::debug!(
            "  root view uses, {kind}: {:.1} a frame with a size, {:.3} MB a frame by the engine's sizes \
             ({}..={} bytes) and {:.3} MB as taken; {:.1} without (fallbacks: all that is left of the buffer), \
             {:.3} MB as taken",
            u.sized as f64 / frames,
            mb(u.engine),
            u.smallest,
            u.largest,
            mb(u.taken),
            u.unknown as f64 / frames,
            mb(u.unknown_taken)
        );
    }
    tracing::debug!(
        "  root view sizes used: per frame {:.1} ranges brought up to date by size after joining, {:.3} MB copied \
         whole from title memory in {:.2} ms, {:.3} MB left alone under shader writes",
        tally.exact as f64 / frames,
        mb(tally.exact_bytes),
        tally.exact_us as f64 / 1e3 / frames,
        mb(tally.exact_busy)
    );
    match tally.worst {
        Some((address, size, left)) => tracing::debug!(
            "  root view sizes past the end of our copy of the buffer: {} uses; the furthest {size:#x} \
             bytes at {address:#x}, where {left:#x} are left",
            tally.past
        ),
        None => tracing::debug!("  root view sizes past the end of our copy of the buffer: none"),
    }
}
