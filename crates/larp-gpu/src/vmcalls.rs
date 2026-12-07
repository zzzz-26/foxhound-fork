//! Diagnostics: our calls into the system's virtual-memory functions (the
//! write watch, protection changes, queries, reads and writes of our own
//! process) and the phases of a submission they are made in.
//!
//! Under Wine every one of these calls takes the process's one lock over
//! its memory map, which the title's changes of mapping hold across their
//! wineserver requests (2,400 changes a frame while the world streams, 1.9 s
//! a frame "under way" in one run). A call that walks a handful of pages
//! then waits a millisecond or more. What a submission costs is then the
//! number of such calls rather than the bytes copied: in that run the process ran
//! 1.5 s of processor time in a 3.6 s frame. These counters say how much of
//! each phase of a submission is spent in those calls, and how many there
//! are, so that what an engine hook would spare can be counted in calls.
//!
//! Without the `diagnostics` feature [`timed`] is the call alone and the
//! phases are nothing.

/// The calls counted.
#[derive(Clone, Copy)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) enum Vm {
    /// `GetWriteWatch` that answered (with or without reset).
    Watch,
    /// `GetWriteWatch` that failed: the range is not write-watched memory
    /// of one reservation (a view, or across reservations).
    WatchFailed,
    /// `VirtualProtect` (guarding, opening).
    Protect,
    /// `VirtualQuery`.
    Query,
    /// `ReadProcessMemory` of our own process.
    Read,
    /// `NtWriteVirtualMemory` / `WriteProcessMemory`.
    Write,
    /// The runtime's changes of mapping (`larp-hle` xmem): mapping a view
    /// into a placeholder (the split before it is [`Vm::Split`]).
    Map,
    /// Taking a view away (back to a placeholder).
    Unmap,
    /// Splitting a placeholder around the range of a view about to be
    /// mapped, that succeeded.
    Split,
    /// A split that failed: the range was one placeholder already, or lay
    /// over several.
    SplitFailed,
    /// A read of title memory in place (`crate::safecopy`): no call into
    /// the system, counted beside the kernel's reads it spares.
    ReadInPlace,
}
#[cfg(feature = "diagnostics")]
const KINDS: usize = 11;
#[cfg(feature = "diagnostics")]
const KIND_NAMES: [&str; KINDS] = [
    "write watch",
    "write watch failing",
    "protect",
    "query",
    "read",
    "write",
    "map (runtime)",
    "unmap (runtime)",
    "placeholder split (runtime)",
    "placeholder split failing (runtime)",
    "read in place (no call)",
];

/// Where a call is made: the phase of a submission on the submitting
/// thread, or anything else.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) enum Phase {
    /// Not in a submission (the title's threads, recording, guard faults,
    /// the pass over the heap's views, the submitting thread between
    /// submissions). Never entered: it is where a thread stands at first.
    #[allow(dead_code)]
    Outside,
    /// A submission before its preparing: flights settled, the sweep, slots
    /// made.
    Begin,
    /// The one write-watch asking for the submission (`crate::watch::ask_once`).
    AskOnce,
    /// The lists' deferred steps and the refreshes of host copies (what is
    /// not counted under the phases below).
    Refresh,
    /// Snapshots of ranges shaders may write.
    Snapshot,
    /// Sending changed ranges of card copies up, and settles for it.
    CardBefore,
    /// Waiting for the card.
    Card,
    /// Copying back what shaders wrote, read backs, writes at the bottom of
    /// the pipe.
    Back,
    /// The pass over the view heap's buffers and textures for shaders that
    /// pick them by index (`draw::State::heap_buffers`), on a thread that
    /// records the frame.
    HeapPass,
    /// A submission waiting for the relay thread to land what is in the
    /// air (every settle).
    RelayWait,
    /// The relay thread landing flights: copy-back, read backs,
    /// bottom-of-pipe writes.
    RelayLand,
    /// Inside [`Phase::Refresh`]: the refresh of one copy before ranges of
    /// it are declared written by shaders (`Batch::flush_one` at a
    /// `Step::GpuWrite`), on the submitting thread.
    RefreshOne,
    /// Inside [`Phase::Refresh`]: flushes of fewer than four copies' refreshes
    /// on the submitting
    /// thread, with their write-watch asking.
    RefreshSmall,
    /// Inside [`Phase::Refresh`]: flushes spread over the kept threads (wall
    /// time; the calls are the submitting thread's own jobs), with their
    /// write-watch asking.
    RefreshWide,
    /// Inside [`Phase::Refresh`]: steps of ours (`Step::Run`, `Step::Host`,
    /// `Step::HostRead`), the title's buffer copies and fills done on the
    /// CPU.
    Steps,
    /// Inside [`Phase::Snapshot`]: ranges declared written by shaders
    /// (`Shadow::writing`), as the lists' steps come; [`Phase::Snapshot`]
    /// is then the taking of the snapshots alone.
    Declare,
}
#[cfg(feature = "diagnostics")]
const PHASES: usize = 16;
#[cfg(feature = "diagnostics")]
const PHASE_NAMES: [&str; PHASES] = [
    "outside submissions (all threads)",
    "submission: before preparing",
    "submission: one asking",
    "submission: refreshes and other steps",
    "submission: snapshots",
    "submission: card copies sent up",
    "submission: waiting for the card",
    "submission: copying back",
    "the pass over the heap's views (a recording thread)",
    "submission: waiting for the relay to land flights",
    "the relay thread landing flights",
    "submission: refreshes, of one copy before shader-written ranges of it are declared",
    "submission: refreshes, flushes of fewer than four copies",
    "submission: refreshes, flushes spread over threads",
    "submission: steps of ours, title buffer copies and fills on the CPU",
    "submission: shader-written ranges declared",
];

