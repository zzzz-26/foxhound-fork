//! The rain collision volume's height range, taken with the view it
//! belongs to.
//!
//! In rain the title draws a top-down depth map of the scene around the
//! camera (the rain collision phase), and `pass_weathering_heightmap_build`
//! turns it into the map of world heights that the fog march and the
//! weathering read: height = top + depth * (bottom - top). The phase's
//! update, in the game tick, writes the view and the top and bottom
//! together. At the update/render sync the phase's prepare copies the view
//! for the depth draws, but not the top and bottom: the build reads those
//! from the phase when the render thread records it, and by then the next
//! frame's tick may have written the next frame's. A frame's depth is then
//! read with the next frame's range and every height of the map is wrong
//! for that frame: the ground fog jumps for a frame whenever the range
//! changes. Nothing in the title orders the two.
//!
//! So the pair is copied where the view is, right after the prepare
//! ([`prepared`]), and the build's two reads are pointed at the copy
//! ([`read`]). The hooks: `apps/larp` `hooks.rs` `rain_height_range`;
//! their table: `larp_game::hooks::RainHeightRange`.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use larp_game::hooks::RainHeightRange;

static TABLE: OnceLock<&'static RainHeightRange> = OnceLock::new();
/// The top and the bottom as the phase had them at its last prepare (the
/// floats' bits), laid out as the phase has them: the title's two loads
/// read them here.
static RANGE: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

/// The hooks are about to be placed for this build. Call before them.
pub fn hooked(table: &'static RainHeightRange) {
    if TABLE.set(table).is_ok() {
        #[cfg(feature = "diagnostics")]
        larp_gpu::on_report(count::report);
    }
}

/// The phase's prepare has copied its view for the draws: the range that
/// goes with that view is copied too.
///
/// # Safety
/// `phase` is the rain collision phase object, whose prepare just ran.
pub unsafe fn prepared(phase: usize) {
    let Some(table) = TABLE.get() else { return };
    // SAFETY: two floats of the phase object (the caller); read as bits.
    let pair = unsafe { ((phase + table.range_at) as *const [u32; 2]).read_unaligned() };
    RANGE[0].store(pair[0], Relaxed);
    RANGE[1].store(pair[1], Relaxed);
    #[cfg(feature = "diagnostics")]
    count::PHASE.store(phase, Relaxed);
}

/// What the build's two calls of the phase's getter get: an address whose
/// `range_at` is the copy, so the load after each call reads the top or
/// the bottom of the last prepare.
pub fn read() -> usize {
    let range_at = TABLE.get().map_or(0, |t| t.range_at);
    #[cfg(feature = "diagnostics")]
    count::read(range_at);
    (RANGE.as_ptr() as usize).wrapping_sub(range_at)
}

/// Diagnostics: how often the copy differed from the phase's own range at
/// the build's reads, which is how often the title would have read a range
/// that was not its depth's.
#[cfg(feature = "diagnostics")]
mod count {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

    /// The phase object, from its prepare.
    pub(super) static PHASE: AtomicUsize = AtomicUsize::new(0);
    /// The build's reads (two a frame), and those at which the phase's own
    /// range was not the copy's.
    static READS: AtomicU64 = AtomicU64::new(0);
    static MOVED: AtomicU64 = AtomicU64::new(0);

    pub(super) fn read(range_at: usize) {
        READS.fetch_add(1, Relaxed);
        let phase = PHASE.load(Relaxed);
        if phase == 0 {
            return;
        }
        // SAFETY: two floats of the phase object, which lives as long as
        // the title's render phases; the tick may be writing them, and
        // either value is a range it had.
        let live = unsafe { ((phase + range_at) as *const [u32; 2]).read_volatile() };
        let copy = [super::RANGE[0].load(Relaxed), super::RANGE[1].load(Relaxed)];
        MOVED.fetch_add(u64::from(live != copy), Relaxed);
    }

    /// The report's line, once the build has run.
    pub(super) fn report() {
        let reads = READS.swap(0, Relaxed);
        let moved = MOVED.swap(0, Relaxed);
        if reads == 0 {
            return;
        }
        tracing::debug!(
            "rain height range since the last report: read {reads} times by the height map's build from the copy \
             taken at the phase's prepare, {moved} of them after the phase's own range had moved on"
        );
    }
}