#[cfg(feature = "diagnostics")]
mod stats {
    use super::{KINDS, PHASES};
    use std::sync::atomic::{AtomicU64, AtomicUsize};
    /// Per phase and kind: calls, microseconds, calls of a millisecond or
    /// more, their microseconds.
    pub(super) static CALLS: [[[AtomicU64; 4]; KINDS]; PHASES] =
        [const { [const { [const { AtomicU64::new(0) }; 4] }; KINDS] }; PHASES];
    /// Per phase: wall microseconds on the submitting thread (exclusive of
    /// the phases entered inside it).
    pub(super) static WALL: [AtomicU64; PHASES] = [const { AtomicU64::new(0) }; PHASES];
    /// Per phase: write-watch askings not made because the memory is a
    /// known view.
    pub(super) static SPARED: [AtomicU64; PHASES] = [const { AtomicU64::new(0) }; PHASES];
    /// The runtime's reports of views mapped or unmapped
    /// (`crate::watch::title_memory_remapped`, one per view a change of
    /// mapping takes away or maps): reports, bytes, microseconds of our
    /// bookkeeping in them.
    pub(super) static REMAPPED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
    /// The runtime's scattered mappings: calls, pages, runs; pages mapped
    /// where they were shown already; splits not made as the range was a
    /// known placeholder, those mappings failing (`crate::mapping_note`).
    pub(super) static MAPPINGS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
    /// Return addresses of the title's direct `XMemMapPhysicalPages`
    /// calls counted apart, claimed in turn (0 free); the title's image.
    pub(super) static CALLERS: [AtomicUsize; super::CALLERS] = [const { AtomicUsize::new(0) }; super::CALLERS];
    pub(super) static IMAGE: AtomicUsize = AtomicUsize::new(0);
    /// Changes of mapping by origin (`crate::mapping_change`): scattered
    /// mappings, the title's direct calls from each of `CALLERS`, from
    /// elsewhere. Each: map calls, pages mapped, clear calls, pages cleared.
    pub(super) static ORIGINS: [[AtomicU64; 4]; super::CALLERS + 2] =
        [const { [const { AtomicU64::new(0) }; 4] }; super::CALLERS + 2];
    /// In `crate::watch::title_memory_remapped`: guarded blocks whose
    /// aliases were released, protection changes that gave aliases write
    /// access back.
    pub(super) static ALIASES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    /// The longest call since the last report, microseconds, and its kind.
    pub(super) static LONGEST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    thread_local! {
        /// The thread's phase and since when.
        pub(super) static NOW: std::cell::Cell<(u8, Option<std::time::Instant>)> = const { std::cell::Cell::new((0, None)) };
    }
}

/// `f`, a call of kind `kind(&result)`, timed and counted in the thread's
/// phase.
#[inline]
pub(crate) fn timed<T>(f: impl FnOnce() -> T, kind: impl FnOnce(&T) -> Vm) -> T {
    #[cfg(feature = "diagnostics")]
    {
        use std::sync::atomic::Ordering::Relaxed;
        let started = std::time::Instant::now();
        let r = f();
        let us = started.elapsed().as_micros() as u64;
        let k = kind(&r) as usize;
        let phase = stats::NOW.with(|n| n.get().0) as usize;
        let c = &stats::CALLS[phase][k];
        c[0].fetch_add(1, Relaxed);
        c[1].fetch_add(us, Relaxed);
        if us >= 1000 {
            c[2].fetch_add(1, Relaxed);
            c[3].fetch_add(us, Relaxed);
        }
        if stats::LONGEST[0].fetch_max(us, Relaxed) < us {
            stats::LONGEST[1].store(k as u64, Relaxed);
        }
        r
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        let _ = kind;
        f()
    }
}

/// A write-watch asking was not made: the memory is a known view
/// (`crate::watch::known_view`).
#[inline]
pub(crate) fn spared() {
    #[cfg(feature = "diagnostics")]
    {
        let phase = stats::NOW.with(|n| n.get().0) as usize;
        stats::SPARED[phase].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Counts a view of `len` bytes mapped or unmapped by the runtime, and the
/// time of our bookkeeping for it (until the result is dropped).
#[cfg(feature = "diagnostics")]
pub(crate) fn remapped(len: usize) -> impl Drop {
    struct Counted(std::time::Instant);
    impl Drop for Counted {
        fn drop(&mut self) {
            stats::REMAPPED[2].fetch_add(self.0.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
        }
    }
    use std::sync::atomic::Ordering::Relaxed;
    stats::REMAPPED[0].fetch_add(1, Relaxed);
    stats::REMAPPED[1].fetch_add(len as u64, Relaxed);
    Counted(std::time::Instant::now())
}

/// [`crate::mapping_note`].
#[cfg(feature = "diagnostics")]
pub(crate) fn mapping_note(what: usize, n: u64) {
    if let Some(c) = stats::MAPPINGS.get(what) {
        c.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
    }
}

/// How many return addresses of the title's direct `XMemMapPhysicalPages`
/// calls are counted apart; the others are counted together.
#[cfg(feature = "diagnostics")]
const CALLERS: usize = 4;

/// [`crate::mapping_change`].
#[cfg(feature = "diagnostics")]
pub(crate) fn mapping_change(origin: crate::MappingOrigin, map: bool, pages: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let o = match origin {
        crate::MappingOrigin::Scatter => 0,
        crate::MappingOrigin::Title { at, image } => {
            stats::IMAGE.store(image, Relaxed);
            // The first `CALLERS` addresses seen keep a slot each.
            let slot = (at != 0)
                .then(|| {
                    stats::CALLERS.iter().position(|c| match c.compare_exchange(0, at, Relaxed, Relaxed) {
                        Ok(_) => true,
                        Err(held) => held == at,
                    })
                })
                .flatten();
            1 + slot.unwrap_or(CALLERS)
        }
    };
    let c = &stats::ORIGINS[o];
    let i = if map { 0 } else { 2 };
    c[i].fetch_add(1, Relaxed);
    c[i + 1].fetch_add(pages, Relaxed);
}

/// In `crate::watch::title_memory_remapped`: a guarded block's aliases
/// released, `opened` of them given write access back.
#[cfg(feature = "diagnostics")]
pub(crate) fn aliases_released(opened: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    stats::ALIASES[0].fetch_add(1, Relaxed);
    stats::ALIASES[1].fetch_add(opened as u64, Relaxed);
}

/// The phase entered by [`enter`]; the one before it again when dropped.
pub(crate) struct Entered(#[cfg(feature = "diagnostics")] u8);

#[cfg(feature = "diagnostics")]
fn switch_to(p: u8) -> u8 {
    use std::sync::atomic::Ordering::Relaxed;
    let now = std::time::Instant::now();
    stats::NOW.with(|n| {
        let (was, since) = n.get();
        if let Some(since) = since
            && was != 0
        {
            stats::WALL[was as usize].fetch_add((now - since).as_micros() as u64, Relaxed);
        }
        n.set((p, Some(now)));
        was
    })
}

/// The submitting thread enters phase `p` until the result is dropped.
#[inline]
pub(crate) fn enter(p: Phase) -> Entered {
    #[cfg(feature = "diagnostics")]
    {
        Entered(switch_to(p as u8))
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        let _ = p;
        Entered()
    }
}

/// The submitting thread goes on to phase `p` (in place of the one it is in).
#[inline]
pub(crate) fn set(p: Phase) {
    #[cfg(feature = "diagnostics")]
    switch_to(p as u8);
    #[cfg(not(feature = "diagnostics"))]
    let _ = p;
}

impl Drop for Entered {
    fn drop(&mut self) {
        #[cfg(feature = "diagnostics")]
        switch_to(self.0);
    }
}

/// The report, with the copy statistics.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    #[cfg(feature = "diagnostics")]
    crate::watch::calls::report(frames);
    use std::sync::atomic::Ordering::Relaxed;
    let per = |v: u64| v as f64 / frames;
    let mut all = [0u64; 4];
    for (p, name) in PHASE_NAMES.iter().enumerate() {
        let wall = stats::WALL[p].swap(0, Relaxed);
        let spared = stats::SPARED[p].swap(0, Relaxed);
        let mut text = Vec::new();
        let mut inside = 0;
        for (k, kind) in KIND_NAMES.iter().enumerate() {
            let [n, us, slow, slow_us] = [0, 1, 2, 3].map(|i| stats::CALLS[p][k][i].swap(0, Relaxed));
            if n == 0 {
                continue;
            }
            inside += us;
            for (a, v) in all.iter_mut().zip([n, us, slow, slow_us]) {
                *a += v;
            }
            text.push(format!(
                "{kind} {:.0} calls {:.1} ms ({:.1} of a ms or more, {:.1} ms)",
                per(n),
                per(us) / 1e3,
                per(slow),
                per(slow_us) / 1e3
            ));
        }
        if spared > 0 {
            text.push(format!("write-watch askings spared as known views {:.0}", per(spared)));
        }
        if wall == 0 && text.is_empty() {
            continue;
        }
        tracing::debug!(
            "  memory-map calls per frame, {name}: {} {:.1} ms in the calls; {}",
            if p == 0 { "(no wall time counted),".to_owned() } else { format!("{:.1} ms on the submitting thread,", per(wall) / 1e3) },
            per(inside) / 1e3,
            if text.is_empty() { "none".to_owned() } else { text.join(", ") }
        );
    }
    let [views, bytes, us] = [0, 1, 2].map(|i| stats::REMAPPED[i].swap(0, Relaxed));
    tracing::debug!(
        "  views mapped or unmapped by the runtime per frame: {:.0} ({:.1} MB), our bookkeeping in them {:.1} ms \
         (with \"changes of title memory's mapping\": views per change)",
        per(views),
        per(bytes) / 1e6,
        per(us) / 1e3
    );
    let [scatters, pages, runs, same, known, known_failed] =
        [0, 1, 2, 3, 4, 5].map(|i| stats::MAPPINGS[i].swap(0, Relaxed));
    tracing::debug!(
        "  the runtime's mappings per frame: {:.0} scattered mappings of {:.0} pages in {:.0} runs of addresses that \
         follow one another (a run goes to the system as one change); {:.0} pages mapped where they were shown \
         already (left as they are)",
        per(scatters),
        per(pages),
        per(runs),
        per(same)
    );
    tracing::debug!(
        "  placeholder splits per frame: {:.0} not made because the range was known to be exactly one placeholder \
         (the view mapped with no split: one call, not two); {:.0} of those mappings failed all the same and were \
         split and mapped again (a wrong belief; expected near 0); the splits made are \"placeholder split \
         (runtime)\" above, \"failing\" where the range was one placeholder already or lay over several",
        per(known),
        per(known_failed)
    );
    let image = stats::IMAGE.load(Relaxed);
    let callers = stats::CALLERS.each_ref().map(|c| c.load(Relaxed));
    for (o, c) in stats::ORIGINS.iter().enumerate() {
        let [maps, mapped, clears, cleared] = [0, 1, 2, 3].map(|i| c[i].swap(0, Relaxed));
        if maps + clears == 0 {
            continue;
        }
        let from = match o {
            0 => "XMemMapPhysicalPages called by XMemMapPhysicalPagesScatter (one call per page)".to_owned(),
            _ => match callers.get(o - 1) {
                Some(&at) if image != 0 && at >= image => {
                    format!("XMemMapPhysicalPages called by the title, returning to title+{:#x}", at - image)
                }
                Some(&at) => format!("XMemMapPhysicalPages called by the title, returning to {at:#x}"),
                None => format!("XMemMapPhysicalPages called by the title from other places (past the first {CALLERS})"),
            },
        };
        tracing::debug!(
            "  changes of title memory's mapping per frame, from {from}: {:.0} calls mapping {:.0} pages, {:.0} calls \
             clearing {:.0} pages",
            per(maps),
            per(mapped),
            per(clears),
            per(cleared)
        );
    }
    let [released, opened] = [0, 1].map(|i| stats::ALIASES[i].swap(0, Relaxed));
    tracing::debug!(
        "  guards given up because the runtime remapped title memory (title_memory_remapped) per frame: {:.0} guarded \
         blocks whose aliases were released (release_aliases), {:.0} protection changes giving those aliases write \
         access back",
        per(released),
        per(opened)
    );
    let longest = stats::LONGEST[0].swap(0, Relaxed);
    let kind = KIND_NAMES.get(stats::LONGEST[1].load(Relaxed) as usize).copied().unwrap_or("?");
    tracing::debug!(
        "  memory-map calls per frame, all: {:.0} calls {:.1} ms, {:.1} of a ms or more ({:.1} ms); the longest {:.1} ms ({kind})",
        per(all[0]),
        per(all[1]) / 1e3,
        per(all[2]),
        per(all[3]) / 1e3,
        longest as f64 / 1e3
    );
}
