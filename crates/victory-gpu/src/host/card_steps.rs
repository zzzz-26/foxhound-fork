//! Steps of a submission that read title memory flights in the air may
//! still write, done on the card in the flights' order instead of on the
//! CPU after a wait for them (`VICTORY_CARD_STEPS`, see [`stage`]).

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use super::*;
use crate::shadow::Shadow;

use super::buffer_versions as version;
use crate::descriptor::PrivateConstant;

/// The stage (`VICTORY_CARD_STEPS`; off by default): `1` constant buffers
/// of descriptor tables (`Step::Fill` with a slot of its own), `2` the
/// title's buffer copies (`Step::Copy`) too, with the steps of the same
/// submission that depend on them. Only with the relay's second stage
/// (`relay_exact`).
///
/// Why: some dispatches a frame (in early submissions) write through a
/// view of a whole large heap of the title's, at places they read out of
/// records in buffers: no bound of what they write is known before they
/// ran (seen in a frame capture: several programs, all through one view of
/// the title's bindless table). A ring of constants can lie in the same
/// heap. One constant buffer of
/// 480 bytes and one copy of 20 KiB a frame, at a new place of the ring
/// each time, waited for these passes to land: 25-30 ms of a 105 ms frame,
/// the submitting thread standing (run record-1; with `VICTORY_FILL_TITLE=1`
/// in run relaycopy-1 the copy alone took over the wait).
///
/// What is done: a list of ours goes to the card in front of the
/// submission's lists, in the same call. It copies the bytes read from the
/// host copy that the flights write into a buffer of ours, and from there
/// to the destination's host copy (a copy), or the fill's descriptor slot
/// is pointed at that buffer (a fill; the slot is the fill's alone, the
/// root signatures say such descriptors are volatile, and the list that
/// names it has not gone to the card).
///
/// Why that is the value the CPU would have read after the wait. After the
/// wait title memory holds, for every byte read, what the title wrote, or
/// what the last of the flights that wrote it wrote (the landings put it
/// there, in order). The host copy on the card holds the same when our list
/// runs: every flight that may write one of these bytes writes this same
/// host copy ([`holder`]: a write through another host copy, a read-back
/// or a value written behind a flight there, and the old wait is taken),
/// they are all ahead of our list on the queue, and the title's own bytes
/// are brought up to date by a refresh step of our list, which is prepared
/// like any other list's (also under flights' declared writes:
/// `stale_under_flights`, which settles if it cannot). Nothing of this
/// submission writes these bytes earlier than our list: the steps are done
/// in front of all its lists in either case, and among themselves in the
/// order they stand in wherever one depends on another: [`plan`] takes
/// every copy and fill of the submission that writes what a taken one
/// reads or writes, or reads what a taken one writes. Every draw that
/// reads a buffer view of the heap relies on the same refresh and the same
/// order; what is new is only that a constant buffer and a copy do too.
/// Where a page is not mapped the host copy may hold other bytes than the
/// CPU's copy would have left: refused.
///
/// For a copy's destination our list declares a shader write, exactly the
/// bytes copied, after a refresh of them: from there on it is what any
/// shader's write is. The relay compares, and puts what changed into title
/// memory before the title is told anything of this flight (its
/// bottom-of-pipe writes and fences come after, in order); CPU steps of
/// later submissions that read it find it declared and wait, or are done
/// here. Refused: a step of the submission that cannot be taken (a texture,
/// vertices expanded, a fill of memory of another kind) reads the
/// destination behind the copy, or a refresh brings another host copy of it
/// up to date ([`plan`], [`elsewhere`]). While such a copy is in the air a
/// submission that refreshes another host copy of its destination, or
/// reads it in a step that is not checked otherwise, waits for it
/// ([`copied_read`]); with the copy done on the CPU it was there at once.
///
/// What stage 2 does not see: code of ours that reads title memory away
/// from a submission's steps (the pass over textures picked by index, while
/// a list is recorded). With the CPU's copy such a read of the destination
/// found the bytes at once; now it finds them when the flight has landed.
/// The landing tells the guards (`crate::watch::landing`), so a texture
/// made from older bytes is made again. This is why stage 2 is its own.
pub(super) fn stage() -> u32 {
    if crate::heapfeed::restrict_submission()||crate::wc65::native_on(){return 0;}
    static STAGE: OnceLock<u32> = OnceLock::new();
    *STAGE.get_or_init(|| match std::env::var("VICTORY_CARD_STEPS").ok().as_deref() {
        Some("1") => 1,
        Some("2") => 2,
        _ => 0,
    })
}

/// Whether a copy at its place in a list ([`place`]) is only in the way of
/// what is done on the card in front of the lists if that stands behind it in
/// them (`VICTORY_PLACED_ORDER=1`; off: wherever it stands), and a
/// submission where it does is cut behind the copy's list ([`cut_for`]). Off:
/// the case did not come up once in runs submit-1 to submit-3, so it has only
/// its tests behind it.
///
/// The fills of constant buffers read a ring of the title's (7,500 a frame
/// in one run), and one copy of a few hundred bytes a frame writes into it at its
/// place in a list. The whole submission was refused for it, and stood 40 to
/// 60 ms until the flights had landed.
fn placed_order() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_PLACED_ORDER") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PLACED_ORDER") || partition_on())
}

fn partition_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_CARD_STEPS_PARTITION"))
}

static PARTITIONS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

// A cross-list dependency may be separated behind the producing list.
// A same-list hazard cannot be split internally; submit only an earlier
// safe prefix, if any, and keep the original wait on the hazardous list.
fn partition_boundary(producer: usize, reader: usize, lists: usize, prefix_safe: bool) -> Option<usize> {
    if producer >= lists || reader >= lists || reader < producer { return None; }
    if reader > producer { return Some(producer + 1); }
    (producer != 0 && prefix_safe).then_some(producer)
}

/// Whether a fill behind a copy at its place in a list that reads only bytes the copy writes is
/// done on the card out of the bytes the copy reads (`VICTORY_PLACED_READS=1`; off: the
/// submission is refused for it, [`BEHIND_PLACED`], and waits until the flights have landed).
///
/// In an early heavy scene this was the one reason submissions were refused for:
/// 0.2 to 0.5 of them a frame, each a wait of about 30 ms for the card, 9 to 14 ms of every
/// frame of the submitting thread (two runs, 2026-11-27, a 12 GB RTX card: 37.9 ms a
/// frame where the title asks for 33.3).
fn placed_reads() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PLACED_READS"))
}

/// Fills of `does` that stand behind a copy at its place, read nothing but bytes it writes and
/// would have to be done on the card (flights write what the copy reads or writes, or what
/// the fill reads): they are made to read the same bytes where the copy takes them from.
/// Returns how many.
///
/// A fill done on the card is done in front of all the lists, the copy at its place in one:
/// the fill would read the destination as it was before the copy. What the copy puts there
/// is its source as the submission finds it (so the CPU does it too, when the submission
/// waits: [`place::Placed`] puts the source's bytes into title memory, the fill reads them
/// there), and that the card holds in front of the lists.
///
/// Left as it is, and refused as before: a fill that reads more than the copy wrote, one
/// whose memory cannot be given bytes on the card, and one with a buffer copy between the
/// copy at its place and itself that writes what either of them reads.
fn read_behind_placed(does: &mut [Does], written: &[(usize, usize)]) -> usize {
    let placed: Vec<(usize, (usize, usize), usize)> = does
        .iter()
        .enumerate()
        .filter_map(|(i, d)| match *d {
            Does::Placed { dst, src, len } => Some((i, (dst, dst + len), src)),
            _ => None,
        })
        .collect();
    if placed.is_empty() {
        return 0;
    }
    let mut moved = 0;
    for i in 0..does.len() {
        let Does::Fill { src, len, asked, to: true } = does[i] else {
            continue;
        };
        // From the fill back: each copy at its place whose bytes it reads (a copy may read
        // what one ahead of it wrote).
        let (mut at, mut before, mut waits) = (src, i, asked);
        let found = loop {
            let Some(&(p, to, from)) = placed.iter().rev().find(|&&(p, to, _)| p < before && meet(to, (at, at + len))) else {
                break before < i;
            };
            let copies = &does[p + 1..before];
            let between =
                |range: (usize, usize)| copies.iter().any(|d| matches!(*d, Does::Copy { dst, len: n, .. } if meet((dst, dst + n), range)));
            if at < to.0 || at + len > to.1 || between((at, at + len)) {
                break false;
            }
            waits |= touches(written, to.0, to.1) || touches(written, from, from + (to.1 - to.0));
            (at, before) = (from + (at - to.0), p);
            if between((at, at + len)) {
                break false;
            }
        };
        // (Nothing in the air writes any of it: title memory has the copy's bytes, the CPU's
        // fill reads them there.)
        if found && waits {
            does[i] = Does::Fill { src: at, len, asked: true, to: true };
            moved += 1;
        }
    }
    if moved > 0 {
        DONE[4].fetch_add(moved as u64, Ordering::Relaxed);
    }
    moved
}

pub(super) fn forward_on() -> bool {
    if crate::heapfeed::restrict_submission()||crate::wc65::native_on(){return false;}
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_CARD_STEPS_FORWARD"))
}
static FORWARD: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn range_forward_on() -> bool {
    if crate::heapfeed::restrict_submission()||crate::wc65::native_on(){return false;}
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_CARD_STEPS_RANGE_FORWARD"))
}
static RANGE_FORWARD: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

// Conflict sets are indexed once per producer. A fill needs only its own
// slice, not a proof that the whole possibly much larger copy is unchanged.
fn slice_conflict(source: (usize, usize), dest: (usize, usize),
    source_writes: &[(usize, usize)], other_copies: &[(usize, usize)]) -> bool {
    touched(source_writes, source) || touched(other_copies, source) || touched(other_copies, dest)
}


/// A direct GPU copy can supply a subsequent constant fill from the original
/// source, but only when the whole source range still denotes the same
/// bytes at the prelude. No partial, chained, scratch-sourced or overlapping
/// copies; no writes to that source by this submission, even WC-only writes.
/// Leave the original Placed command and its landing record intact.
fn forward_range(source: (usize,usize), dest: (usize,usize), read: usize, n: usize) -> Option<usize> {
    let end = read.checked_add(n)?;
    if n == 0 || source.1.checked_sub(source.0)? != dest.1.checked_sub(dest.0)?
        || read < dest.0 || end > dest.1 || meet(source,dest) { return None; }
    source.0.checked_add(read - dest.0)
}

fn forward_placed_fills(does: &mut [Does], steps: &[(usize,usize)],
    dests: &[Option<FillTo>], written: &[(usize,usize)], runs: &[&HostList]) -> Vec<(usize, Arc<Shadow>)> {
    // Avoid ambiguous repeated recordings and cap the expensive fallback.
    if does.len() > 32768 || runs.iter().enumerate().any(|(i,l)| runs[..i].iter().any(|r| std::ptr::eq(*r,*l))) {
        return Vec::new();
    }
    let mut gpu_writes = Vec::new();
    let mut producers = Vec::new();
    for list in runs {
        let deferred = list.deferred();
        if deferred.forward_unknown { return Vec::new(); }
        gpu_writes.extend(deferred.forward_unbacked.iter().copied());
        for (i,step) in deferred.copies.iter().enumerate() {
            match step {
                Step::GpuWrite(_, at, len) => {
                    let Some(end) = at.checked_add(*len) else { return Vec::new(); };
                    gpu_writes.push((*at,end));
                }
                Step::Placed(p) => {
                    if matches!(p.waits(written), place::Waits::Yes) { return Vec::new(); }
                    if let Some(source) = &p.source {
                        producers.push(((std::ptr::from_ref(*list) as usize, i), source.clone(), Arc::as_ptr(&p.shadow) as usize));
                    }
                }
                // Arbitrary CPU work is never forwarded across.
                Step::Run(_) => return Vec::new(),
                _ => {}
            }
        }
    }
    if producers.is_empty() || producers.len() > 16 { return Vec::new(); }
    let writers = {
        let line = line();
        let mut all = writers(&line.line);
        all.extend(line.landing.iter().map(|w| Writer { shadow: w.shadow.clone(), ..*w }));
        all
    };
    let mut redirects = Vec::new();
    for (key, source, dest_key) in producers {
        let Some(p) = steps.iter().position(|&k| k == key) else { continue; };
        let Does::Placed { dst, src, len } = does[p] else { continue; };
        let Some(end) = src.checked_add(len) else { continue; };
        let ranged = range_forward_on();
        let Some(dest_end) = dst.checked_add(len) else { continue; };
        if (!ranged && !read_blocked(written, src, len)) || !source.forward_source_ok() || elsewhere(does, dest_key, dst, dest_end) { continue; }
        let srange = (src,end);
        let drange = (dst,dest_end);
        if meet(srange,drange) { continue; }
        // The original placed GPU copy still reads the *entire* source.
        // A slice-only owner proof cannot authorize that copy when another
        // in-flight resource owns some of its other bytes.
        if !holder(&writers, src, end).is_ok_and(|s| Arc::ptr_eq(&s, &source)) { continue; }
        let mut copy_writes = Vec::new();
        let mut shader_writes = Vec::new();
        if ranged {
            if !touched(written,srange) && !touched(written,drange) { continue; }
            // These conflict sets deliberately include writes anywhere in
            // the submission, not only the commands immediately before the
            // consumer. The prelude still runs before the entire batch.
            for (j,d) in does.iter().enumerate() {
                if j == p { continue; }
                if let Does::Copy { dst,len,.. } | Does::Placed { dst,len,.. } = *d {
                    let Some(end) = dst.checked_add(len) else { return Vec::new(); };
                    copy_writes.push((dst,end));
                }
            }
            join_ranges(&mut copy_writes, []);
            join_ranges(&mut shader_writes, gpu_writes.iter().copied());
        } else {
            if gpu_writes.iter().any(|&r| meet(r,srange)) { continue; }
            if does.iter().enumerate().any(|(j,d)| j != p && match *d {
                Does::Copy { dst,len,.. } | Does::Placed { dst,len,.. } =>
                    dst.checked_add(len).is_none_or(|end| meet((dst,end),srange) || meet((dst,end),drange)),
                _ => false,
            }) { continue; }
        }
        let mut proven: HashMap<(usize, usize), bool> = HashMap::default();
        let mut mapped_dest = None;
        for i in p+1..does.len() {
            // Slots are private volatile descriptors rewritten by the proven
            // existing prelude path. Do not extend this to arbitrary upload
            // buffers until their consumers are audited.
            if !matches!(&dests[i], Some(FillTo::Slot(..))) { continue; }
            let Does::Fill { src: read, len: n, to: true, .. } = does[i] else { continue; };
            if fill_is_titles(read, n) { continue; }
            if let Some(at) = forward_range(srange,drange,read,n) {
                if ranged {
                    RANGE_FORWARD[0].fetch_add(1, Ordering::Relaxed);
                    let (Some(last), Some(read_end)) = (at.checked_add(n), read.checked_add(n)) else { continue; };
                    if !read_blocked(written, at, n) || slice_conflict((at,last), (read,read_end), &shader_writes, &copy_writes) {
                        RANGE_FORWARD[1].fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    // An unmapped destination would not receive these
                    // bytes in the original CPU preparation path.
                    if !*mapped_dest.get_or_insert_with(|| mapped(dst, dest_end, &mut HashMap::default())) { continue; }
                    // Verify the actual owning Shadow of this exact range.
                    // Recheck again during Op construction as in Stage 12.
                    if !*proven.entry((at,n)).or_insert_with(|| holder(&writers, at, last).is_ok_and(|s| Arc::ptr_eq(&s, &source))) {
                        RANGE_FORWARD[2].fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    RANGE_FORWARD[3].fetch_add(1, Ordering::Relaxed);
                }
                redirects.push((i, at, n, source.clone()));
            }
        }
    }
    redirects.sort_unstable_by_key(|r| r.0);
    if redirects.windows(2).any(|w| w[0].0 == w[1].0) { return Vec::new(); }
    let mut owners = Vec::with_capacity(redirects.len());
    for (i,src,len,owner) in redirects {
        does[i] = Does::Fill { src, len, asked: true, to: true };
        owners.push((i,owner));
    }
    owners
}

// A second kind of dependency: the producer already has the exact bytes
// on the CPU, in its private upload snapshot, but its destination cannot
// be updated in title memory until earlier GPU writes have landed. Keep
// the fill at its original CPU position rather than issuing a GPU prelude.
fn scratch_forward_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_CARD_STEPS_SCRATCH_FORWARD"))
}
static SCRATCH_FORWARD: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

#[derive(Clone, Copy)]
struct ScratchRedirect {
    fill: (usize, usize),
    producer: (usize, usize),
    offset: usize,
}

fn scratch_slice(dst: usize, len: usize, src: usize, n: usize) -> Option<usize> {
    let end = dst.checked_add(len)?;
    (n != 0 && src >= dst && src.checked_add(n)? <= end).then(|| src - dst)
}

/// Resolve independent contained reads from their exact CPU snapshot. All
/// other reads (including CPU-only fills, other copies and partial spans)
/// remain subject to the ordinary all-blockers proof. Limit to one recording
/// and reject repeated lists, unknown CPU steps and intersecting producers.
fn scratch_redirects(does: &mut [Does], steps: &[(usize, usize)],
    dests: &[Option<FillTo>], written: &[(usize, usize)], runs: &[&HostList]) -> Vec<ScratchRedirect> {
    if does.len() > 32768 || runs.iter().enumerate().any(|(i,l)| runs[..i].iter().any(|r| std::ptr::eq(*r,*l))) {
        return Vec::new();
    }
    let mut producers = Vec::new();
    for list in runs {
        for (i, step) in list.deferred().copies.iter().enumerate() {
            match step {
                Step::Run(_) => return Vec::new(),
                Step::Placed(p) => {
                    if matches!(p.waits(written), place::Waits::Yes) { return Vec::new(); }
                    if p.cpu_source() && p.shadow.forward_source_ok() && touches(written, p.dst, p.dst + p.len) {
                        producers.push(((std::ptr::from_ref(*list) as usize, i), Arc::as_ptr(&p.shadow) as usize));
                    }
                }
                _ => {}
            }
        }
    }
    if producers.is_empty() || producers.len() > 32 { return Vec::new(); }
    let mut redirects = Vec::new();
    let mut room = HashMap::default();
    let mut captured = 0usize;
    for (key, owner) in producers {
        let Some(p) = steps.iter().position(|&k| k == key) else { continue; };
        let Does::Placed { dst, src, len } = does[p] else { continue; };
        let (Some(dst_end), Some(src_end)) = (dst.checked_add(len), src.checked_add(len)) else { continue; };
        if len == 0 || len > 256 << 10 || captured.saturating_add(len) > 2 << 20 { continue; }
        let (d, r) = ((dst, dst_end), (src, src_end));
        if meet(d, r) || touches(written, src, src_end) || elsewhere(does, owner, dst, dst_end) { continue; }
        // Neither CPU preparation nor the prelude may overwrite any part
        // of the producer's source or destination. This also excludes
        // ambiguous copy chains and aliases until their ownership is known.
        if does.iter().enumerate().any(|(j, step)| j != p && match *step {
            Does::Copy { dst, len, .. } | Does::Placed { dst, len, .. } =>
                dst.checked_add(len).is_none_or(|end| meet((dst,end),d) || meet((dst,end),r)),
            _ => false,
        }) { continue; }
        let first = redirects.len();
        for i in p+1..does.len() {
            if steps[i].0 != key.0 { break; }
            if !matches!(&dests[i], Some(FillTo::Slot(..))) { continue; }
            let Does::Fill { src: read, len: n, to: true, .. } = does[i] else { continue; };
            if let Some(offset) = scratch_slice(dst, len, read, n) {
                if fill_is_titles(read, n) { continue; }
                redirects.push((i, ScratchRedirect { fill: steps[i], producer: key, offset }));
            }
        }
        // The ordinary CPU copy would not write an unmapped destination.
        // Check its complete extent, not merely the slices being forwarded.
        if redirects.len() != first {
            if !mapped(dst, dst_end, &mut room) { redirects.truncate(first); }
            else { captured += len; }
        }
    }
    redirects.sort_unstable_by_key(|r| r.0);
    if redirects.windows(2).any(|w| w[0].0 == w[1].0) { return Vec::new(); }
    let mut out = Vec::with_capacity(redirects.len());
    for (i, redirect) in redirects {
        // This fill reads a private, already captured CPU snapshot, not
        // title memory. It must not enter the GPU's prelude selection.
        does[i] = Does::Read { from: 0, to: 0, asked: false };
        out.push(redirect);
    }
    out
}

/// Before the submission is prepared: until no flight in the air may write `ranges` (the source
/// and destination of each copy at its place that needs it, [`Taken::placed_wait`]). Landings
/// come in order, so this is the last flight that writes them, not the card's other work.
/// True when it stood: some flight had to land first. Submissions that found nothing in the way
/// are counted apart ([`PLACED_FREE`]).
pub(super) fn wait_for_placed(ranges: &[(usize, usize)]) -> bool {
    let started = std::time::Instant::now();
    let stood = relay_wait(WHY_READ, |line| !ranges.iter().any(|&(from, to)| touches(&line.written, from, to)));
    PLACED_WAITED_US.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
    if !stood {
        PLACED_FREE.fetch_add(1, Ordering::Relaxed);
    }
    stood
}

/// Submissions whose wait for a copy at its place's flights found none of them in the air, since
/// the last line: they did not redo the heaps' sync.
static PLACED_FREE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether a step reads the destination of a copy at its place whose source or destination
/// flights may write: title memory does not hold that copy's bytes until they have landed
/// (`place::Placed`), so a texture, expanded vertices, a buffer copy or a fill that reads them
/// there reads what was there before. Without [`read_behind_placed`] the fills behind the copy
/// had the submission refused, and it waited; with them out of the way nothing did.
/// Seen as one character's skin drawn as coloured noise for some seconds in an early scene (runs
/// d1 and rel2b of 2026-11-27, not in v5q and v6q with the same switches).
fn placed_read_on_cpu(does: &[Does], written: &[(usize, usize)]) -> Option<&'static str> {
    for (p, d) in does.iter().enumerate() {
        let Does::Placed { dst, src, len } = *d else { continue; };
        if !touches(written, src, src + len) && !touches(written, dst, dst + len) { continue; }
        let to = (dst, dst + len);
        for (i, r) in does.iter().enumerate() {
            let reason = match *r {
                Does::Read { from, to: end, .. } if meet((from, end), to) => "placed dependency: other CPU read (texture or expanded vertices)",
                Does::Copy { src, len: n, .. } if meet((src, src + n), to) => "placed dependency: ordinary copy source",
                Does::Fill { src, len: n, to: false, .. } if meet((src, src + n), to) => "placed dependency: CPU-only fill",
                Does::Fill { src, len: n, to: true, .. } if meet((src, src + n), to) => "placed dependency: fill not redirected",
                Does::Placed { src, len: n, .. } if i != p && meet((src, src + n), to) => "placed dependency: another placed copy source",
                _ => continue,
            };
            return Some(reason);
        }
    }
    None
}

/// Why [`plan`] refuses for [`place`].
const BEHIND_PLACED: &str = "a copy at its place in a list writes what it reads, or reads or writes what it writes";

/// The bytes of our buffer between reading and writing: what one submission
/// may do this way (each place read once, however many fills take it).
const BETWEEN: u64 = 4 << 20;
const MIN_BETWEEN: u64 = 64 << 10;

fn compact_layout() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_CARD_STEPS_COMPACT"))
}

fn sized_between() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_CARD_STEPS_SIZED"))
}

fn batch_slots() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_CARD_STEPS_SLOTS_BATCH"))
}

fn between_capacity(required: u64, sized: bool) -> Option<u64> {
    if required > BETWEEN { return None; }
    Some(if sized { required.max(MIN_BETWEEN).next_power_of_two() } else { BETWEEN })
}

/// The most steps of a submission done this way.
const MOST: usize = 16384;

/// The most bytes between two places of one host copy read by one copy into
/// the buffer between (`VICTORY_CARD_STEPS_JOIN`, 4096 when unset; 0: each
/// place its own copy, as before).
///
/// A frame's 2,000-5,000 fills of constant buffers read some hundreds of
/// bytes each out of a ring of the title's, one after the other: each was a copy
/// of its own on the card, and with the copy back out of it 10,000 commands
/// a frame of the card's ~11,000 (run of 2026-11-28 04:05, the card 92 %
/// busy in the drive). The gaps are copied too (into our buffer only: no
/// step reads them), and the refresh of the host copy covers them already
/// (it runs from the first range read to the last).
fn join_gap() -> usize {
    static GAP: OnceLock<usize> = OnceLock::new();
    *GAP.get_or_init(|| {
        std::env::var("VICTORY_CARD_STEPS_JOIN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(4096)
    })
}

/// A range of a host copy that steps read, and where it goes in the buffer
/// between ([`lay_out`]).
#[derive(Clone, Copy, Debug, Default)]
struct Place {
    /// The host copy, by its address.
    from: usize,
    src: usize,
    len: usize,
    level: u32,
    /// Read through a descriptor slot: a constant buffer view, whose address
    /// must lie on 256 bytes.
    slot: bool,
    at: u64,
}

/// One copy into the buffer between: of the host copy that place `first`
/// reads, `[src, src + len)` to `at`.
#[derive(Debug)]
struct Span {
    first: usize,
    src: usize,
    len: usize,
    level: u32,
    at: u64,
}

/// Lays out the places in the buffer between (sets their `at`) and returns
/// the copies that bring them there: the places of one host copy and level
/// in address order, one copy for each run whose gaps are at most `gap`
/// bytes. A place in a run lies as far from the run's start as its address
/// does, and a run starts at an offset that is its address's modulo 256, so
/// a place on 256 bytes in title memory is on 256 bytes here too. A place
/// read by a slot whose address is not on 256 bytes gets a copy of its own
/// at an offset on 256 bytes, as every place did with no joining (`gap` 0
/// keeps that for all).
fn lay_out(places: &mut [Place], gap: usize) -> Vec<Span> {
    let mut order: Vec<usize> = (0..places.len()).collect();
    order.sort_by_key(|&i| (places[i].from, places[i].level, places[i].src));
    let mut spans: Vec<Span> = Vec::new();
    // Whether the last span takes more places.
    let mut open = false;
    let mut end = 0u64;
    for i in order {
        let p = places[i];
        let mirrored = gap > 0 && (!p.slot || p.src.is_multiple_of(256));
        let joins = open
            && mirrored
            && spans.last().is_some_and(|s| {
                places[s.first].from == p.from && s.level == p.level && p.src <= s.src.saturating_add(s.len).saturating_add(gap)
            });
        if joins {
            let s = spans.last_mut().unwrap_or_else(|| unreachable!());
            s.len = s.len.max(p.src + p.len - s.src);
            places[i].at = s.at + (p.src - s.src) as u64;
            end = end.max(s.at + s.len as u64);
        } else {
            let base = end.next_multiple_of(256);
            let at = if mirrored { base + (p.src % 256) as u64 } else { base };
            places[i].at = at;
            spans.push(Span { first: i, src: p.src, len: p.len, level: p.level, at });
            end = at + p.len as u64;
            open = mirrored;
        }
    }
    spans
}

/// Alternative layout: reads with the same source residue modulo 256 can
/// share a copy even when their CBVs were not originally 256-byte aligned.
/// Different resources and dependency levels still cannot share a span.
/// Non-slot reads keep the original residue-zero group.
fn lay_out_residues(places: &mut [Place], gap: usize) -> Vec<Span> {
    if gap == 0 { return lay_out(places, 0); }
    let residue = |p: Place| if p.slot { p.src % 256 } else { 0 };
    let mut order: Vec<usize> = (0..places.len()).collect();
    order.sort_unstable_by_key(|&i| (places[i].from, places[i].level, residue(places[i]), places[i].src, i));
    let mut spans: Vec<Span> = Vec::new();
    let mut end = 0u64;
    for i in order {
        let p = places[i];
        let r = residue(p);
        let joins = spans.last().is_some_and(|s| {
            places[s.first].from == p.from && s.level == p.level
                && residue(places[s.first]) == r
                && p.src <= s.src.saturating_add(s.len).saturating_add(gap)
        });
        if joins {
            let s = spans.last_mut().unwrap();
            s.len = s.len.max(p.src + p.len - s.src);
            places[i].at = s.at + (p.src - s.src) as u64;
            end = end.max(s.at + s.len as u64);
        } else {
            // Preserve the requested CBV alignment. Non-slot ranges in
            // the residue-zero group retain their original byte offset.
            let at = end.next_multiple_of(256) + ((p.src % 256 + 256 - r) % 256) as u64;
            places[i].at = at;
            spans.push(Span { first: i, src: p.src, len: p.len, level: p.level, at });
            end = at + p.len as u64;
        }
    }
    spans
}

// D3D12 CBVs (and their raw twins) extend to a whole 256 bytes, capped at
// 64 KiB. Include their full view in the required resource capacity.
fn layout_required(places: &[Place], spans: &[Span]) -> u64 {
    let copied = spans.iter().map(|s| s.at + s.len as u64).max().unwrap_or(0);
    places.iter().filter(|p| p.slot)
        .map(|p| p.at + (p.len.min(64 << 10) as u64).next_multiple_of(256))
        .fold(copied, u64::max)
}

fn layout_bytes(spans: &[Span]) -> u64 {
    spans.iter().map(|s| s.len as u64).sum()
}

// Try the alternate grouping only when it reduces commands, fits in no
// more scratch capacity, and does not increase copied bytes by more than
// 25%. If the configured gap makes the original layout too large, try
// a smaller gap before falling back to a CPU wait. Never modify the plan.
fn choose_layout(places: &mut [Place], gap: usize, compact: bool) -> (Vec<Span>, u64, bool) {
    let mut spans = lay_out(places, gap);
    let mut required = layout_required(places, &spans);
    if !compact { return (spans, required, false); }
    let mut changed = false;
    if gap != 0 && places.iter().any(|p| p.slot && p.src % 256 != 0) {
        let mut alt = places.to_vec();
        let candidate = lay_out_residues(&mut alt, gap);
        let need = layout_required(&alt, &candidate);
        let bytes = layout_bytes(&spans);
        if need <= BETWEEN && (required > BETWEEN ||
            (candidate.len() < spans.len() && need <= required && layout_bytes(&candidate) <= bytes + bytes / 4)) {
            places.copy_from_slice(&alt);
            spans = candidate;
            required = need;
            changed = true;
        }
    }
    if required > BETWEEN {
        for smaller in [gap.min(4096), 0] {
            if smaller == gap { continue; }
            let candidate = lay_out(places, smaller);
            required = layout_required(places, &candidate);
            spans = candidate;
            changed = true;
            if required <= BETWEEN { break; }
        }
    }
    (spans, required, changed)
}

// A read-only, single-level prelude already has a common visibility
// point: the actual host resource and its bytes after the admitted
// refresh. Exact ranges are deduplicated before layout. The old layout
// isolates every unaligned slot, even if another slot has the same
// residue and an overlapping immutable range. Repack those views without
// inventing a cross-list or cross-submission ownership proof.
fn stage38_snapshot_packing() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE38_SNAPSHOT_PACKING"))
}
static STAGE38_PACKING: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

// The raw twin and CBV both expose a rounded view. Require the same
// source prefix to cover the whole rounded view, not just the requested
// len. Partial/undefined tails are never redirected or relocated.
// Layout spans are ordered by scratch offset and never overlap.
fn slot_prefix(p: &Place, places: &[Place], spans: &[Span]) -> Option<u64> {
    if !p.slot || p.at % 256 != 0 || p.len == 0 || p.len > 65536 { return None; }
    let i = spans.partition_point(|s| s.at <= p.at).checked_sub(1)?;
    let s = &spans[i];
    let delta = p.at.checked_sub(s.at)?;
    let rounded = (p.len as u64).next_multiple_of(256);
    if places.get(s.first)?.from != p.from || s.level != p.level
        || s.src.checked_add(usize::try_from(delta).ok()?) != Some(p.src)
        || delta.checked_add(p.len as u64)? > s.len as u64
        || spans.get(i + 1).is_some_and(|next| next.at < p.at + rounded)
    { return None; }
    Some((s.len as u64 - delta).min(rounded))
}

// Remove contained copies independently of unrelated partial CBV views.
// Do not move surviving spans: a refused slot still observes its original
// scratch offset and copied bytes. Every redirected view must fit in the
// original copy AND in the containing copy, including rounded padding.
fn share_contained_snapshots(places: &mut [Place], spans: &[Span]) -> Option<(Vec<Span>, u64)> {
    if spans.len() < 2 || places.iter().any(|p| !p.slot || p.level != 0) { return None; }
    let mut complete = vec![true; spans.len()];
    let mut owners = Vec::with_capacity(places.len());
    for p in places.iter() {
        let i = spans.partition_point(|s| s.at <= p.at).checked_sub(1)?;
        complete[i] &= slot_prefix(p, places, spans) == Some((p.len as u64).next_multiple_of(256));
        owners.push(i);
    }
    // A resource/level/residue group has one affine source-to-scratch
    // mapping modulo CBV alignment. Longest first for identical starts.
    let key = |i: usize| {
        let s = &spans[i];
        (places[s.first].from, s.level, (s.src.wrapping_sub(s.at as usize)) & 255)
    };
    let mut order: Vec<_> = (0..spans.len()).collect();
    order.sort_unstable_by_key(|&i| (key(i), spans[i].src, std::cmp::Reverse(spans[i].len)));
    let mut representative: Option<usize> = None;
    let mut redirect: Vec<_> = (0..spans.len()).collect();
    let mut removed = 0;
    for i in order {
        let s = &spans[i];
        if let Some(j) = representative.filter(|&j| key(j) == key(i)) {
            let t = &spans[j];
            if complete[i] && t.src <= s.src && s.src + s.len <= t.src + t.len {
                redirect[i] = j;
                removed += 1;
                continue;
            }
            if s.src + s.len <= t.src + t.len { continue; }
        }
        representative = Some(i);
    }
    if removed == 0 { return None; }
    for (p, i) in places.iter_mut().zip(owners) {
        if redirect[i] != i {
            let s = &spans[redirect[i]];
            p.at = s.at + (p.src - s.src) as u64;
        }
    }
    let kept: Vec<_> = spans.iter().enumerate().filter(|(i, _)| redirect[*i] == *i)
        .map(|(_, s)| Span { first: s.first, src: s.src, len: s.len, level: s.level, at: s.at }).collect();
    let need = layout_required(places, &kept);
    Some((kept, need))
}

// A candidate may improve at least one of copy-span count, actual copied
// bytes, or scratch capacity, but never trade a regression in one for an
// improvement in another. This is stricter than the older compact mode.
// The actual allocation is rounded by between_capacity below.
fn repack_snapshots(places: &mut [Place], old: &[Span], required: u64, gap: usize)
    -> Option<(Vec<Span>, u64)> {
    if places.len() < 2 || gap == 0 || places.iter().any(|p| !p.slot || p.level != 0 || p.len > 65536)
        || !places.iter().any(|p| p.src % 256 != 0) { return None; }
    let mut packed = places.to_vec();
    // Limit gap copying for the new residue grouping. Exact same-residue
    // overlapping/adjacent ranges are still combined; no 16KiB hole is
    // copied just to remove a command. Preserve baseline padding below.
    let candidate = lay_out_residues(&mut packed, gap.min(256));
    let need = layout_required(&packed, &candidate);
    let (old_bytes, new_bytes) = (layout_bytes(old), layout_bytes(&candidate));
    if candidate.len() > old.len() || new_bytes > old_bytes || need > required
        || (candidate.len() == old.len() && new_bytes == old_bytes && need == required)
    { return None; }
    if places.iter().zip(&packed).any(|(a,b)| {
        match (slot_prefix(a, places, old), slot_prefix(b, &packed, &candidate)) {
            (Some(x), Some(y)) => {
                let rounded = (a.len as u64).next_multiple_of(256);
                x != rounded || y != rounded
            }
            _ => true,
        }
    }) { return None; }
    places.copy_from_slice(&packed);
    Some((candidate, need))
}

/// How a fill's bytes get where its list reads them, if the card brings
/// them.
#[derive(Clone)]
pub(super) enum FillTo {
    /// A descriptor slot that shows the fill's memory, and nothing else does
    /// (title heap, slot): it is made to show our buffer instead.
    Slot(PrivateConstant),
    /// A buffer the card can write, filled from its beginning.
    Buffer(ID3D12Resource),
}

/// Title memory something in the air writes: the host copy it goes through
/// (`None`: none, the bytes reach title memory when the flight lands), from,
/// to, and whether it is the destination of a copy done here.
pub(super) struct Writer {
    shadow: Option<Arc<Shadow>>,
    from: usize,
    to: usize,
    copy: bool,
}

/// What `items` of the line write.
pub(super) fn writers(items: &[Late]) -> Vec<Writer> {
    let mut out = Vec::new();
    for item in items {
        match item {
            Late::Run(flight) => {
                for (shadow, ranges) in &flight.back {
                    out.extend(ranges.iter().map(|&(from, to)| Writer {
                        shadow: Some(shadow.clone()),
                        from,
                        to,
                        copy: false,
                    }));
                }
                out.extend(flight.publication_ranges.iter().map(|&(from, to)| Writer {
                    shadow: None, from, to, copy: false,
                }));
                out.extend(flight.own.iter().flat_map(Taken::copied));
            }
            Late::Write(at, _, bytes) => out.push(Writer {
                shadow: None,
                from: *at,
                to: *at + *bytes,
                copy: false,
            }),
            Late::Signal(..) => {}
        }
    }
    out
}

/// The destinations of copies done here that have not landed.
pub(super) fn copies(line: &Line) -> Vec<Writer> {
    if stage() < 2 {
        return Vec::new();
    }
    let flying = line.line.iter().filter_map(|l| match l {
        Late::Run(flight) => flight.own.as_ref(),
        _ => None,
    });
    let landing = line.landing.iter().filter(|w| w.copy).map(|w| Writer {
        shadow: w.shadow.clone(),
        ..*w
    });
    flying.flat_map(Taken::copied).chain(landing).collect()
}

/// Whether `runs` refresh another host copy of a destination in `copies`,
/// or read it in a step that flights are not waited for otherwise
/// (`Step::Host`): that reads title memory, where the copy is not yet.
pub(super) fn copied_read(copies: &[Writer], runs: &[&HostList]) -> bool {
    if copies.is_empty() {
        return false;
    }
    runs.iter().any(|list| {
        list.deferred().copies.iter().any(|step| match step {
            Step::Refresh(shadow, at, len) => copies
                .iter()
                .any(|w| w.from < *at + *len && *at < w.to && w.shadow.as_ref().is_none_or(|s| !Arc::ptr_eq(s, shadow))),
            Step::Host(_, (from, to)) => copies.iter().any(|w| w.from < *to && *from < w.to),
            Step::Plane((at, len), _) => copies.iter().any(|w| w.from < at.saturating_add(*len) && *at < w.to),
            _ => false,
        })
    })
}

/// What a step of a submission does to title memory, as the plan sees it.
/// `asked`: flights in the air stop it from being done on the CPU now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Does {
    Copy { dst: usize, src: usize, len: usize, asked: bool },
    /// `to`: its memory can be given the bytes on the card.
    Fill { src: usize, len: usize, asked: bool, to: bool },
    /// Another read on the CPU (a texture, vertices expanded).
    Read { from: usize, to: usize, asked: bool },
    /// A refresh of a host copy (named by its address).
    Refresh { shadow: usize, from: usize, to: usize },
    /// A copy that its list does on the card ([`place`]).
    Placed { dst: usize, src: usize, len: usize },
    /// Anything, anywhere.
    Run,
}

fn meet(a: (usize, usize), b: (usize, usize)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

/// The bytes `d` reads and writes as a copy or a fill (empty ranges for
/// what it does not).
fn reads_writes(d: &Does) -> Option<((usize, usize), (usize, usize))> {
    match *d {
        Does::Copy { dst, src, len, .. } => Some(((src, src + len), (dst, dst + len))),
        Does::Fill { src, len, .. } => Some(((src, src + len), (0, 0))),
        _ => None,
    }
}

fn touched(ranges: &[(usize, usize)], r: (usize, usize)) -> bool {
    touches(ranges, r.0, r.1)
}

fn graph_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_CARD_STEPS_GRAPH"))
}
static GRAPH: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

// A compressed interval DAG. A node's label is the largest predecessor
// level plus one, or zero where no predecessor touches the range. The
// range-max tree stores both an aggregate and the node's lazy lower bound.
// Range chmax is sufficient: levels never become smaller.
struct RangeLevels {
    n: usize,
    nodes: Vec<(u32,u32)>,
}
impl RangeLevels {
    fn new(n: usize) -> Self {
        let n = n.max(1).next_power_of_two();
        Self { n, nodes: vec![(0,0); 2*n] }
    }
    fn raise(&mut self, lo: usize, hi: usize, level: u32) {
        if lo < hi { self.raise_at(1, 0, self.n, lo, hi, level); }
    }
    fn raise_at(&mut self, i: usize, a: usize, b: usize, lo: usize, hi: usize, level: u32) {
        if hi <= a || b <= lo { return; }
        if lo <= a && b <= hi {
            self.nodes[i].0 = self.nodes[i].0.max(level);
            self.nodes[i].1 = self.nodes[i].1.max(level);
            return;
        }
        let m = a + (b-a)/2;
        self.raise_at(i*2,a,m,lo,hi,level);
        self.raise_at(i*2+1,m,b,lo,hi,level);
        self.nodes[i].0 = self.nodes[i].1.max(self.nodes[i*2].0).max(self.nodes[i*2+1].0);
    }
    fn highest(&self, lo: usize, hi: usize) -> u32 {
        if lo < hi { self.highest_at(1,0,self.n,lo,hi) } else { 0 }
    }
    fn highest_at(&self, i: usize, a: usize, b: usize, lo: usize, hi: usize) -> u32 {
        if hi <= a || b <= lo { return 0; }
        if lo <= a && b <= hi { return self.nodes[i].0; }
        let m = a + (b-a)/2;
        self.nodes[i].1.max(self.highest_at(i*2,a,m,lo,hi)).max(self.highest_at(i*2+1,m,b,lo,hi))
    }
}

fn graph_levels(does: &[Does], order: &[usize]) -> Vec<(usize,u32)> {
    let mut points = Vec::with_capacity(order.len()*4);
    for &i in order {
        if let Some((r,w)) = reads_writes(&does[i]) {
            if r.0 < r.1 { points.extend([r.0,r.1]); }
            if w.0 < w.1 { points.extend([w.0,w.1]); }
        }
    }
    points.sort_unstable(); points.dedup();
    let range = |(a,b): (usize,usize)| if a >= b { (0,0) }
        else { (points.binary_search(&a).unwrap(),points.binary_search(&b).unwrap()) };
    let mut reads = RangeLevels::new(points.len());
    let mut writes = RangeLevels::new(points.len());
    let mut out = Vec::with_capacity(order.len());
    for &i in order {
        let Some((r,w)) = reads_writes(&does[i]) else { continue; };
        let (ra,rb) = range(r); let (wa,wb) = range(w);
        let level = writes.highest(ra,rb).max(writes.highest(wa,wb)).max(reads.highest(wa,wb));
        reads.raise(ra,rb,level+1); writes.raise(wa,wb,level+1);
        out.push((i,level));
    }
    out
}

/// The steps of `does` (by place) to be done on the card, in order, each
/// with its level; or why not. All that are asked for, and every copy and
/// fill that is in the way of one that is done there: it writes what that
/// one reads or writes, or reads what it writes, whichever comes first. So
/// what is left on the CPU writes none of their bytes, and reads of them
/// only what a taken copy has not been told to write yet: bytes a step
/// ahead of it reads, in title memory as it is.
///
/// `behind`: for [`BEHIND_PLACED`], the copy at its place and the first step
/// behind it that is in its way.
///
/// Steps of a level are done together, every read before every write; a
/// step that writes what an earlier one reads or writes, or reads what it
/// writes, is of a higher level. Our list does them level by level.
fn plan(does: &[Does], stage: u32, by_order: bool, behind: &mut Option<(usize, usize)>) -> Result<Vec<(usize, u32)>, &'static str> {
    let takes = |d: &Does| match *d {
        Does::Copy { .. } if stage < 2 => Err("a buffer copy (VICTORY_CARD_STEPS=2 does it on the card)"),
        Does::Fill { to: false, .. } => Err("a fill of memory the card cannot be given the bytes of"),
        _ => Ok(()),
    };
    let has_copy = does.iter().any(|d| matches!(d, Does::Copy { .. }));
    let has_placed = does.iter().any(|d| matches!(d, Does::Placed { .. }));
    let mut taken = vec![false; does.len()];
    let (mut read, mut written) = (Vec::new(), Vec::new());
    let mut more = Vec::new();
    for (i, d) in does.iter().enumerate() {
        match *d {
            Does::Run => return Err("a step of ours runs"),
            Does::Read { asked: true, .. } => return Err("a texture reads it"),
            Does::Copy { asked: true, .. } | Does::Fill { asked: true, .. } => more.push(i),
            _ => {}
        }
    }
    while !more.is_empty() {
        // (Joined once for the round: one by one the 2,800 fills of a frame
        // sorted the ranges each time, 16 ms of the submitting thread.)
        let (mut reads, mut writes) = (Vec::new(), Vec::new());
        for i in std::mem::take(&mut more) {
            takes(&does[i])?;
            taken[i] = true;
            if let Some((r, w)) = reads_writes(&does[i]) {
                if w.0 < w.1 && meet(r, w) {
                    return Err("a copy onto itself");
                }
                if has_copy || has_placed {
                    reads.push(r);
                }
                if w.0 < w.1 {
                    writes.push(w);
                }
            }
        }
        if !reads.is_empty() {
            join_ranges(&mut read, reads);
        }
        if !writes.is_empty() {
            join_ranges(&mut written, writes);
        }
        if taken.iter().filter(|t| **t).count() > MOST {
            return Err("too many steps depend on it");
        }
        if !written.is_empty() || has_copy {
            for (i, d) in does.iter().enumerate() {
                // A fill that cannot be taken is looked at below.
                if taken[i] || matches!(d, Does::Fill { to: false, .. }) {
                    continue;
                }
                if let Some((r, w)) = reads_writes(d)
                    && (touched(&written, r) || touched(&written, w) || touched(&read, w))
                {
                    more.push(i);
                }
            }
        }
    }
    // A copy at its place in a list comes after what is done in front of all
    // of them: as it should after the steps ahead of it, but not after those
    // behind it that read or write its bytes.
    if has_placed {
        for (p, d) in does.iter().enumerate() {
            if let Does::Placed { dst, src, len } = *d
                && (touched(&read, (dst, dst + len)) || touched(&written, (dst, dst + len)) || touched(&written, (src, src + len)))
            {
                let (to, from) = ((dst, dst + len), (src, src + len));
                let in_the_way = |i: usize| {
                    reads_writes(&does[i]).is_some_and(|(r, w)| meet(r, to) || w.0 < w.1 && (meet(w, to) || meet(w, from)))
                };
                let found = (p + 1..does.len()).find(|&i| taken[i] && in_the_way(i));
                *behind = found.map(|i| (p, i));
                if !by_order || found.is_some() {
                    return Err(BEHIND_PLACED);
                }
            }
        }
    }
    let order: Vec<usize> = (0..does.len()).filter(|&i| taken[i]).collect();
    // What stays on the CPU and reads what an earlier taken copy writes
    // would read it too early.
    if !written.is_empty() {
        let mut behind: Vec<(usize, usize)> = Vec::new();
        let mut behind_dirty = false;
        for (i, d) in does.iter().enumerate() {
            if taken[i] {
                if let Some((_, w)) = reads_writes(d)
                    && w.0 < w.1
                {
                    behind.push(w);
                    behind_dirty = true;
                }
                continue;
            }
            match *d {
                Does::Read { from, to, .. } => {
                    if behind_dirty {
                        let pending = std::mem::take(&mut behind);
                        join_ranges(&mut behind, pending);
                        behind_dirty = false;
                    }
                    if touched(&behind, (from, to)) {
                        return Err("a texture or expanded vertices read what it writes");
                    }
                }
                Does::Fill { src, len, .. } => {
                    if behind_dirty {
                        let pending = std::mem::take(&mut behind);
                        join_ranges(&mut behind, pending);
                        behind_dirty = false;
                    }
                    if touched(&behind, (src, src + len)) {
                        return Err("a fill of memory the card cannot be given the bytes of reads what it writes");
                    }
                }
                _ => {}
            }
        }
    }
    if graph_on() {
        let copies = order.iter().filter(|&&i| matches!(does[i], Does::Copy { .. })).count();
        if copies == 0 {
            return Ok(order.into_iter().filter(|&i| reads_writes(&does[i]).is_some()).map(|i| (i,0)).collect());
        }
        // For tiny plans the old straight scan has lower fixed overhead.
        if copies.saturating_mul(order.len()) >= 16384 {
            let out = graph_levels(does, &order);
            GRAPH[0].fetch_add(1, Ordering::Relaxed);
            GRAPH[1].fetch_add(out.len() as u64, Ordering::Relaxed);
            GRAPH[2].fetch_add(out.iter().map(|&(_,l)| l as u64).max().unwrap_or(0)+1, Ordering::Relaxed);
            return Ok(out);
        }
    }
    let mut out: Vec<(usize, u32)> = Vec::with_capacity(order.len());
    // The copies among them, which alone put others behind them or have to
    // stand behind others.
    let mut copies: Vec<usize> = Vec::new();
    for &i in &order {
        let Some((r, w)) = reads_writes(&does[i]) else {
            continue;
        };
        let writes = w.0 < w.1;
        let mut level = 0;
        // Behind what writes what this reads or writes, and, if this
        // writes, behind what reads it.
        if writes {
            for (j, at) in out.iter().copied() {
                let Some((jr, jw)) = reads_writes(&does[j]) else {
                    continue;
                };
                if at >= level && (meet(jw, r) || meet(jw, w) || meet(jr, w)) {
                    level = at + 1;
                }
            }
        } else if !copies.is_empty() {
            for &k in &copies {
                let (j, at) = out[k];
                let Some((jr, jw)) = reads_writes(&does[j]) else {
                    continue;
                };
                if at >= level && (meet(jw, r) || meet(jw, w) || meet(jr, w)) {
                    level = at + 1;
                }
            }
        }
        if writes {
            copies.push(out.len());
        }
        out.push((i, level));
    }
    Ok(out)
}

/// Whether a refresh of `does` brings a host copy other than `shadow` up to
/// date in `[from, to)`.
fn elsewhere(does: &[Does], shadow: usize, from: usize, to: usize) -> bool {
    does.iter().any(|d| match *d {
        Does::Refresh { shadow: s, from: a, to: b } => s != shadow && meet((a, b), (from, to)),
        _ => false,
    })
}

// Ordered interval index of in-flight owners. Unlike an address-to-resource
// guess, this preserves every overlapping declaration, including unknown
// readbacks and overlapping aliases. Newly planned writes join the tail;
// rebuild at a bounded size so a long copy chain stays indexed.
struct OwnerIndex {
    sorted: Vec<usize>,
    maxima: Vec<usize>,
    indexed: usize,
}
impl OwnerIndex {
    fn new(writers: &[Writer]) -> Self {
        let mut sorted: Vec<_> = (0..writers.len()).collect();
        sorted.sort_unstable_by_key(|&i| (writers[i].from,writers[i].to,i));
        let mut max = 0;
        let maxima = sorted.iter().map(|&i| { max = max.max(writers[i].to); max }).collect();
        Self { sorted, maxima, indexed: writers.len() }
    }
    fn overlapping<'a>(&'a self, writers: &'a [Writer], from: usize, to: usize) -> impl Iterator<Item=&'a Writer> + 'a {
        let end = self.sorted.partition_point(|&i| writers[i].from < to);
        let start = self.maxima[..end].partition_point(|&m| m <= from);
        self.sorted[start..end].iter().map(|&i| &writers[i])
            .chain(writers[self.indexed..].iter())
            .filter(move |w| meet((w.from,w.to),(from,to)))
    }
    fn holder(&mut self, writers: &[Writer], from: usize, to: usize) -> Result<Arc<Shadow>, &'static str> {
        if writers.len().saturating_sub(self.indexed) >= 64 { *self = Self::new(writers); }
        holder_of(self.overlapping(writers,from,to),from,to)
    }
}

/// The host copy that holds `[from, to)` on the card once what `writers`
/// write is there: the one they all write it through, or without any the
/// one shaders would be given.
fn holder(writers: &[Writer], from: usize, to: usize) -> Result<Arc<Shadow>, &'static str> {
    holder_of(writers.iter().filter(|w| meet((w.from, w.to), (from, to))),from,to)
}
fn holder_of<'a>(writers: impl Iterator<Item=&'a Writer>, from: usize, to: usize) -> Result<Arc<Shadow>, &'static str> {
    let mut found: Option<&Arc<Shadow>> = None;
    for w in writers {
        match (&w.shadow, found) {
            (None, _) => return Err("a read-back or a value behind a flight is written there"),
            (Some(s), Some(f)) if !Arc::ptr_eq(s, f) => return Err("flights write it through two host copies"),
            (Some(s), _) => found = Some(s),
        }
    }
    let shadow = match found {
        Some(s) => s.clone(),
        None => crate::shadow::find(from as u64, (to - from) as u64).ok_or("no host copy of it")?,
    };
    let (start, len) = shadow.span();
    if shadow.in_place() || (from as u64) < start || to as u64 > start + len {
        return Err("no host copy holds all of it");
    }
    Ok(shadow)
}

/// What the steps of `runs` do, and which step each is (its list by address,
/// its place in it). `written`: what flights may write.
fn does_of(written: &[(usize, usize)], runs: &[&HostList]) -> (Vec<Does>, Vec<(usize, usize)>) {
    let (does, steps, _) = does_and_fills(written, runs, false);
    (does, steps)
}

/// [`does_of`], and with `fills` where each fill goes ([`FillTo`], `None` for
/// every other step), read in the same walk under each list's lock: one
/// look-up and lock per fill afterwards was some 6,500 a frame on the
/// submitting thread.
fn does_and_fills(
    written: &[(usize, usize)],
    runs: &[&HostList],
    fills: bool,
) -> (Vec<Does>, Vec<(usize, usize)>, Vec<Option<FillTo>>) {
    let mut does = Vec::new();
    let mut dests = Vec::new();
    // Which step each is. One list's lock at a time: a submission may
    // name a list twice.
    let mut steps = Vec::new();
    for list in runs {
        for (i, step) in list.deferred().copies.iter().enumerate() {
            does.push(match step {
                &Step::Copy(dst, src, len) => Does::Copy {
                    dst,
                    src,
                    len,
                    asked: copy_blocked(written, dst, src, len).is_some(),
                },
                Step::Fill(to, src, len) => Does::Fill {
                    src: *src,
                    len: *len,
                    asked: read_blocked(written, *src, *len),
                    to: to.can_run_on_card(),
                },
                Step::Texture(staging) => {
                    let (at, len) = staging.memory();
                    Does::Read {
                        from: at,
                        to: at + len,
                        asked: touches(written, at, at + len),
                    }
                }
                &Step::Plane((at, len), _) => Does::Read {
                    from: at,
                    to: at.saturating_add(len),
                    asked: touches(written, at, at.saturating_add(len)),
                },
                &Step::Host(_, (from, to)) if from < to => Does::Read { from, to, asked: false },
                Step::Refresh(shadow, at, len) => Does::Refresh {
                    shadow: Arc::as_ptr(shadow) as usize,
                    from: *at,
                    to: *at + *len,
                },
                Step::Run(_) => Does::Run,
                Step::Placed(p) => Does::Placed { dst: p.dst, src: p.src, len: p.len },
                Step::GpuWrite(..) | Step::Host(..) => continue,
            });
            steps.push((std::ptr::from_ref::<HostList>(list) as usize, i));
            if fills {
                dests.push(match step {
                    Step::Fill(to, _, _) => to.card_target(),
                    _ => None,
                });
            }
        }
    }
    (does, steps, dests)
}

/// With flights in the air: before which of `runs` the submission is cut so
/// that what reads or writes the bytes of a copy at its place in an earlier
/// list ([`BEHIND_PLACED`]) is done on the card in front of a submission of
/// its own, behind that copy.
pub(super) fn cut_for(runs: &[&HostList]) -> Option<usize> {
    if stage() == 0 || !relay_exact() || !placed_order() || runs.len() < 2 {
        return None;
    }
    // (Most submissions have none.)
    let first = runs.iter().position(|l| l.deferred().copies.iter().any(|s| matches!(s, Step::Placed(_))))?;
    if first + 1 == runs.len() && !partition_on() {
        return None;
    }
    let written = line().written.clone();
    blocked_by(&written, runs, false)?;
    let (does, steps) = does_of(&written, runs);
    let mut behind = None;
    if plan(&does, stage(), true, &mut behind) != Err(BEHIND_PLACED) {
        return None;
    }
    let (placed, reader) = behind?;
    let place = |i: usize| runs.iter().position(|l| std::ptr::from_ref::<HostList>(l) as usize == steps[i].0);
    let producer = place(placed)?;
    let reader = place(reader)?;
    if !partition_on() {
        let cut = producer + 1;
        return (reader >= cut).then_some(cut);
    }
    // Earlier independent lists need not be held up by a later list's CPU
    // reads. Preflight only the prefix; submission still runs the complete
    // coherence planner against current flight state, including copied_read.
    let prefix_safe = if producer == reader && producer > 0 {
        let prefix = &runs[..producer];
        let (earlier, _) = does_of(&written, prefix);
        let copies = copies(&line());
        !copied_read(&copies, prefix) && (blocked_by(&written, prefix, false).is_none()
            || plan(&earlier, stage(), true, &mut None).is_ok())
    } else { false };
    let cut = partition_boundary(producer, reader, runs.len(), prefix_safe);
    PARTITIONS[match (producer == reader, cut.is_some()) {
        (false, true) => 0,
        (true, true) => 1,
        _ => 2,
    }].fetch_add(1, Ordering::Relaxed);
    cut
}

fn islands_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_CARD_STEPS_ISLANDS"))
}
static ISLANDS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

// For a fixed flight snapshot, readiness of an ordered prefix is monotone:
// adding steps cannot remove any CPU read, write or alias hazard. Find the
// largest prefix requiring no wait, without repeatedly planning all prefixes.
fn ready_prefix(n: usize, mut ready: impl FnMut(usize) -> bool) -> usize {
    let (mut lo, mut hi) = (0, n);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if ready(mid) { lo = mid; } else { hi = mid - 1; }
    }
    lo
}

/// A hard CPU/alias dependency in a later recording must not prevent an
/// independent earlier island from reaching the GPU. Only partition when
/// the ordinary prelude cannot already resolve the entire batch. Keep the
/// original per-list ordering and re-run the normal coherence checks after
/// every actual split. The caller bounds additional splits per original batch.
pub(super) fn island_cut(runs: &[&HostList]) -> Option<usize> {
    if !islands_on() || stage() == 0 || !relay_exact() || !(2..=64).contains(&runs.len()) { return None; }
    let (written, copies) = {
        let l = line();
        if l.written.is_empty() { return None; }
        (l.written.clone(), copies(&l))
    };
    let alias = copied_read(&copies, runs);
    if !alias && blocked_by(&written, runs, false).is_none() { return None; }
    ISLANDS[0].fetch_add(1, Ordering::Relaxed);
    let ready = ready_prefix(runs.len() - 1, |n| {
        let prefix = &runs[..n];
        blocked_by(&written, prefix, false).is_none() && !copied_read(&copies, prefix)
    });
    if ready == 0 { return None; }
    if !alias {
        let (does, _) = does_of(&written, runs);
        match plan(&does, stage(), placed_order(), &mut None) {
            // The existing prelude handles this case; don't break its
            // coalescing. Placed hazards belong to the older partitioner
            // or the new snapshot resolver, not this fallback.
            Ok(_) => return None,
            Err(reason) if reason == BEHIND_PLACED => return None,
            Err(_) => {}
        }
    }
    ISLANDS[1].fetch_add(1, Ordering::Relaxed);
    Some(ready)
}

pub(super) fn island_applied(lists: usize) {
    ISLANDS[2].fetch_add(1, Ordering::Relaxed);
    ISLANDS[3].fetch_add(lists as u64, Ordering::Relaxed);
}

pub(super) fn partition_applied() {
    if partition_on() { PARTITIONS[3].fetch_add(1, Ordering::Relaxed); }
}

/// Whether every page of `[from, to)` can be read (through the kernel:
/// asking Windows walks the page tables, milliseconds in the title's heap).
/// `known`: pages that could be, of the same submission: its fills' places
/// lie eight to a page, and each was read whole to find out.
fn mapped(from: usize, to: usize, known: &mut HashMap<usize, ()>) -> bool {
    const PAGE: usize = 4096;
    (from / PAGE..to.div_ceil(PAGE)).all(|page| {
        known.contains_key(&page) || {
            let there = read_into((page * PAGE).max(from) as *const u8, &mut [0]);
            if there {
                known.insert(page, ());
            }
            there
        }
    })
}

/// A table by addresses and numbers of ours.
type HashMap<K, V> = std::collections::HashMap<K, V, std::hash::BuildHasherDefault<AddressHash>>;


/// A step done on the card.
struct Op {
    from: (Arc<Shadow>, usize),
    len: usize,
    /// Its place in the buffer between.
    at: u64,
    level: u32,
    to: To,
}

enum To {
    /// A host copy, and the title address.
    Copy(Arc<Shadow>, usize),
    /// A descriptor slot (title heap, slot).
    Slot(PrivateConstant),
    /// A buffer's beginning.
    Buffer(ID3D12Resource),
}

// Stage 34: retain the immutable GPU version already captured by an
// admitted copy. The normal dependency planner and all of its owner,
// mapping, alias and CPU-visibility checks run *before* this pass. No
// command moves between dependency levels and all destination writes stay.
fn stage34_versions_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE34_BUFFER_VERSIONS"))
}

#[derive(Default)]
struct VersionStats {
    plans: u64,
    copies: u64,
    fills: u64,
    forwarded_copies: u64,
    forwarded_slots: u64,
    bytes: u64,
    places_removed: u64,
}
static VERSION_STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
impl VersionStats {
    fn publish(&self) {
        for (counter, value) in VERSION_STATS.iter().zip([
            self.plans, self.copies, self.fills, self.forwarded_copies,
            self.forwarded_slots, self.bytes, self.places_removed,
        ]) { counter.fetch_add(value, Ordering::Relaxed); }
    }
}

fn version_range(shadow: &Shadow, start: usize, len: usize) -> Option<version::Range> {
    version::Range::new(shadow.id(), shadow.buffer.as_raw() as usize, start, len)
}

// Op::at is still a place index here. Forwarding is confined to already
// planned copies and private constant slots, never arbitrary CPU fills or
// a native list's placed copy. Retain logical Op::from for refreshes and
// statistics. read_from owns each surviving snapshot through recording;
// the original op owners are held by the normal refresh/landing machinery.
fn stage34_versions(ops: &mut [Op], places: &mut Vec<Place>,
    read_from: &mut Vec<Arc<Shadow>>) -> (Vec<u64>, VersionStats) {
    let mut stats = VersionStats { plans: 1, ..Default::default() };
    stats.copies = ops.iter().filter(|o| matches!(o.to, To::Copy(..))).count() as u64;
    stats.fills = ops.len() as u64 - stats.copies;
    // The overwhelming majority of plans have no explicit copy. Avoid
    // allocating or scanning a ledger for those plans.
    if stats.copies == 0 { return (Vec::new(), stats); }
    let mut ledger = version::Ledger::default();
    let mut offsets = vec![0u64; ops.len()];
    for (i, op) in ops.iter_mut().enumerate() {
        let slot = matches!(op.to, To::Slot(..));
        let copy = matches!(op.to, To::Copy(..));
        let mut source = version::Snapshot { place: op.at as usize, offset: 0,
            capacity: places[op.at as usize].len };
        if (slot || copy) && op.from.0.forward_source_ok()
            && let Some(range) = version_range(&op.from.0, op.from.1, op.len)
            && let Some(snapshot) = ledger.read(range, op.level, slot)
        {
            source = snapshot;
            op.at = source.place as u64;
            offsets[i] = source.offset as u64;
            if slot { stats.forwarded_slots += 1; } else { stats.forwarded_copies += 1; }
            stats.bytes += op.len as u64;
        }
        match &op.to {
            To::Copy(dest, at) => {
                let Some(range) = version_range(dest, *at, op.len) else { ledger.clear(); continue; };
                let proven = op.from.0.forward_source_ok() && dest.forward_source_ok();
                // Even a refused producer invalidates overlapping proofs.
                ledger.write(range, proven.then_some(source), op.level);
            }
            To::Buffer(_) => ledger.clear(), // unknown alias of this write
            To::Slot(..) => {}
        }
    }
    if stats.forwarded_slots + stats.forwarded_copies == 0 { return (Vec::new(), stats); }
    let mut used = vec![false; places.len()];
    for op in ops.iter() { used[op.at as usize] = true; }
    let mut remap = vec![0usize; places.len()];
    let old_len = places.len();
    let mut next = 0;
    for (i, (&keep, old)) in used.iter().zip(remap.iter_mut()).enumerate() {
        if keep {
            *old = next;
            places.swap(next, i);
            read_from.swap(next, i);
            next += 1;
        }
    }
    places.truncate(next);
    read_from.truncate(next);
    for op in ops.iter_mut() { op.at = remap[op.at as usize] as u64; }
    stats.places_removed = (old_len - next) as u64;
    (offsets, stats)
}

/// Adjacent copies can be fused only within one dependency level and one
/// direction. Exact contiguity on both sides is required; never bridge gaps.
fn stage27_join_offsets(a: (u64,u64,u64), b: (u64,u64,u64)) -> Option<u64> {
    let (src, dst, len) = a;
    let (next_src, next_dst, next_len) = b;
    if len == 0 || next_len == 0 || src.checked_add(len)? != next_src || dst.checked_add(len)? != next_dst {
        return None;
    }
    let merged = len.checked_add(next_len)?;
    src.checked_add(merged)?;
    dst.checked_add(merged)?;
    Some(merged)
}

static STAGE27_NATIVE_COPIES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
fn stage27_copy_coalesce() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE27_COPY_COALESCE"))
}

/// Retains order, resource identities, offsets, and the original barriers.
/// The fixed scratch buffer is distinct from the per-range resource as in
/// the original recorder. Neither copies across levels nor gather dispatches
/// are combined. `record` still owns all resource-state transitions.
fn stage27_native_ranges<'a>(
    ranges: &[(&'a ID3D12Resource, u64, u64, u64)],
    scratch: &ID3D12Resource,
    mut emit: impl FnMut(&'a ID3D12Resource, u64, u64, u64),
) {
    if !stage27_copy_coalesce() {
        for &(buffer, offset, at, len) in ranges { emit(buffer, offset, at, len); }
        return;
    }
    let mut pending: Option<(&'a ID3D12Resource,u64,u64,u64)> = None;
    let mut emitted = 0u64;
    let mut joined_bytes = 0u64;
    for &(buffer, offset, at, len) in ranges {
        if let Some((prev, src, dst, size)) = pending {
            if prev.as_raw() == buffer.as_raw() && buffer.as_raw() != scratch.as_raw() {
                if let Some(merged) = stage27_join_offsets((src,dst,size),(offset,at,len)) {
                    pending = Some((prev,src,dst,merged));
                    joined_bytes += len;
                    continue;
                }
            }
            emit(prev,src,dst,size);
            emitted += 1;
        }
        pending = Some((buffer,offset,at,len));
    }
    if let Some((buffer,offset,at,len)) = pending { emit(buffer,offset,at,len); emitted += 1; }
    STAGE27_NATIVE_COPIES[0].fetch_add(ranges.len() as u64, Ordering::Relaxed);
    STAGE27_NATIVE_COPIES[1].fetch_add(emitted, Ordering::Relaxed);
    STAGE27_NATIVE_COPIES[2].fetch_add(joined_bytes, Ordering::Relaxed);
}

#[cfg(test)]
#[test]
fn stage27_join_requires_exact_contiguity_and_checked_bounds() {
    assert_eq!(stage27_join_offsets((10,20,4),(14,24,8)), Some(12));
    assert_eq!(stage27_join_offsets((10,20,4),(14,25,8)), None);
    assert_eq!(stage27_join_offsets((10,20,4),(13,24,8)), None);
    assert_eq!(stage27_join_offsets((10,20,0),(10,20,8)), None);
    assert_eq!(stage27_join_offsets((10,20,4),(14,24,0)), None);
    assert_eq!(stage27_join_offsets((u64::MAX-4,20,4),(u64::MAX,24,1)), None);
}

/// Records a level of what [`stage`] describes into `list` (open): `reads`
/// are copied into `between` (source, offset in it, offset in `between`,
/// bytes), then `writes` out of it (destination, offset in it, offset in
/// `between`, bytes). `between` is left readable as constants (and must be
/// so, unless this is the `first` level), the others in the common state,
/// as the submission's lists expect them.
fn record(
    first: bool,
    list: &ID3D12GraphicsCommandList,
    between: &ID3D12Resource,
    reads: &[(&ID3D12Resource, u64, u64, u64)],
    writes: &[(&ID3D12Resource, u64, u64, u64)],
) {
    let common = D3D12_RESOURCE_STATE_COMMON;
    let (source, dest) = (D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST);
    let mut sources: Vec<&ID3D12Resource> = Vec::new();
    let mut dests: Vec<&ID3D12Resource> = Vec::new();
    for (all, list) in [(reads, &mut sources), (writes, &mut dests)] {
        for &(buffer, ..) in all {
            if !list.iter().any(|b| b.as_raw() == buffer.as_raw()) {
                list.push(buffer);
            }
        }
    }
    let both = |b: &ID3D12Resource| dests.iter().any(|d| d.as_raw() == b.as_raw());
    let constants = source | D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER;
    // A forwarded version may leave a later level with writes but no
    // reads. The immutable between buffer is already in COPY_SOURCE |
    // VERTEX_AND_CONSTANT_BUFFER state from the preceding read level.
    if !first && reads.is_empty() && writes.is_empty() { return; }
    let mut barriers = if !first && reads.is_empty() { Vec::new() }
        else { vec![transition(between, dest, constants)] };
    barriers.extend(sources.iter().map(|b| transition(b, source, if both(b) { dest } else { common })));
    let done: Vec<D3D12_RESOURCE_BARRIER> = dests.iter().map(|b| transition(b, dest, common)).collect();
    // SAFETY: an open list; live buffers, and the callers' ranges lie in
    // them. The buffers start in the common state (the list is the first of
    // its call) and are promoted by their first use.
    unsafe {
        if first {
            // What earlier lists' shaders wrote, first.
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                        pResource: std::mem::ManuallyDrop::new(None),
                    }),
                },
            }]);
        } else if !reads.is_empty() {
            list.ResourceBarrier(&[transition(between, constants, dest)]);
        }
        stage27_native_ranges(reads, between, |buffer, offset, at, len| {
            list.CopyBufferRegion(between, at, buffer, offset, len);
        });
        if !barriers.is_empty() { list.ResourceBarrier(&barriers); }
        stage27_native_ranges(writes, between, |buffer, offset, at, len| {
            list.CopyBufferRegion(buffer, offset, between, at, len);
        });
        if !done.is_empty() {
            list.ResourceBarrier(&done);
        }
    }
}

// A gather dispatch per source buffer, one group per contiguous read.
// Only the read-only single-level case is taken here; the old recorder
// remains the fallback for byte-misaligned spans, writes and dependencies.
const GATHER: &str = r#"
#define RS "RootConstants(num32BitConstants=1, b0), SRV(t0), SRV(t1), UAV(u0)"
cbuffer Start : register(b0) { uint first; };
ByteAddressBuffer source : register(t0);
ByteAddressBuffer jobs : register(t1);
RWByteAddressBuffer result : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint3 thread : SV_GroupThreadID) {
    uint4 job = jobs.Load4((first + group.x) * 16u);
    for (uint offset = thread.x * 4u; offset < job.z; offset += 256u) {
        result.Store(job.y + offset, source.Load(job.x + offset));
    }
}
"#;
const GATHER_JOBS: usize = 4096;
static GATHER_STATS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

fn gather_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_CARD_STEPS_GATHER"))
}

struct GatherPass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

fn gather_pass(host: &Host) -> Option<&'static GatherPass> {
    static PASS: OnceLock<Option<GatherPass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let code = compile(GATHER, windows::core::s!("main"), windows::core::s!("cs_5_1")).ok()?;
        // SAFETY: compiled shader and embedded root signature live through creation.
        unsafe {
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).ok()?;
            let pso: ID3D12PipelineState = host.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            }).ok()?;
            name(&pso, || "victory: gather constant buffer reads".into());
            Some(GatherPass { root, pso })
        }
    }).as_ref()
}

/// Dword-aligned jobs only; independently check destination disjointness.
fn gather_ranges(reads: &[(u64, u64, u64)], capacity: u64) -> bool {
    if !(16..=GATHER_JOBS).contains(&reads.len()) { return false; }
    let mut dests = Vec::with_capacity(reads.len());
    let mut bytes = 0u64;
    for &(src, dst, len) in reads {
        if len == 0 || len > 16 << 10 || (src | dst | len) & 3 != 0
            || src.checked_add(len).is_none_or(|end| end > u64::from(u32::MAX))
            || dst.checked_add(len).is_none_or(|end| end > capacity.min(u64::from(u32::MAX))) {
            return false;
        }
        bytes += len;
        dests.push((dst, dst + len));
    }
    if bytes > 2 << 20 { return false; }
    dests.sort_unstable();
    dests.windows(2).all(|pair| pair[0].1 <= pair[1].0)
}

/// Record the same bytes as `record(true, ..., reads, &[])`. No commands
/// are recorded until all eligibility, allocation and compilation checks
/// have succeeded. Only DEFAULT heap source buffers are used by this path.
fn mixed_gather() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_CARD_STEPS_GATHER_MIXED"))
}

fn record_gather(host: &Host, own: &mut Own, reads: &[(&ID3D12Resource, u64, u64, u64)]) -> bool {
    record_gather_with(host, own, reads, mixed_gather())
}

fn record_gather_with(host: &Host, own: &mut Own, reads: &[(&ID3D12Resource, u64, u64, u64)], mixed: bool) -> bool {
    GATHER_STATS[0].fetch_add(1, Ordering::Relaxed);
    if !(16..=GATHER_JOBS).contains(&reads.len()) { return false; }
    if !mixed && !gather_ranges(&reads.iter().map(|&(_, a, b, n)| (a, b, n)).collect::<Vec<_>>(), own.capacity) {
        return false;
    }
    // The two recorders can run in either order only for independent
    // destinations. In particular, an unaligned fallback must not share
    // a dword with a gathered range.
    if mixed {
        let mut spans = Vec::with_capacity(reads.len());
        for &(_, _, dst, len) in reads {
            let Some(end) = dst.checked_add(len) else { return false; };
            if len == 0 || end > own.capacity { return false; }
            spans.push((dst, end));
        }
        spans.sort_unstable();
        if spans.windows(2).any(|w| w[0].1 > w[1].0) { return false; }
    }
    let mut groups: std::collections::BTreeMap<usize, (&ID3D12Resource, Vec<[u32; 4]>)> = std::collections::BTreeMap::new();
    for &(source, src, dst, len) in reads {
        if source.as_raw() == own.between.as_raw() { return false; }
        if mixed && (len > 16 << 10 || (src | dst | len) & 3 != 0
            || src.checked_add(len).is_none_or(|e| e > u64::from(u32::MAX))) { continue; }
        groups.entry(source.as_raw() as usize).or_insert_with(|| (source, Vec::new())).1
            .push([src as u32, dst as u32, len as u32, 0]);
    }
    // Avoid exchanging copies for a similar number of dispatches.
    if !mixed && groups.len() * 4 > reads.len() { return false; }
    let valid_group = |source: &ID3D12Resource, jobs: &Vec<[u32; 4]>| {
        let mut props = D3D12_HEAP_PROPERTIES::default();
        // SAFETY: plain queries on live buffers. Upload heaps cannot take
        // the explicit source state transitions below.
        let valid = unsafe {
            let desc = source.GetDesc();
            source.GetHeapProperties(Some(&raw mut props), None).is_ok()
                && props.Type == D3D12_HEAP_TYPE_DEFAULT
                && desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER
                && desc.Flags.0 & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE.0 == 0
                && jobs.iter().all(|j| u64::from(j[0]) + u64::from(j[2]) <= desc.Width)
        };
        valid
    };
    if mixed {
        groups.retain(|_, (source, jobs)| jobs.len() >= 8 && valid_group(source, jobs));
    } else if groups.values().any(|(source, jobs)| !valid_group(source, jobs)) { return false; }
    let gathered_count: usize = groups.values().map(|(_, jobs)| jobs.len()).sum();
    let gathered_bytes: u64 = groups.values().flat_map(|(_, jobs)| jobs).map(|j| u64::from(j[2])).sum();
    if gathered_count < 16 || (mixed && gathered_bytes > 2 << 20) || groups.len() * 4 > gathered_count { return false; }
    // Identify the exact ranges chosen for gather; the original command
    // sequence is retained for every other range. Destination offsets are
    // unique by the non-overlap check above.
    let fallback: Vec<_> = if mixed {
        let chosen: std::collections::BTreeSet<u64> = groups.values().flat_map(|(_, jobs)| jobs).map(|j| u64::from(j[1])).collect();
        reads.iter().copied().filter(|r| !chosen.contains(&r.2)).collect()
    } else { Vec::new() };
    let Some(pass) = gather_pass(host) else { return false; };
    // Job memory belongs to the same landed/reused list as the scratch
    // buffer. It is written once, before submission, not while in flight.
    if own.gather.is_none() {
        let Some((buffer, ptr)) = host.upload_buffer((GATHER_JOBS * 16) as u64) else { return false; };
        name(&buffer, || "constant buffer gather jobs".into());
        own.gather = Some((buffer, ptr as usize));
    }
    let (jobs_buffer, ptr) = own.gather.as_ref().unwrap();
    let list = &own.list.list;
    let common = D3D12_RESOURCE_STATE_COMMON;
    let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    let constants = D3D12_RESOURCE_STATE_COPY_SOURCE | D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER;
    let mut before = vec![transition(&own.between, common, uav)];
    let mut after = vec![transition(&own.between, uav, constants)];
    for (source, _) in groups.values() {
        before.push(transition(source, common, read));
        after.push(transition(source, read, common));
    }
    // SAFETY: all ranges were checked, destinations do not overlap, the
    // buffer is not shared with another recording, and source copies are
    // held by the existing deferred refresh steps. This is the first and
    // only dependency level, as in the original recorder's `first` case.
    unsafe {
        list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
            },
        }]);
        list.ResourceBarrier(&before);
        list.SetComputeRootSignature(&pass.root);
        list.SetPipelineState(&pass.pso);
        list.SetComputeRootShaderResourceView(2, jobs_buffer.GetGPUVirtualAddress());
        list.SetComputeRootUnorderedAccessView(3, own.between.GetGPUVirtualAddress());
        let mut first = 0u32;
        for (source, jobs) in groups.values() {
            std::ptr::copy_nonoverlapping(jobs.as_ptr(), (*ptr as *mut [u32; 4]).add(first as usize), jobs.len());
            list.SetComputeRoot32BitConstants(0, 1, (&first as *const u32).cast(), 0);
            list.SetComputeRootShaderResourceView(1, source.GetGPUVirtualAddress());
            list.Dispatch(jobs.len() as u32, 1, 1);
            first += jobs.len() as u32;
        }
        list.ResourceBarrier(&after);
    }
    if !fallback.is_empty() {
        // Gather left scratch readable as constants and all source
        // resources in COMMON. `record(false)` transitions scratch to
        // COPY_DEST and back, then handles the remaining sources normally.
        record(false, list, &own.between, &fallback, &[]);
    }
    GATHER_STATS[1].fetch_add(1, Ordering::Relaxed);
    GATHER_STATS[2].fetch_add(gathered_count as u64, Ordering::Relaxed);
    GATHER_STATS[3].fetch_add(groups.len() as u64, Ordering::Relaxed);
    GATHER_STATS[4].fetch_add(gathered_bytes, Ordering::Relaxed);
    true
}

/// The list in front of a submission's, and its buffer ([`BETWEEN`] bytes).
struct Own {
    list: HostList,
    between: ID3D12Resource,
    capacity: u64,
    gather: Option<(ID3D12Resource, usize)>,
}

// SAFETY: D3D12 objects are free-threaded, and the list is touched by one
// thread at a time (the submitting one until it is sent, then the one that
// lands it, then nobody until it is taken out of `POOL`).
unsafe impl Send for Own {}

/// Those that have landed: closed, their steps dropped.
static POOL: Mutex<Vec<Own>> = Mutex::new(Vec::new());
// Cumulative allocations and cache hits; interval metrics are separate.
static BETWEEN_MADE: AtomicU64 = AtomicU64::new(0);
static BETWEEN_HITS: AtomicU64 = AtomicU64::new(0);
static BETWEEN_ALLOCATED: AtomicU64 = AtomicU64::new(0);
static BETWEEN_RELEASED: AtomicU64 = AtomicU64::new(0);
static BETWEEN_REQUIRED: AtomicU64 = AtomicU64::new(0);
static BETWEEN_CAPACITY: AtomicU64 = AtomicU64::new(0);
static BETWEEN_COPIED: AtomicU64 = AtomicU64::new(0);
static BETWEEN_COMPACT: AtomicU64 = AtomicU64::new(0);

/// Landed lists are already eligible for reuse. Release only these cache
/// references, not active flights or resources kept by descriptor slots.
/// Retain two warm entries and at most 8 MiB of idle scratch under pressure.
/// With slot holds disabled, keep the existing cache lifetime instead.
pub(super) fn trim_idle() {
    if !sized_between() || !crate::residency::trim_speculative()
        || std::env::var_os("VICTORY_SLOT_HOLDS").is_some_and(|v| v == "0") { return; }
    let mut removed = Vec::new();
    {
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        let mut bytes: u64 = pool.iter().map(|o| o.capacity).sum();
        while pool.len() > 2 && bytes > 8 << 20 && removed.len() < 8 {
            let i = pool.iter().enumerate().max_by_key(|(_, o)| o.capacity).unwrap().0;
            let own = pool.swap_remove(i);
            bytes -= own.capacity;
            BETWEEN_RELEASED.fetch_add(own.capacity, Ordering::Relaxed);
            removed.push(own);
        }
    }
    drop(removed);
}

/// Since the last frame-rate line: fills and copies done on the card, their
/// bytes, submissions that waited instead, refused by a check, and fills that read where a
/// copy at its place ahead of them takes its bytes from ([`read_behind_placed`]).
static DONE: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// Since the last frame-rate line: copies into the buffer between (the spans
/// of [`lay_out`]).
static READS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether the copies and barriers of the list of steps done on the card are
/// recorded on a thread of ours (`victory-card-steps`) while the submitting
/// thread goes on with the submission (`VICTORY_CARD_STEPS_ASIDE=1`; off by
/// default: unset or `0`, they are recorded on the submitting thread, and the
/// list closed there at once, as before).
///
/// Why: that list holds some 2,000-3,000 commands a submission (a copy into
/// the buffer between for each span read, one out of it for each copy, their
/// barriers). Measured by the pull request's author with them recorded aside
/// and the list closed there too (8 cores, an 8 GB card): the steps on the
/// card 5.2 -> 3.3 ms at the median, the submitting thread 4.5 ms shorter at
/// the median and 10.5 ms at the 99th percentile. Here the list is closed on
/// the submitting thread, after the wait (below); not measured yet.
///
/// The rule between the two threads:
/// - The helper is handed its own references to the list's command list and
///   to the buffers ([`Record`]); it never touches the [`HostList`] itself
///   (its steps, its close).
/// - From then until [`Taken::command_list`] has waited for the helper, the
///   submitting thread does not touch the command list: no recording, no
///   close, no reset, not even a query of its interface (`cast`). It may read
///   the list's steps meanwhile (they were all made before the hand-over, and
///   the helper does not read them).
/// - The helper lets go of its references before it says it is done; the
///   submitting thread then closes the list with [`HostList::close`] (its end
///   stamp and every other close step, as before) and only then takes its
///   command list to send.
/// - A panic on the helper is never a wait without end: its guard ([`Told`])
///   says so as it goes, and the submitting thread stops the run there
///   ([`fail`]), a crash with the reason.
/// - The list goes back to [`POOL`] only once waited for and closed
///   ([`Taken::landed`]); one let go before that waits for the helper first
///   ([`AsideRecording`]'s drop).
pub(super) fn aside() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_CARD_STEPS_ASIDE"))
}

/// One level of the list of steps done on the card as [`record`] takes it,
/// the buffers held: the copies into the buffer between, then those out of it.
type Level = (Vec<(ID3D12Resource, u64, u64, u64)>, Vec<(ID3D12Resource, u64, u64, u64)>);

/// What the helper records ([`aside`]): every level, in order, into `list`
/// (open), with `between`. Its own references to the list's command list and
/// to the buffers: not the [`HostList`].
struct Record {
    list: ID3D12GraphicsCommandList,
    between: ID3D12Resource,
    levels: Vec<Level>,
}

/// `copies` (one side of a level, as [`record`] takes it) with the buffers
/// held, for the helper ([`Level`]).
fn holding(copies: &[(&ID3D12Resource, u64, u64, u64)]) -> Vec<(ID3D12Resource, u64, u64, u64)> {
    copies.iter().map(|&(buffer, from, at, len)| (buffer.clone(), from, at, len)).collect()
}

impl Record {
    /// What the submitting thread would have recorded, level by level.
    fn run(&self) {
        for (level, (reads, writes)) in self.levels.iter().enumerate() {
            let reads: Vec<(&ID3D12Resource, u64, u64, u64)> = reads.iter().map(|(b, o, a, l)| (b, *o, *a, *l)).collect();
            let writes: Vec<(&ID3D12Resource, u64, u64, u64)> = writes.iter().map(|(b, o, a, l)| (b, *o, *a, *l)).collect();
            record(level == 0, &self.list, &self.between, &reads, &writes);
        }
    }
}

/// How the helper's recording ended: not yet (`None`), done, or not done (it
/// panicked, or was dropped without being run).
type Ended = Arc<(Mutex<Option<bool>>, std::sync::Condvar)>;

/// The submitting thread's side of a recording on the helper ([`record_aside`]).
struct AsideRecording(Ended);

impl AsideRecording {
    /// Until the helper has recorded every level and let go of its
    /// references. If it did not (it panicked), the run stops here ([`fail`]):
    /// a crash with the reason, never a wait without end.
    fn wait(&self) {
        let (ended, moved) = &*self.0;
        let mut ended = ended.lock().unwrap_or_else(|e| e.into_inner());
        while ended.is_none() {
            ended = moved.wait(ended).unwrap_or_else(|e| e.into_inner());
        }
        if *ended != Some(true) {
            fail(format_args!(
                "the list of steps done on the card was not recorded: its thread panicked (VICTORY_CARD_STEPS_ASIDE)"
            ));
        }
    }
}

impl Drop for AsideRecording {
    /// Let go of before it was waited for (its submission went first): the
    /// helper is waited for all the same, so that the list it records into is
    /// not let go of or used again under it.
    fn drop(&mut self) {
        self.wait();
    }
}

/// The helper's side of a recording ([`record_aside`]): says how it ended
/// when it goes. Gone before it was marked done (the recording panicked and
/// this went with the unwinding, or the work was dropped unrun), it says not
/// done, and [`AsideRecording::wait`] stops the run instead of waiting for good.
struct Told {
    ended: Ended,
    done: bool,
}

impl Drop for Told {
    fn drop(&mut self) {
        let (ended, moved) = &*self.ended;
        *ended.lock().unwrap_or_else(|e| e.into_inner()) = Some(self.done);
        moved.notify_all();
    }
}

/// Records `work` on the thread kept for it ([`aside`]); here if there is
/// none. Its references go before the submitting thread is told.
fn record_aside(work: Record) -> AsideRecording {
    type Job = (Record, Told);
    static THREAD: OnceLock<Option<Mutex<std::sync::mpsc::Sender<Job>>>> = OnceLock::new();
    let ended: Ended = Arc::new((Mutex::new(None), std::sync::Condvar::new()));
    let told = Told { ended: ended.clone(), done: false };
    let thread = THREAD.get_or_init(|| {
        let (send, jobs) = std::sync::mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("victory-card-steps".into())
            .spawn(move || {
                crate::cores::keep_helper_on_fast_cores("victory-card-steps");
                for (work, mut told) in jobs {
                    work.run();
                    drop(work);
                    told.done = true;
                    // Its drop tells the submission the recording ended (`Told`).
                    drop(told);
                }
            })
            .ok()
            .map(|_| Mutex::new(send))
    });
    let unsent = match thread {
        Some(send) => send.lock().unwrap_or_else(|e| e.into_inner()).send((work, told)).err().map(|e| e.0),
        None => Some((work, told)),
    };
    if let Some((work, mut told)) = unsent {
        work.run();
        drop(work);
        told.done = true;
    }
    AsideRecording(ended)
}

/// What [`Host::card_steps`] took off a submission: the list that does it,
/// for the submission to run first, and the steps the CPU leaves out (their
/// list by address, their place in it).
const PLACED_SOURCE: &str = "a copy at its place takes on the CPU a source flights write";

/// What a submission whose card steps meet a copy at its place that needs flights' bytes
/// ([`PLACED_SOURCE`], [`PLACED_READER`]) does (`VICTORY_PLACED_WAIT`):
/// - unset or `1`: the card still takes its steps, and the submission waits only until the flights
///   that may write that copy's source or destination have landed ([`wait_for_placed`]);
/// - `refuse`: the card's steps are refused, and the submission waits as without them (all its
///   reads of what flights write, which with many steps taken off the CPU is every flight);
/// - `0`: neither (the copy reads or is read stale; for comparing only).
///
/// Why: refusing had the submitting thread wait for flights 17.5 ms a frame on the street, against
/// 5.2 before (0.75-0.84 refusals a frame, each a wait for every flight); the steps the card would
/// have taken do not need the wait, only the copy's bytes do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum PlacedWait {
    Narrow,
    Refuse,
    Off,
}

fn parse_placed_wait(v: Option<&str>) -> PlacedWait {
    match v.map(str::trim) {
        Some("refuse") => PlacedWait::Refuse,
        Some("0") => PlacedWait::Off,
        _ => PlacedWait::Narrow,
    }
}

pub(super) fn placed_wait() -> PlacedWait {
    static SET: OnceLock<PlacedWait> = OnceLock::new();
    *SET.get_or_init(|| parse_placed_wait(std::env::var("VICTORY_PLACED_WAIT").ok().as_deref()))
}

/// Submissions that waited only for a copy at its place's flights since the last line, by why,
/// and the microseconds waited.
static PLACED_WAITS: std::sync::Mutex<Vec<(&'static str, u32)>> = std::sync::Mutex::new(Vec::new());
static PLACED_WAITED_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn count_placed_wait(why: &'static str) {
    let mut all = PLACED_WAITS.lock().unwrap_or_else(|e| e.into_inner());
    match all.iter_mut().find(|(w, _)| std::ptr::eq(*w, why)) {
        Some((_, n)) => *n += 1,
        None => all.push((why, 1)),
    }
}

// Membership is consulted at every deferred copy/fill, often thousands of
// times per list. A compact per-list bitset avoids hashing (list, step) on
// each query. Keep the original set for unusually large list indices.
type StepSet = std::collections::HashSet<(usize, usize), std::hash::BuildHasherDefault<AddressHash>>;
enum SelectedSteps {
    Hash(StepSet),
    Indexed(ByCopy<Vec<u64>>),
}
impl Default for SelectedSteps {
    fn default() -> Self { Self::Hash(StepSet::default()) }
}
pub(super) enum ListSelection<'a> {
    Hash(&'a StepSet, usize),
    Mask(&'a [u64]),
}
impl ListSelection<'_> {
    pub(super) fn takes(&self, i: usize) -> bool {
        match self {
            Self::Hash(set, list) => set.contains(&(*list, i)),
            Self::Mask(mask) => mask.get(i / 64).is_some_and(|w| w & (1u64 << (i % 64)) != 0),
        }
    }
}
impl SelectedSteps {
    fn new(steps: impl Iterator<Item = (usize, usize)> + Clone, indexed: bool) -> Self {
        // Limit the dense footprint to 128 KiB per list. This is merely a
        // representation choice; an outlier uses the exact original set.
        if !indexed || steps.clone().any(|(_, i)| i >= (1 << 20)) {
            return Self::Hash(steps.collect());
        }
        let mut lists: ByCopy<Vec<u64>> = ByCopy::default();
        for (list, i) in steps {
            let words = lists.entry(list).or_default();
            if words.len() <= i / 64 { words.resize(i / 64 + 1, 0); }
            words[i / 64] |= 1u64 << (i % 64);
        }
        Self::Indexed(lists)
    }
    fn for_list(&self, list: usize) -> ListSelection<'_> {
        match self {
            Self::Hash(set) => ListSelection::Hash(set, list),
            Self::Indexed(lists) => ListSelection::Mask(lists.get(&list).map_or(&[], Vec::as_slice)),
        }
    }
}
fn stage41_step_mask() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE41_STEP_MASK"))
}
#[cfg(test)]
#[test]
fn stage41_selected_step_mask_matches_hash() {
    let chosen = [(1, 0), (1, 63), (1, 64), (1, 64), (1, 4097), (2, 8), (2, 129)];
    let dense = SelectedSteps::new(chosen.into_iter(), true);
    let hash = SelectedSteps::new(chosen.into_iter(), false);
    for list in 0..4 {
        for i in 0..4100 { assert_eq!(dense.for_list(list).takes(i), hash.for_list(list).takes(i)); }
    }
    let huge = SelectedSteps::new([(1, 1 << 20)].into_iter(), true);
    assert!(matches!(&huge, SelectedSteps::Hash(_)));
    assert!(huge.for_list(1).takes(1 << 20));
}

pub(super) struct Taken {
    aside: Mutex<Option<AsideRecording>>,
    // A scratch-only dependency island needs no extra GPU list.
    own: Option<Own>,
    scratch: HashMap<(usize, usize), (usize, usize)>,
    scratch_producers: std::collections::HashSet<(usize, usize)>,
    steps: SelectedSteps,
    copied: Vec<(Arc<Shadow>, usize, usize)>,
    /// The slots it fills, if they are written later ([`Host::card_steps`]).
    slots: Option<Slots>,
    /// What the submission still waits for before it is prepared ([`wait_for_placed`]): the
    /// source and destination of copies at their place that need flights' bytes.
    placed_wait: Vec<(usize, usize)>,
}

impl Taken {
    /// See [`Taken::placed_wait`]'s field.
    pub(super) fn placed_wait(&self) -> &[(usize, usize)] {
        &self.placed_wait
    }
}

/// The descriptor slots a submission's steps on the card fill: each is
/// made a view of the bytes the list copies into the buffer between
/// ([`Own`]) for them (heap, index, address, bytes).
pub(super) struct Slots {
    ops: Vec<(PrivateConstant, u64, u32)>,
    between: ID3D12Resource,
    parts: usize,
}

// SAFETY: D3D12 objects are free-threaded; the slots are written by one
// thread, once.
unsafe impl Send for Slots {}

impl Slots {
    /// By the sender ([`crate::host::off_line`], from Biskwit/VIctory-reloaded
    /// 821867c), on the threads of the heaps' records, which it has just
    /// waited for, not on those the line's thread puts title bytes under
    /// flights' writes with: those were 1.4 ms a frame longer beside the
    /// sender's slots (split-now-off-1..3). (11,000 slots a frame in a
    /// street, two descriptors each: on several threads, a slot always on
    /// the same one, in the steps' order.)
    pub(super) fn write(self) {
        let Slots { ops, between, parts } = self;
        crate::land::each_view(true, parts, &|part| {
            if batch_slots() {
                let batch: Vec<_> = ops.iter().copied()
                    .filter(|(slot, _, _)| slot.index as usize / 4 % parts == part).collect();
                // Same order for every slot; reuse the existing batched
                // descriptor path, including its resource retirement.
                crate::descriptor::constant_slots(&between, &batch);
            } else {
                for &(slot, gpu, len) in &ops {
                    if slot.index as usize / 4 % parts == part {
                        crate::descriptor::constant_slot(slot, &between, gpu, len);
                    }
                }
            }
        });
    }
}

impl Taken {
    pub(super) fn list(&self) -> Option<&HostList> {
        self.own.as_ref().map(|own| &own.list)
    }

    pub(super) fn scratch_source(&self, list: &HostList, i: usize) -> Option<(usize, usize)> {
        self.scratch.get(&(std::ptr::from_ref(list) as usize, i)).copied()
    }

    pub(super) fn note_snapshot_fill(&self) { SCRATCH_FORWARD[5].fetch_add(1, Ordering::Relaxed); }

    pub(super) fn capture_scratch(&self, list: &HostList, i: usize) -> bool {
        self.scratch_producers.contains(&(std::ptr::from_ref(list) as usize, i))
    }

    /// Whether the helper records the list ([`aside`]) and it was not waited
    /// for yet.
    pub(super) fn aside(&self) -> bool {
        self.aside.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    /// The list's command list, to send. Recorded by the helper ([`aside`]):
    /// waited for first, and the list closed here ([`HostList::close`], with
    /// its close steps), once; on this thread its command list is touched only
    /// from there on.
    pub(super) fn command_list(&self) -> Option<ID3D12CommandList> {
        self.join();
        self.own.as_ref()?.list.list.cast().ok()
    }

    /// With [`aside`], once: waits for the helper, then closes the list.
    fn join(&self) {
        let Some(aside) = self.aside.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        aside.wait();
        drop(aside);
        if let Some(own) = self.own.as_ref() { own.list.close(); }
    }

    /// The slots left for later, to write before the submission's lists go
    /// to the queue.
    pub(super) fn slots(&mut self) -> Option<Slots> {
        self.slots.take()
    }

    /// Whether step `i` of `list` is done by this.
    pub(super) fn takes(&self, list: &HostList, i: usize) -> bool {
        self.selection(list).takes(i)
    }

    pub(super) fn selection(&self, list: &HostList) -> ListSelection<'_> {
        self.steps.for_list(std::ptr::from_ref(list) as usize)
    }

    fn copied(&self) -> impl Iterator<Item = Writer> {
        self.copied.iter().map(|(shadow, from, to)| Writer {
            shadow: Some(shadow.clone()),
            from: *from,
            to: *to,
            copy: true,
        })
    }

    /// The submission has run and landed: the list and its buffer are free.
    pub(super) fn landed(self) {
        // Recorded by the helper ([`aside`]): waited for and closed before it
        // was sent ([`Taken::command_list`]), so nothing is left to do here;
        // were it not, it would be done now, before the list goes back to the
        // pool (which holds closed lists, not ones the helper records into).
        self.join();
        // The host copies its steps held go; its commands stay until the
        // next use resets it.
        if let Some(own) = self.own {
            drop(std::mem::take(&mut *own.list.deferred()));
            POOL.lock().unwrap_or_else(|e| e.into_inner()).push(own);
        }
    }
}

impl Host {
    /// With flights in the air: if what keeps `runs` from being prepared
    /// now is reads of title memory that can all be done on the card
    /// ([`stage`]), the list that does them. `None` if nothing is in the
    /// way or the old wait is due. Under the submission lock. With `later`
    /// the slots it fills are not written here but kept in it
    /// ([`Taken::slots`]).
    pub(super) fn card_steps(&self, runs: &[&HostList], later: bool) -> Option<Taken> {
        if stage() == 0 || !relay_exact() {
            return None;
        }
        let (written, copies) = {
            let line = line();
            if line.written.is_empty() {
                return None;
            }
            (line.written.clone(), copies(&line))
        };
        blocked_by(&written, runs, false)?;
        let taken = if copied_read(&copies, runs) {
            Err("a copy done on the card is read through another host copy")
        } else {
            self.take_steps(&written, runs, later)
        };
        match taken {
            Ok(taken) => taken,
            Err(why) => {
                DONE[3].fetch_add(1, Ordering::Relaxed);
                count_refusal(why);
                #[cfg(feature = "diagnostics")]
                refused(why);
                let _ = why;
                None
            }
        }
    }

    fn take_steps(&self, written: &[(usize, usize)], runs: &[&HostList], later: bool) -> Result<Option<Taken>, &'static str> {
        let mut spent = crate::timeline::span("steps on the card: chosen");
        let (mut does, steps, mut dests) = does_and_fills(written, runs, true);
        // What the submission would wait for without the card's steps, refused here: taking
        // them skips that wait (`late_blocked`), so a copy at its place must not need it. Its
        // source written by flights: through upload memory, the bytes put there are stale
        // (PLACED_SOURCE); and any step behind it on the CPU that reads its destination reads
        // what was there before (PLACED_READER), since title memory there is not written while
        // flights may write the source.
        // With `VICTORY_PLACED_WAIT` unset the card still takes its steps and the submission waits
        // only for the flights of those copies ([`PlacedWait`]).
        let mode = placed_wait();
        let mut placed_wait: Vec<(usize, usize)> = Vec::new();
        let mut why_wait: Option<&'static str> = None;
        if mode != PlacedWait::Off {
            for list in runs {
                for step in &list.deferred().copies {
                    if let Step::Placed(p) = step
                        && matches!(p.waits(written), super::place::Waits::Yes)
                    {
                        if mode == PlacedWait::Refuse {
                            return Err(PLACED_SOURCE);
                        }
                        placed_wait.push((p.src, p.src + p.len));
                        placed_wait.push((p.dst, p.dst + p.len));
                        why_wait = Some(PLACED_SOURCE);
                    }
                }
            }
        }
        let by_source = placed_reads() && read_behind_placed(&mut does, written) > 0;
        if by_source && let Some(reason) = placed_read_on_cpu(&does, written) {
            return Err(reason);
        }
        let mut forwarded = Vec::new();
        let mut scratch = HashMap::default();
        let mut scratch_producers = std::collections::HashSet::new();
        if scratch_forward_on() && !by_source && does.iter().any(|d| matches!(d, Does::Placed { .. })) {
            SCRATCH_FORWARD[0].fetch_add(1, Ordering::Relaxed);
            for redirect in scratch_redirects(&mut does, &steps, &dests, written, runs) {
                scratch.insert(redirect.fill, (redirect.producer.1, redirect.offset));
                scratch_producers.insert(redirect.producer);
            }
            SCRATCH_FORWARD[1].fetch_add(scratch.len() as u64, Ordering::Relaxed);
        }
        let chosen = match plan(&does, stage(), placed_order() || by_source || !scratch.is_empty(), &mut None) {
            Err(BEHIND_PLACED) if forward_on() && !by_source => {
                FORWARD[0].fetch_add(1, Ordering::Relaxed);
                forwarded = forward_placed_fills(&mut does, &steps, &dests, written, runs);
                if forwarded.is_empty() { return Err(BEHIND_PLACED); }
                FORWARD[1].fetch_add(forwarded.len() as u64, Ordering::Relaxed);
                if let Some(reason) = placed_read_on_cpu(&does, written) { return Err(reason); }
                plan(&does, stage(), true, &mut None)?
            }
            other => other?,
        };
        if !scratch.is_empty() {
            // The old wait is still necessary if any unresolved reader of
            // an in-flight placed destination remains. Also do not allow
            // a rewritten fill to hide a hazard from the original plan.
            if let Some(reason) = placed_read_on_cpu(&does, written) { return Err(reason); }
        }
        if chosen.is_empty() {
            if scratch.is_empty() { return Ok(None); }
            SCRATCH_FORWARD[2].fetch_add(1, Ordering::Relaxed);
            SCRATCH_FORWARD[3].fetch_add(scratch.len() as u64, Ordering::Relaxed);
            SCRATCH_FORWARD[4].fetch_add(1, Ordering::Relaxed);
            spent.end();
            return Ok(Some(Taken { aside: Mutex::new(None), own: None, steps: Default::default(), copied: Vec::new(), slots: None,
                scratch, scratch_producers, placed_wait }));
        }
        if let Some(why) = why_wait {
            count_placed_wait(why);
        }
        spent.next("steps on the card: what holds their bytes");
        let mut writers = {
            let line = line();
            let mut all = writers(&line.line);
            all.extend(line.landing.iter().map(|w| Writer {
                shadow: w.shadow.clone(),
                ..*w
            }));
            all
        };
        let mut owner_index = graph_on().then(|| OwnerIndex::new(&writers));
        let mut ops: Vec<Op> = Vec::with_capacity(chosen.len());
        // The places read (host copy, address, bytes, level), by their number
        // in `read_at`: where in the buffer between their bytes are is laid
        // out once all are known ([`lay_out`]), and `Op::at` holds the number
        // until then.
        let mut places: HashMap<(usize, usize, usize, u32), usize> = HashMap::with_capacity_and_hasher(chosen.len(), Default::default());
        let mut read_at: Vec<Place> = Vec::new();
        // The host copy each of `read_at` reads.
        let mut read_from: Vec<Arc<Shadow>> = Vec::new();
        // Some 2,800 fills a frame, of a few hundred places: what holds each
        // is looked for once, as long as no copy is added to the writers.
        let mut held: HashMap<(usize, usize), Arc<Shadow>> = HashMap::with_capacity_and_hasher(chosen.len(), Default::default());
        let mut room: HashMap<usize, ()> = HashMap::default();
        for &(i, level) in &chosen {
            let Some(((src, _), (dst, _))) = reads_writes(&does[i]) else {
                continue;
            };
            let (Does::Copy { len, .. } | Does::Fill { len, .. }) = does[i] else {
                continue;
            };
            if len == 0 {
                return Err("nothing to read");
            }
            let from = match held.get(&(src, len)) {
                Some(from) => from.clone(),
                None => {
                    let from = match owner_index.as_mut() {
                        Some(index) => index.holder(&writers,src,src+len)?,
                        None => holder(&writers,src,src+len)?,
                    };
                    held.insert((src, len), from.clone());
                    from
                }
            };
            // The earlier proof named an actual resource, not only an
            // address. Landing progress may have changed holder()'s answer.
            if let Ok(at) = forwarded.binary_search_by_key(&i, |r| r.0)
                && !Arc::ptr_eq(&from, &forwarded[at].1)
            { return Err("forwarded source owner changed"); }
            let place = (Arc::as_ptr(&from) as usize, src, len, level);
            let number = match places.get(&place) {
                Some(&number) => number,
                None => {
                    if !mapped(src, src + len, &mut room) {
                        return Err("not all of what it reads is mapped");
                    }
                    read_at.push(Place { from: place.0, src, len, level, slot: false, at: 0 });
                    read_from.push(from.clone());
                    places.insert(place, read_at.len() - 1);
                    read_at.len() - 1
                }
            };
            let at = number as u64;
            let to = match does[i] {
                Does::Copy { .. } => {
                    let to = match owner_index.as_mut() {
                        Some(index) => index.holder(&writers,dst,dst+len)?,
                        None => holder(&writers,dst,dst+len)?,
                    };
                    if elsewhere(&does, Arc::as_ptr(&to) as usize, dst, dst + len) {
                        return Err("another host copy of what it writes is read");
                    }
                    if !mapped(dst, dst + len, &mut room) {
                        return Err("not all of what it writes is mapped");
                    }
                    // What the steps behind it read of it is in that host
                    // copy, or nowhere.
                    writers.push(Writer {
                        shadow: Some(to.clone()),
                        from: dst,
                        to: dst + len,
                        copy: true,
                    });
                    held.retain(|&(s, l), _| !(s < dst + len && dst < s + l));
                    To::Copy(to, dst)
                }
                _ => match dests[i].take() {
                    Some(FillTo::Slot(slot)) => To::Slot(slot),
                    Some(FillTo::Buffer(buffer)) => To::Buffer(buffer),
                    None => continue,
                },
            };
            ops.push(Op {
                from: (from, src),
                len,
                at,
                level,
                to,
            });
        }
        let (version_offsets, version_stats) = if stage34_versions_on()
            && !by_source && forwarded.is_empty() && scratch.is_empty()
        {
            stage34_versions(&mut ops, &mut read_at, &mut read_from)
        } else { (Vec::new(), VersionStats::default()) };
        // Where each place's bytes go in the buffer between: places read by a
        // slot are constant buffer views, whose address must be on 256 bytes.
        for op in &ops {
            if matches!(op.to, To::Slot(..)) {
                read_at[op.at as usize].slot = true;
            }
        }
        let gap = join_gap();
        let (mut read_spans, mut end, compacted) = choose_layout(&mut read_at, gap, compact_layout());
        // No copy destination, forwarded version, or unknown dependency
        // may enter this path. Each descriptor keeps its original op and
        // lifetime; only the immutable prelude storage layout changes.
        let mut stage38_saved = None;
        if stage38_snapshot_packing() && version_offsets.is_empty()
            && forwarded.is_empty() && scratch.is_empty()
            && ops.iter().all(|op| op.level == 0 && matches!(op.to, To::Slot(..)))
            && (gap == 0 || read_at.iter().any(|p| p.src % 256 != 0))
        {
            STAGE38_PACKING[0].fetch_add(1, Ordering::Relaxed);
            let original = (read_spans.len(), layout_bytes(&read_spans), end);
            if let Some((packed, need)) = share_contained_snapshots(&mut read_at, &read_spans) {
                read_spans = packed;
                end = need;
            }
            if let Some((packed, need)) = repack_snapshots(&mut read_at, &read_spans, end, gap) {
                read_spans = packed;
                end = need;
            }
            let saved = between_capacity(original.2, sized_between()).unwrap_or(original.2)
                .saturating_sub(between_capacity(end, sized_between()).unwrap_or(end));
            let removed = original.0 - read_spans.len();
            let bytes = original.1 - layout_bytes(&read_spans);
            if removed != 0 || bytes != 0 || end < original.2 {
                stage38_saved = Some((removed as u64, bytes, saved));
            }
        }
        if end > BETWEEN {
            return Err("too much at once");
        }
        for (i, op) in ops.iter_mut().enumerate() {
            op.at = read_at[op.at as usize].at + version_offsets.get(i).copied().unwrap_or(0);
        }
        spent.next("steps on the card: the list");
        let Some(mut own) = self.own_list(end) else {
            return Err("no host list or buffer for it");
        };
        if let Some((spans, bytes, capacity)) = stage38_saved {
            STAGE38_PACKING[1].fetch_add(1, Ordering::Relaxed);
            STAGE38_PACKING[2].fetch_add(spans, Ordering::Relaxed);
            STAGE38_PACKING[3].fetch_add(bytes, Ordering::Relaxed);
            STAGE38_PACKING[4].fetch_add(capacity, Ordering::Relaxed);
        }
        READS.fetch_add(read_spans.len() as u64, Ordering::Relaxed);
        if sized_between() || compact_layout() || batch_slots() {
            BETWEEN_REQUIRED.fetch_add(end, Ordering::Relaxed);
            BETWEEN_CAPACITY.fetch_add(own.capacity, Ordering::Relaxed);
            BETWEEN_COPIED.fetch_add(layout_bytes(&read_spans), Ordering::Relaxed);
            if compacted { BETWEEN_COMPACT.fetch_add(1, Ordering::Relaxed); }
        }
        // First every refresh, then the writes: the bytes compared with are
        // the title's. (One step for each host copy, over all that is read of
        // it: a flush brings a copy up to date from the first range asked for
        // to the last, whatever the steps.)
        let mut spans: ByCopy<(Arc<Shadow>, usize, usize)> = ByCopy::default();
        for op in &ops {
            let to = match &op.to {
                To::Copy(to, dst) => Some((to, *dst)),
                _ => None,
            };
            for (shadow, at) in std::iter::once((&op.from.0, op.from.1)).chain(to) {
                let span = spans.entry(Arc::as_ptr(shadow) as usize).or_insert_with(|| (shadow.clone(), at, at + op.len));
                (span.1, span.2) = (span.1.min(at), span.2.max(at + op.len));
            }
        }
        for (shadow, from, to) in spans.into_values() {
            shadow.refresh(&own.list, from as u64, (to - from) as u64);
        }
        let mut copied = Vec::new();
        for op in &ops {
            if let To::Copy(to, dst) = &op.to {
                to.gpu_writes(&own.list, *dst as u64, op.len as u64);
                copied.push((to.clone(), *dst, *dst + op.len));
            }
        }
        #[cfg(feature = "diagnostics")]
        own.list.note_op(|| format!("{} copies of title memory done on the card, {end} bytes (VICTORY_CARD_STEPS)", ops.len()));
        let levels = ops.iter().map(|op| op.level).max().unwrap_or(0);
        // A level's copies, as `record` takes them.
        let level_copies = |level: u32| {
            // One copy for each span of places of this level.
            let reads: Vec<(&ID3D12Resource, u64, u64, u64)> = read_spans
                .iter()
                .filter(|s| s.level == level)
                .map(|s| {
                    let from = &read_from[s.first];
                    (&from.buffer, from.offset(s.src as u64), s.at, s.len as u64)
                })
                .collect();
            let mut writes = Vec::new();
            for op in ops.iter().filter(|op| op.level == level) {
                let len = op.len as u64;
                match &op.to {
                    To::Copy(to, dst) => writes.push((&to.buffer, to.offset(*dst as u64), op.at, len)),
                    To::Buffer(buffer) => writes.push((buffer, 0, op.at, len)),
                    To::Slot(..) => {}
                }
            }
            (reads, writes)
        };
        let gather = gather_on() && levels == 0;
        let aside = if aside() && !gather {
            let levels = (0..=levels).map(|level| {
                let (reads, writes) = level_copies(level);
                (holding(&reads), holding(&writes))
            }).collect();
            Some(record_aside(Record { list: own.list.list.clone(), between: own.between.clone(), levels }))
        } else {
            for level in 0..=levels {
                let (reads, writes) = level_copies(level);
                let gathered = gather && writes.is_empty() && record_gather(self, &mut own, &reads);
                if !gathered { record(level == 0, &own.list.list, &own.between, &reads, &writes); }
            }
            own.list.close();
            None
        };
        // SAFETY: a live buffer.
        let gpu = unsafe { own.between.GetGPUVirtualAddress() };
        spent.next("steps on the card: the slots");
        let parts = if ops.len() < 256 { 1 } else { 4 };
        // With `later` (`VICTORY_OFF_LINE`): kept for the thread that sends
        // the submission ([`Slots::write`]); else written here, as always.
        let slots = if later {
            Some(Slots {
                ops: ops
                    .iter()
                    .filter_map(|op| match op.to {
                        To::Slot(slot) => Some((slot, gpu + op.at, op.len as u32)),
                        _ => None,
                    })
                    .collect(),
                between: own.between.clone(),
                parts,
            })
        } else {
            // (11,000 slots a frame in a street, two descriptors each: on
            // several threads, a slot always on the same one, in the steps'
            // order.)
            if parts == 1 {
                let mut batch = Vec::with_capacity(ops.len());
                for op in &ops {
                    if let To::Slot(slot) = &op.to {
                        batch.push((*slot, gpu + op.at, op.len as u32));
                    }
                }
                crate::descriptor::constant_slots(&own.between, &batch);
            } else {
                let mut buckets: Vec<Vec<(PrivateConstant, u64, u32)>> =
                    (0..parts).map(|_| Vec::with_capacity(ops.len() / parts + 16)).collect();
                for op in &ops {
                    if let To::Slot(slot) = &op.to {
                        buckets[slot.index as usize / 4 % parts].push((*slot, gpu + op.at, op.len as u32));
                    }
                }
                let jobs: Vec<Box<dyn FnOnce() + Send>> = buckets
                    .into_iter()
                    .filter(|b| !b.is_empty())
                    .map(|bucket| {
                        let between = own.between.clone();
                        Box::new(move || crate::descriptor::constant_slots(&between, &bucket)) as Box<dyn FnOnce() + Send>
                    })
                    .collect();
                crate::shadow::wide_run(jobs);
            }
            None
        };
        let copies = ops.iter().filter(|op| matches!(op.to, To::Copy(..))).count();
        if version_stats.plans != 0 { version_stats.publish(); }
        DONE[0].fetch_add((ops.len() - copies) as u64, Ordering::Relaxed);
        DONE[1].fetch_add(copies as u64, Ordering::Relaxed);
        DONE[2].fetch_add(ops.iter().map(|op| op.len as u64).sum(), Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        noted(&ops);
        spent.end();
        if !forwarded.is_empty() {
            FORWARD[2].fetch_add(1, Ordering::Relaxed);
            FORWARD[3].fetch_add(forwarded.len() as u64, Ordering::Relaxed);
        }
        if !scratch.is_empty() {
            SCRATCH_FORWARD[2].fetch_add(1, Ordering::Relaxed);
            SCRATCH_FORWARD[3].fetch_add(scratch.len() as u64, Ordering::Relaxed);
        }
        Ok(Some(Taken {
            aside: Mutex::new(aside),
            own: Some(own),
            scratch,
            scratch_producers,
            steps: SelectedSteps::new(chosen.iter().map(|&(i, _)| steps[i]), stage41_step_mask()),
            copied,
            slots,
            placed_wait,
        }))
    }

    /// A list of ours open for recording, and its buffer.
    fn own_list(&self, required: u64) -> Option<Own> {
        let capacity = between_capacity(required, sized_between())?;
        let pooled = {
            let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
            // Prefer the smallest adequate size, but don't indefinitely
            // reuse a 4 MiB buffer for a 64 KiB request. Under pressure a
            // larger existing buffer avoids a new allocation if available.
            if !sized_between() {
                pool.pop()
            } else {
                let best = pool.iter().enumerate().filter(|(_, o)| o.capacity >= capacity)
                    .min_by_key(|(_, o)| o.capacity).map(|(i, _)| i);
                best.filter(|&i| pool[i].capacity <= capacity.saturating_mul(2)
                    || crate::residency::pressured()).map(|i| pool.swap_remove(i))
            }
        };
        if let Some(own) = pooled {
            BETWEEN_HITS.fetch_add(1, Ordering::Relaxed);
            own.list.reset();
            return Some(own);
        }
        let Some(between) = self.uav_buffer(capacity) else {
            // A larger idle buffer is preferable to a CPU wait if the
            // attempt to allocate a smaller class failed.
            let pooled = {
                let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
                let best = pool.iter().enumerate().filter(|(_, o)| o.capacity >= capacity)
                    .min_by_key(|(_, o)| o.capacity).map(|(i, _)| i);
                best.map(|i| pool.swap_remove(i))
            };
            if let Some(own) = pooled {
                BETWEEN_HITS.fetch_add(1, Ordering::Relaxed);
                own.list.reset();
                return Some(own);
            }
            return None;
        };
        name(&between, || "copies of title memory on the card".into());
        let list = self.new_list().ok()?;
        BETWEEN_MADE.fetch_add(1, Ordering::Relaxed);
        BETWEEN_ALLOCATED.fetch_add(capacity, Ordering::Relaxed);
        Some(Own { list, between, capacity, gather: None })
    }
}

/// Diagnostics: the copies and fills done on the card since the last
/// frame-rate line, by bytes, host copy read and host copy written (start
/// and length; zeros for a fill): how many, and the last title addresses.
#[cfg(feature = "diagnostics")]
type Noted = std::collections::HashMap<(usize, (u64, u64), (u64, u64)), (u64, usize, usize)>;
#[cfg(feature = "diagnostics")]
static NOTED: Mutex<Option<Noted>> = Mutex::new(None);

#[cfg(feature = "diagnostics")]
fn noted(ops: &[Op]) {
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(Default::default);
    for op in ops {
        let (to, dst) = match &op.to {
            To::Copy(to, dst) => (to.span(), *dst),
            To::Slot(..) | To::Buffer(_) => ((0, 0), 0),
        };
        let e = noted.entry((op.len, op.from.0.span(), to)).or_default();
        *e = (e.0 + 1, op.from.1, dst);
    }
}

/// Why submissions were refused since the last line, and how often (few a frame: a list is enough).
static REFUSALS: std::sync::Mutex<Vec<(&'static str, u32)>> = std::sync::Mutex::new(Vec::new());

fn count_refusal(why: &'static str) {
    let mut all = REFUSALS.lock().unwrap_or_else(|e| e.into_inner());
    match all.iter_mut().find(|(w, _)| std::ptr::eq(*w, why)) {
        Some((_, n)) => *n += 1,
        None => all.push((why, 1)),
    }
}

/// For the frame-rate line.
pub(super) fn log(frames: f64) {
    if stage27_copy_coalesce() {
        let [original, emitted, joined_bytes] = STAGE27_NATIVE_COPIES.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
        tracing::info!(original, emitted, joined_bytes, "stage27 native step copy coalescing (interval counts)");
    }
    if stage38_snapshot_packing() {
        let [plans, packed, spans_avoided, copied_bytes_avoided, scratch_capacity_avoided] =
            STAGE38_PACKING.each_ref().map(|n| n.load(Ordering::Relaxed));
        tracing::info!(plans, packed, spans_avoided, copied_bytes_avoided, scratch_capacity_avoided,
            "stage38 immutable snapshot packing (cumulative selected layouts)");
    }
    if stage34_versions_on() {
        let [plans, copies, fills, forwarded_copies, forwarded_slots, bytes, places_removed] =
            VERSION_STATS.each_ref().map(|n| n.load(Ordering::Relaxed));
        tracing::info!(plans, copies, fills, forwarded_copies, forwarded_slots, bytes,
            places_removed, "stage34 buffer versions (cumulative; admitted preludes)");
    }
    if graph_on() {
        let [plans, steps, levels] = GRAPH.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
        tracing::info!(plans,steps,levels,"stage14 interval dependency graph");
    }
    if stage() == 0 {
        return;
    }
    if partition_on() {
        let [cross_list, safe_prefix, unsplit, applied] = PARTITIONS.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
        tracing::info!(cross_list, safe_prefix, unsplit, applied, "stage9 dependency partitions");
    }
    if forward_on() {
        let [attempts, candidates, accepted, fills] = FORWARD.each_ref().map(|s| s.swap(0, Ordering::Relaxed));
        tracing::info!(attempts, candidates, accepted, fills, "stage12 forwarded constant fills");
    }
    if range_forward_on() && forward_on() {
        let [slices, conflicts, owner_refused, proven] = RANGE_FORWARD.each_ref().map(|s| s.swap(0, Ordering::Relaxed));
        tracing::info!(slices, conflicts, owner_refused, proven, "stage13 range forwarding");
    }
    if islands_on() {
        let [attempts, cuts, applied, advanced_lists] = ISLANDS.each_ref().map(|s| s.swap(0, Ordering::Relaxed));
        tracing::info!(attempts, cuts, applied, advanced_lists, "stage13 dependency islands");
    }
    if scratch_forward_on() {
        let [attempts, candidates, accepted, fills, no_prelude, executed_fills] = SCRATCH_FORWARD.each_ref().map(|s| s.swap(0, Ordering::Relaxed));
        tracing::info!(attempts, candidates, accepted, fills, no_prelude, executed_fills, "stage13 CPU snapshot forwarding");
    }
    let waits = std::mem::take(&mut *PLACED_WAITS.lock().unwrap_or_else(|e| e.into_inner()));
    let waited_ms = PLACED_WAITED_US.swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames;
    let free = PLACED_FREE.swap(0, Ordering::Relaxed) as f64 / frames;
    if !waits.is_empty() || waited_ms > 0.0 {
        let all: Vec<String> = waits.iter().map(|(why, n)| format!("{:.2} {why}", f64::from(*n) / frames)).collect();
        tracing::info!(
            "submissions whose steps the card took that waited only for the flights of a copy at its place, per frame \
             (VICTORY_PLACED_WAIT={:?}): {}; {waited_ms:.2} ms waited; {free:.2} found none of those flights in the air \
             (no second sync of the heaps)",
            placed_wait(),
            if all.is_empty() { "none".to_owned() } else { all.join("; ") }
        );
    }
    let refusals = std::mem::take(&mut *REFUSALS.lock().unwrap_or_else(|e| e.into_inner()));
    if !refusals.is_empty() {
        let all: Vec<String> = refusals.iter().map(|(why, n)| format!("{:.2} {why}", f64::from(*n) / frames)).collect();
        tracing::info!("submissions refused for the card's steps, per frame: {}", all.join("; "));
    }
    let d: Vec<f64> = DONE.iter().map(|d| d.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::info!(
        "steps done on the card instead of waiting for flights, per frame (VICTORY_CARD_STEPS={}): {:.2} fills, {:.2} buffer \
         copies, {:.1} KB in {:.1} copies into the buffer between (VICTORY_CARD_STEPS_JOIN={}); {:.2} submissions refused \
         and waited; {:.2} fills read where a copy at its place takes its bytes from (VICTORY_PLACED_READS)",
        stage(),
        d[0],
        d[1],
        d[2] / 1024.0,
        READS.swap(0, Ordering::Relaxed) as f64 / frames,
        join_gap(),
        d[3],
        d[4],
    );
    if sized_between() || compact_layout() || batch_slots() {
        let (idle, idle_bytes) = {
            let pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
            (pool.len(), pool.iter().map(|o| o.capacity).sum::<u64>())
        };
        tracing::info!(required_kib_per_frame = BETWEEN_REQUIRED.swap(0, Ordering::Relaxed) as f64 / frames / 1024.0,
            assigned_kib_per_frame = BETWEEN_CAPACITY.swap(0, Ordering::Relaxed) as f64 / frames / 1024.0,
            copied_kib_per_frame = BETWEEN_COPIED.swap(0, Ordering::Relaxed) as f64 / frames / 1024.0,
            compacted_per_frame = BETWEEN_COMPACT.swap(0, Ordering::Relaxed) as f64 / frames,
            idle, idle_mib = idle_bytes >> 20,
            made = BETWEEN_MADE.load(Ordering::Relaxed), hits = BETWEEN_HITS.load(Ordering::Relaxed),
            allocated_mib_cumulative = BETWEEN_ALLOCATED.load(Ordering::Relaxed) >> 20,
            released_cache_mib_cumulative = BETWEEN_RELEASED.load(Ordering::Relaxed) >> 20,
            "stage6 card steps scratch");
    }
    if gather_on() {
        let [attempts, gathered, commands, dispatches, bytes] = GATHER_STATS.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
        tracing::info!(attempts_per_frame = attempts as f64 / frames, gathered_per_frame = gathered as f64 / frames,
            original_copies_per_frame = commands as f64 / frames, dispatches_per_frame = dispatches as f64 / frames,
            kib_per_frame = bytes as f64 / frames / 1024.0, "stage7 card steps gather");
    }
    #[cfg(feature = "diagnostics")]
    {
        let noted = NOTED.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let mut noted: Vec<_> = noted.into_iter().collect();
        noted.sort_unstable_by_key(|(_, e)| std::cmp::Reverse(e.0));
        for ((len, from, to), (n, src, dst)) in noted.into_iter().take(5) {
            let n = n as f64 / frames;
            if to.1 == 0 {
                tracing::info!("done on the card, per frame: {n:.2} fills of {len:#x} bytes from the host copy of {:#x}+{:#x} (last {src:#x})", from.0, from.1);
            } else {
                tracing::info!(
                    "done on the card, per frame: {n:.2} copies of {len:#x} bytes from the host copy of {:#x}+{:#x} (last {src:#x}) \
                     to that of {:#x}+{:#x} (last {dst:#x})",
                    from.0,
                    from.1,
                    to.0,
                    to.1
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage9_partition_keeps_original_list_order() {
        assert_eq!(partition_boundary(0, 2, 3, false), Some(1));
        assert_eq!(partition_boundary(1, 2, 3, false), Some(2));
        assert_eq!(partition_boundary(1, 1, 3, true), Some(1));
        assert_eq!(partition_boundary(1, 1, 3, false), None);
        assert_eq!(partition_boundary(0, 0, 3, true), None);
        assert_eq!(partition_boundary(2, 1, 3, true), None);
        assert_eq!(partition_boundary(2, 3, 3, true), None);
    }

    fn place(from: usize, src: usize, len: usize, level: u32, slot: bool) -> Place {
        Place { from, src, len, level, slot, at: 0 }
    }

    /// Every place's bytes lie in a span of its host copy and level, as far
    /// from the span's start in the buffer as in title memory; spans do not
    /// meet; slots are on 256 bytes.
    fn laid_out_right(places: &[Place], spans: &[Span]) {
        for p in places {
            assert!(!p.slot || p.at % 256 == 0, "{p:?}");
            let s = spans
                .iter()
                .find(|s| {
                    places[s.first].from == p.from
                        && s.level == p.level
                        && s.src <= p.src
                        && p.src + p.len <= s.src + s.len
                        && s.at + (p.src - s.src) as u64 == p.at
                })
                .unwrap_or_else(|| panic!("no span holds {p:?}: {spans:?}"));
            let _ = s;
        }
        let mut by_at: Vec<(u64, u64)> = spans.iter().map(|s| (s.at, s.at + s.len as u64)).collect();
        by_at.sort_unstable();
        assert!(by_at.windows(2).all(|w| w[0].1 <= w[1].0), "{by_at:?}");
    }

    /// The fills of one frame's constant buffers, one after the other in the
    /// title's ring: one copy instead of one each.
    #[test]
    fn places_next_to_each_other_are_one_copy() {
        let mut places: Vec<Place> =
            (0..40).map(|n| place(7, 0x1000 + n * 0x300, if n % 2 == 0 { 0x290 } else { 0x1e0 }, 0, true)).collect();
        let spans = lay_out(&mut places, 4096);
        assert_eq!(spans.len(), 1);
        laid_out_right(&places, &spans);
    }

    /// Gaps over the limit, other host copies and other levels are copies of
    /// their own.
    #[test]
    fn far_places_other_copies_and_levels_are_apart() {
        let mut places = vec![
            place(7, 0x1000, 0x100, 0, true),
            place(7, 0x1100, 0x100, 0, true),
            place(7, 0x1200 + 8192, 0x100, 0, true),
            place(9, 0x1300, 0x100, 0, true),
            place(7, 0x1400, 0x100, 1, false),
        ];
        let spans = lay_out(&mut places, 4096);
        assert_eq!(spans.len(), 4);
        laid_out_right(&places, &spans);
    }

    /// A slot place not on 256 bytes in title memory gets a copy of its own
    /// on 256 bytes here; other places off 256 bytes keep their offset.
    #[test]
    fn slots_stay_on_256_bytes() {
        let mut places = vec![
            place(7, 0x1000, 0x100, 0, true),
            place(7, 0x1110, 0x40, 0, true),
            place(7, 0x1150, 0x40, 0, false),
            place(7, 0x1200, 0x100, 0, true),
        ];
        let spans = lay_out(&mut places, 4096);
        laid_out_right(&places, &spans);
        assert_eq!(places[1].at % 256, 0);
        assert_eq!(places[2].at % 256, 0x50);
        assert!(spans.len() <= 3, "{spans:?}");
    }

    /// No joining: every place its own copy on 256 bytes, as before.
    #[test]
    fn no_gap_is_a_copy_for_each_place() {
        let mut places: Vec<Place> = (0..5).map(|n| place(7, 0x1010 + n * 0x100, 0x80, 0, n % 2 == 0)).collect();
        let spans = lay_out(&mut places, 0);
        assert_eq!(spans.len(), 5);
        assert!(places.iter().all(|p| p.at % 256 == 0));
        laid_out_right(&places, &spans);
    }

    /// Places that overlap or repeat share the bytes.
    #[test]
    fn overlapping_places_share_bytes() {
        let mut places = vec![place(7, 0x2000, 0x200, 0, true), place(7, 0x2100, 0x200, 0, false), place(7, 0x2000, 0x40, 0, true)];
        let spans = lay_out(&mut places, 4096);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].len, 0x300);
        laid_out_right(&places, &spans);
    }

    #[test]
    fn placed_dependency_classification_keeps_refusal() {
        let placed = Does::Placed { dst: 1000, src: 2000, len: 256 };
        let cpu = Does::Read { from: 1010, to: 1020, asked: false };
        assert_eq!(placed_read_on_cpu(&[placed, cpu], &[(2000, 2256)]),
            Some("placed dependency: other CPU read (texture or expanded vertices)"));
        assert_eq!(placed_read_on_cpu(&[placed, cpu], &[(3000, 4000)]), None);
    }

    #[test]
    fn compact_residue_layout_shares_unaligned_slots() {
        let mut places: Vec<_> = (0..16).map(|i| place(7, 0x1010 + i * 256, 256, 0, true)).collect();
        let baseline = lay_out(&mut places, 4096);
        assert_eq!(baseline.len(), 16);
        let (compact, need, changed) = choose_layout(&mut places, 4096, true);
        assert!(changed);
        assert_eq!(compact.len(), 1);
        assert_eq!(need, 4096);
        laid_out_right(&places, &compact);
    }

    #[test]
    fn stage38_contained_reuse_preserves_unrelated_partial_view() {
        let mut p = vec![place(7, 0x1010, 1024, 0, true), place(7, 0x1110, 256, 0, true),
            place(8, 0x1110, 256, 0, true), place(9, 0x2000, 300, 0, true)];
        let old = lay_out(&mut p, 16384);
        let partial = p[3].at;
        let (new, _) = share_contained_snapshots(&mut p, &old).unwrap();
        assert_eq!(old.len() - new.len(), 1);
        assert_eq!(layout_bytes(&old) - layout_bytes(&new), 256);
        assert_eq!(p[1].at, p[0].at + 256);
        assert_eq!(p[3].at, partial);
        laid_out_right(&p, &new);
    }

    #[test]
    fn stage38_packing_reuses_overlapping_unaligned_immutable_ranges() {
        let mut p = vec![place(7, 0x1010, 512, 0, true), place(7, 0x1110, 512, 0, true),
            place(7, 0x1210, 512, 0, true)];
        let old = lay_out(&mut p, 16384);
        let required = layout_required(&p, &old);
        assert_eq!(old.len(), 3);
        let (new, need) = repack_snapshots(&mut p, &old, required, 16384).unwrap();
        assert_eq!(new.len(), 1);
        assert_eq!(layout_bytes(&old) - layout_bytes(&new), 512);
        assert_eq!(need, 1024);
        laid_out_right(&p, &new);
    }

    #[test]
    fn stage38_packing_preserves_view_tail_and_separates_resources_and_levels() {
        let mut p = vec![place(7, 0x1010, 300, 0, true), place(7, 0x1110, 256, 0, true)];
        let old = lay_out(&mut p, 16384);
        let need = layout_required(&p, &old);
        assert!(repack_snapshots(&mut p, &old, need, 16384).is_none(), "old CBV tail would change");
        let mut p = vec![place(7, 0x1010, 512, 0, true), place(8, 0x1110, 512, 0, true)];
        let old = lay_out(&mut p, 16384);
        let need = layout_required(&p, &old);
        assert!(repack_snapshots(&mut p, &old, need, 16384).is_none());
        p[1].from = 7;
        p[1].level = 1;
        let old = lay_out(&mut p, 16384);
        let need = layout_required(&p, &old);
        assert!(repack_snapshots(&mut p, &old, need, 16384).is_none());
    }

    #[test]
    fn scratch_sizes_include_rounded_cbv_and_bound() {
        assert_eq!(between_capacity(0, true), Some(64 << 10));
        assert_eq!(between_capacity(65537, true), Some(128 << 10));
        assert_eq!(between_capacity(BETWEEN, true), Some(BETWEEN));
        assert_eq!(between_capacity(BETWEEN + 1, true), None);
        assert_eq!(between_capacity(1, false), Some(BETWEEN));
        let mut p = [place(1, 0x1000, 257, 0, true)];
        let spans = lay_out(&mut p, 4096);
        assert_eq!(layout_required(&p, &spans), 512);
    }

    #[test]
    fn large_gap_retries_without_refusing_small_payloads() {
        let mut p: Vec<_> = (0..100).map(|i| place(1, i * 65536, 256, 0, true)).collect();
        let (spans, need, changed) = choose_layout(&mut p, 65536, true);
        assert!(changed && need <= BETWEEN);
        assert_eq!(spans.len(), 100);
        laid_out_right(&p, &spans);
    }

    #[test]
    fn mixed_residues_never_mix_resources_or_levels() {
        let mut seed = 1234u64;
        for _ in 0..1000 {
            let mut p: Vec<_> = (0..80).map(|_| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                place((seed >> 60) as usize % 3, (seed >> 16) as usize % 65536,
                    1 + (seed >> 32) as usize % 512, (seed >> 58) as u32 % 3, seed & 1 != 0)
            }).collect();
            let spans = lay_out_residues(&mut p, 4096);
            laid_out_right(&p, &spans);
        }
    }

    fn copy(dst: usize, src: usize, len: usize, asked: bool) -> Does {
        Does::Copy { dst, src, len, asked }
    }

    fn fill(src: usize, len: usize, asked: bool) -> Does {
        Does::Fill { src, len, asked, to: true }
    }

    fn stuck(src: usize, len: usize) -> Does {
        Does::Fill { src, len, asked: false, to: false }
    }

    /// What is done on the card, as (place, level), in stage 2.
    fn planned(does: &[Does]) -> Vec<(usize, u32)> {
        plan(does, 2, true, &mut None).unwrap()
    }

    /// Only what is asked for is taken, all of it, and a step that stands
    /// in none of their ways stays where it is.
    #[test]
    fn steps_apart_from_one_another_are_taken() {
        let does = [
            copy(1000, 5000, 100, false),
            fill(2000, 64, true),
            Does::Refresh { shadow: 1, from: 0, to: 9000 },
            copy(3000, 6000, 100, true),
            fill(1000, 64, false),
            Does::Read { from: 3100, to: 4000, asked: false },
            stuck(3100, 5),
        ];
        assert_eq!(planned(&does), [(1, 0), (3, 0)]);
        // Two fills of the same bytes.
        assert_eq!(plan(&[fill(0, 64, true), fill(32, 64, true)], 1, true, &mut None), Ok(vec![(0, 0), (1, 0)]));
        assert_eq!(plan(&[fill(0, 64, false)], 1, true, &mut None), Ok(vec![]));
        // Ends that touch are apart.
        let does = [
            copy(1000, 5000, 100, true),
            copy(900, 9000, 100, false),
            copy(1100, 9000, 5, false),
            copy(4900, 9000, 100, false),
        ];
        assert_eq!(planned(&does), [(0, 0)]);
    }

    /// What depends on a taken step, or it on it, is taken too, on the level
    /// the order of the steps asks for.
    #[test]
    fn steps_that_depend_on_one_another_are_taken_in_order() {
        let taken = copy(1000, 5000, 100, true);
        // Reads what it writes, behind and ahead of it.
        assert_eq!(planned(&[taken, fill(1099, 64, false)]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[fill(1099, 64, false), taken]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[taken, copy(7000, 1050, 10, false)]), [(0, 0), (1, 1)]);
        // Writes what it reads, and what it writes.
        assert_eq!(planned(&[copy(5099, 9000, 1, false), taken]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[taken, copy(5099, 9000, 1, false)]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[taken, copy(999, 9000, 2, false)]), [(0, 0), (1, 1)]);
        // The same list twice.
        assert_eq!(planned(&[taken, taken]), [(0, 0), (1, 1)]);
        // A chain, with steps apart from it in between, and two fills of one
        // copy on one level.
        let does = [
            copy(8000, 7000, 50, false),
            taken,
            copy(2000, 1010, 20, false),
            fill(90_000, 10, false),
            fill(2000, 20, false),
            fill(2010, 20, true),
            copy(1000, 2005, 5, false),
            fill(1000, 100, false),
        ];
        assert_eq!(planned(&does), [(1, 0), (2, 1), (4, 2), (5, 2), (6, 2), (7, 3)]);
        // A fill is in nobody's way.
        assert_eq!(planned(&[taken, fill(5000, 100, false)]), [(0, 0)]);
        // A copy ahead that a taken one only shares its source with.
        assert_eq!(planned(&[copy(7000, 5000, 10, false), taken]), [(1, 0)]);
    }

    /// A copy at its place in a list is in the way of what reads or writes its
    /// bytes behind it, not of what did ahead of it.
    #[test]
    fn copies_at_their_place_stand_in_the_way_of_what_is_behind_them() {
        let placed = Does::Placed { dst: 2000, src: 3000, len: 64 };
        let behind = |does: &[Does]| {
            let mut found = None;
            let refused = plan(does, 2, true, &mut found);
            assert!(refused.is_ok() || found.is_some() && refused == Err(BEHIND_PLACED));
            assert_eq!(plan(does, 2, false, &mut None).is_err(), does.len() > 1 && !matches!(does, [_, Does::Fill { src: 5000, .. }]));
            found
        };
        assert_eq!(behind(&[fill(2032, 64, true), placed]), None);
        assert_eq!(behind(&[placed, fill(2032, 64, true)]), Some((0, 1)));
        assert_eq!(behind(&[placed, fill(5000, 64, true)]), None);
        assert_eq!(behind(&[fill(2000, 8, true), placed, fill(2000, 8, true)]), Some((1, 2)));
        // One that writes what it copies from, and one that writes over it.
        assert_eq!(behind(&[copy(3000, 5000, 8, true), placed]), None);
        assert_eq!(behind(&[placed, copy(3000, 5000, 8, true)]), Some((0, 1)));
        assert_eq!(behind(&[copy(2060, 5000, 8, true), placed]), None);
        assert_eq!(behind(&[placed, copy(2060, 5000, 8, true)]), Some((0, 1)));
    }

    /// Whatever the steps, done level by level (in a level every read
    /// before every write) they read and leave what they read and leave one
    /// after the other, the CPU's steps ahead of all of them.
    #[test]
    fn levels_do_what_the_order_does() {
        let mut seed = 12345u32;
        let mut random = move |n: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) % n
        };
        let (mut done, mut refused) = (0, 0);
        for _ in 0..4000 {
            let does: Vec<Does> = (0..2 + random(9))
                .map(|_| {
                    let (at, other, len) = (random(60) as usize, random(60) as usize, 1 + random(8) as usize);
                    let asked = random(4) == 0;
                    match random(8) {
                        0..4 => copy(at, other, len, asked),
                        4..6 => fill(at, len, asked),
                        6 => stuck(at, len),
                        _ => Does::Read { from: at, to: at + len, asked: false },
                    }
                })
                .collect();
            let Ok(chosen) = plan(&does, 2, true, &mut None) else {
                refused += 1;
                continue;
            };
            done += 1;
            let start: Vec<u32> = (0..80).collect();
            // One after the other: what each reads, and what is left.
            let mut memory = start.clone();
            let mut wanted = Vec::new();
            for d in &does {
                let (from, to) = match *d {
                    Does::Read { from, to, .. } => (from, to),
                    _ => reads_writes(d).unwrap().0,
                };
                wanted.push(memory[from..to].to_vec());
                if let Does::Copy { dst, src, len, .. } = *d {
                    memory.copy_within(src..src + len, dst);
                }
            }
            // The CPU's, then the card's.
            let mut cpu = start.clone();
            let taken = |i: usize| chosen.iter().any(|c| c.0 == i);
            for (i, d) in does.iter().enumerate().filter(|&(i, _)| !taken(i)) {
                let (from, to) = match *d {
                    Does::Read { from, to, .. } => (from, to),
                    _ => reads_writes(d).unwrap().0,
                };
                assert_eq!(cpu[from..to], wanted[i][..], "step {i} of {does:?}");
                if let Does::Copy { dst, src, len, .. } = *d {
                    cpu.copy_within(src..src + len, dst);
                }
            }
            let mut card = cpu.clone();
            for level in 0..=chosen.iter().map(|c| c.1).max().unwrap_or(0) {
                let of: Vec<usize> = chosen.iter().filter(|c| c.1 == level).map(|c| c.0).collect();
                let before = card.clone();
                for i in of {
                    let ((from, to), (dst, _)) = reads_writes(&does[i]).unwrap();
                    assert_eq!(before[from..to], wanted[i][..], "step {i} of {does:?}: {chosen:?}");
                    if matches!(does[i], Does::Copy { .. }) {
                        card[dst..dst + to - from].copy_from_slice(&before[from..to]);
                    }
                }
            }
            assert_eq!(card, memory, "{does:?}: {chosen:?}");
        }
        assert!(done > 500 && refused > 100, "{done} {refused}");
    }

    /// What cannot be done on the card refuses the lot, where it stands in
    /// the way.
    #[test]
    fn a_fill_behind_a_copy_at_its_place_reads_where_the_copy_does() {
        let fill = |src| Does::Fill { src, len: 0x100, asked: true, to: true };
        let mut does = vec![
            fill(0x1000),
            Does::Placed { dst: 0x1000, src: 0x9000, len: 0x200 },
            fill(0x1080),
            fill(0x1180),
        ];
        // Ahead of the copy: as it was. Behind it and inside: from the source. Partly outside: as it was.
        assert_eq!(read_behind_placed(&mut does, &[(0x1000, 0x1200)]), 1);
        assert!(matches!(does[0], Does::Fill { src: 0x1000, .. }));
        assert!(matches!(does[2], Does::Fill { src: 0x9080, .. }));
        assert!(matches!(does[3], Does::Fill { src: 0x1180, .. }));
        // The one partly outside is still in the copy's way; without it nothing is.
        assert_eq!(plan(&does, 2, true, &mut None), Err(BEHIND_PLACED));
        does.pop();
        assert!(plan(&does, 2, true, &mut None).is_ok());
        // Planning preserves the pre-copy read. The fork's CPU check also
        // refuses it if the destination may still be written by a flight.
        assert_eq!(
            placed_read_on_cpu(&does, &[(0x1000, 0x1200)]),
            Some("placed dependency: fill not redirected")
        );
        does.remove(0);
        assert_eq!(placed_read_on_cpu(&does, &[(0x1000, 0x1200)]), None);
        does.push(Does::Read { from: 0x1080, to: 0x1100, asked: false });
        assert_eq!(
            placed_read_on_cpu(&does, &[(0x1000, 0x1200)]),
            Some("placed dependency: other CPU read (texture or expanded vertices)")
        );
        // A buffer copy between them that writes what the fill reads: left alone.
        let mut does = vec![
            Does::Placed { dst: 0x1000, src: 0x9000, len: 0x200 },
            Does::Copy { dst: 0x1040, src: 0x5000, len: 0x80, asked: false },
            fill(0x1080),
        ];
        assert_eq!(read_behind_placed(&mut does, &[(0x1000, 0x1200)]), 0);
        // Nothing in the air writes any of it: the CPU's fill is right.
        let mut does = vec![Does::Placed { dst: 0x1000, src: 0x9000, len: 0x200 }, Does::Fill { src: 0x1080, len: 0x100, asked: false, to: true }];
        assert_eq!(read_behind_placed(&mut does, &[(0x4000, 0x5000)]), 0);
        // Two copies in a row: the bytes are followed back through both.
        let mut does = vec![
            Does::Placed { dst: 0x9000, src: 0x7000, len: 0x200 },
            Does::Placed { dst: 0x1000, src: 0x9000, len: 0x200 },
            fill(0x1080),
        ];
        assert_eq!(read_behind_placed(&mut does, &[(0x1000, 0x1200)]), 1);
        assert!(matches!(does[2], Does::Fill { src: 0x7080, .. }));
    }

    #[test]
    fn steps_in_the_way_are_refused() {
        let taken = copy(1000, 5000, 100, true);
        assert!(plan(&[taken, Does::Run], 2, true, &mut None).is_err());
        // A texture that itself waits for flights; a fill that cannot be
        // taken but waits.
        assert!(plan(&[taken, Does::Read { from: 1, to: 2, asked: true }], 2, true, &mut None).is_err());
        assert!(plan(&[Does::Fill { src: 1, len: 1, asked: true, to: false }], 2, true, &mut None).is_err());
        // Reads on the CPU of what it writes: behind it, not ahead of it.
        for read in [Does::Read { from: 900, to: 1001, asked: false }, stuck(1050, 3)] {
            assert!(plan(&[taken, read], 2, true, &mut None).is_err(), "{read:?} behind");
            assert_eq!(planned(&[read, taken]), [(1, 0)], "{read:?} ahead");
        }
        // Also of what is taken along.
        assert!(plan(&[taken, copy(3000, 1000, 10, false), stuck(3005, 1)], 2, true, &mut None).is_err());
        // Into itself, and copies without stage 2.
        assert!(plan(&[copy(1000, 1050, 100, true)], 2, true, &mut None).is_err());
        assert!(plan(&[taken], 1, true, &mut None).is_err());
        assert!(plan(&[fill(1000, 4, true), copy(1000, 5000, 100, false)], 1, true, &mut None).is_err());
    }

    #[test]
    fn a_refresh_of_another_host_copy_is_seen() {
        let does = [Does::Refresh { shadow: 7, from: 100, to: 200 }];
        assert!(!elsewhere(&does, 7, 100, 200));
        assert!(elsewhere(&does, 8, 199, 300));
        assert!(!elsewhere(&does, 8, 200, 300));
    }

    /// A value written behind a flight, or a read-back, is in no host copy
    /// before it lands.
    #[test]
    fn what_no_host_copy_holds_is_refused() {
        let writers = [Writer { shadow: None, from: 100, to: 108, copy: false }];
        assert!(holder(&writers, 104, 120).is_err());
    }

    #[test]
    fn gather_rejects_unaligned_overlapping_and_out_of_bounds_jobs() {
        let reads: Vec<_> = (0..32u64).map(|i| (i * 16, i * 256, 16)).collect();
        assert!(gather_ranges(&reads, 8192));
        assert!(!gather_ranges(&reads, 1024));
        let mut bad = reads.clone();
        bad[1].1 = 4;
        assert!(!gather_ranges(&bad, 8192));
        let mut bad = reads.clone();
        bad[1].0 += 1;
        assert!(!gather_ranges(&bad, 8192));
        let mut bad = reads.clone();
        bad[1].2 = 0;
        assert!(!gather_ranges(&bad, 8192));
        let mut bad = reads.clone();
        bad[1].0 = u64::MAX - 3;
        assert!(!gather_ranges(&bad, 8192));
    }

    #[test]
    fn gather_matches_the_original_copy_commands() {
        gather_and_copy_match(false);
    }

    #[test]
    fn stage8_mixed_gather_matches_copy_commands() {
        gather_and_copy_match(true);
    }

    fn gather_and_copy_match(mixed: bool) {
        let Some(host) = host() else { return; };
        let (upload, data) = host.shared_buffer(1 << 16).unwrap();
        // SAFETY: mapping of 64 KiB, no work uses it yet.
        let bytes = unsafe { std::slice::from_raw_parts_mut(data, 1 << 16) };
        for (i, byte) in bytes.iter_mut().enumerate() { *byte = (i ^ (i >> 8)) as u8; }
        let a = host.uav_buffer(1 << 16).unwrap();
        let b = host.uav_buffer(1 << 16).unwrap();
        let init = host.new_list().unwrap();
        unsafe {
            init.list.CopyBufferRegion(&a, 0, &upload, 0, 1 << 16);
            init.list.CopyBufferRegion(&b, 0, &upload, 0, 1 << 16);
        }
        init.close();
        host.execute(&[&init]);
        let mut reads: Vec<_> = (0..32u64).map(|i| (if i % 2 == 0 { &a } else { &b }, i * 64, i * 256, 64)).collect();
        if mixed { reads.push((&a, 123, 8000, 7)); }
        let mut gather = host.own_list(8192).unwrap();
        let baseline = host.own_list(8192).unwrap();
        assert!(record_gather_with(host, &mut gather, &reads, mixed));
        record(true, &baseline.list.list, &baseline.between, &reads, &[]);
        gather.list.close();
        baseline.list.close();
        let (out1, d1) = host.shared_buffer(8192).unwrap();
        let (out2, d2) = host.shared_buffer(8192).unwrap();
        let next = host.new_list().unwrap();
        unsafe {
            for &(_, _, dst, len) in &reads {
                next.list.CopyBufferRegion(&out1, dst, &gather.between, dst, len);
                next.list.CopyBufferRegion(&out2, dst, &baseline.between, dst, len);
            }
        }
        next.close();
        host.execute(&[&gather.list, &baseline.list, &next]);
        for &(_, src, dst, len) in &reads {
            // SAFETY: both readback mappings have been filled by completed work.
            let x = unsafe { std::slice::from_raw_parts(d1.add(dst as usize), len as usize) };
            let y = unsafe { std::slice::from_raw_parts(d2.add(dst as usize), len as usize) };
            assert_eq!(x, y);
            assert_eq!(x, &bytes[src as usize..(src + len) as usize]);
        }
        assert_eq!(host.log_messages(), None);
    }

    /// Reads are all before writes, between two buffers and within one, and
    /// the buffers are usable in the lists that follow in the same call.
    #[test]
    fn the_card_copies_what_is_recorded() {
        let Some(host) = host() else {
            return; // no host GPU
        };
        let (a, a_data) = host.shared_buffer(1 << 16).unwrap();
        let (b, b_data) = host.shared_buffer(1 << 16).unwrap();
        // SAFETY: mappings of 64 KiB.
        let (a_bytes, b_bytes) =
            unsafe { (std::slice::from_raw_parts_mut(a_data, 1 << 16), std::slice::from_raw_parts_mut(b_data, 1 << 16)) };
        for (i, (x, y)) in a_bytes.iter_mut().zip(b_bytes.iter_mut()).enumerate() {
            (*x, *y) = (i as u8 ^ (i >> 8) as u8, 0xee);
        }
        let was = a_bytes.to_vec();
        let own = host.own_list(BETWEEN).unwrap();
        // Within `a` (there and back), from `a` to `b`, and a read alone.
        record(
            true,
            &own.list.list,
            &own.between,
            &[(&a, 33, 0, 100), (&a, 2000, 256, 100), (&a, 5001, 512, 7), (&a, 9, 1024, 4)],
            &[(&a, 2000, 0, 100), (&a, 33, 256, 100), (&b, 77, 512, 7)],
        );
        // A level behind it, of what it wrote.
        record(false, &own.list.list, &own.between, &[(&b, 77, 2048, 7)], &[(&b, 1077, 2048, 7)]);
        own.list.close();
        // A list behind it that uses the buffers in other ways.
        let next = host.new_list().unwrap();
        let (out, out_data) = host.shared_buffer(1 << 16).unwrap();
        // SAFETY: an open list; live buffers.
        unsafe {
            next.list.CopyBufferRegion(&out, 0, &own.between, 1024, 4);
            next.list.CopyBufferRegion(&b, 4096, &a, 33, 100);
        }
        next.close();
        host.execute(&[&own.list, &next]);
        // With the debug layer (`VICTORY_D3D12_DEBUG=1`, diagnostics).
        assert_eq!(host.log_messages(), None);
        assert_eq!(a_bytes[2000..2100], was[33..133]);
        assert_eq!(a_bytes[33..133], was[2000..2100]);
        assert_eq!(b_bytes[77..84], was[5001..5008]);
        assert_eq!(b_bytes[1077..1084], was[5001..5008]);
        assert_eq!(b_bytes[4096..4196], was[2000..2100]);
        // SAFETY: a mapping of 64 KiB.
        assert_eq!(unsafe { std::slice::from_raw_parts(out_data, 4) }, &was[9..13]);
        assert!(b_bytes[..77].iter().all(|&x| x == 0xee));
        a_bytes[2000..2100].copy_from_slice(&was[2000..2100]);
        a_bytes[33..133].copy_from_slice(&was[33..133]);
        assert_eq!(a_bytes, &was[..]);
        // As the landing does: its next use records anew.
        POOL.lock().unwrap().push(own);
        let own = host.own_list(BETWEEN).unwrap();
        own.list.close();
    }

    /// With `VICTORY_CARD_STEPS_ASIDE`: the helper records the levels it is
    /// handed as this thread would have, and once it is waited for, the list
    /// is closed here and runs.
    #[test]
    fn the_helper_records_what_it_is_handed() {
        let Some(host) = host() else {
            return; // no host GPU
        };
        let (a, a_data) = host.shared_buffer(1 << 16).unwrap();
        let (b, b_data) = host.shared_buffer(1 << 16).unwrap();
        // SAFETY: mappings of 64 KiB.
        let (a_bytes, b_bytes) =
            unsafe { (std::slice::from_raw_parts_mut(a_data, 1 << 16), std::slice::from_raw_parts_mut(b_data, 1 << 16)) };
        for (i, (x, y)) in a_bytes.iter_mut().zip(b_bytes.iter_mut()).enumerate() {
            (*x, *y) = (i as u8 ^ (i >> 8) as u8, 0xee);
        }
        let was = a_bytes.to_vec();
        let own = host.own_list(2048 + 100).unwrap();
        // From `a` to `b`, and a level behind it of what it wrote.
        let levels = vec![
            (vec![(a.clone(), 33, 0, 100)], vec![(b.clone(), 77, 0, 100)]),
            (vec![(b.clone(), 77, 2048, 100)], vec![(b.clone(), 1077, 2048, 100)]),
        ];
        let recording = record_aside(Record { list: own.list.list.clone(), between: own.between.clone(), levels });
        recording.wait();
        drop(recording);
        own.list.close();
        host.execute(&[&own.list]);
        // With the debug layer (`VICTORY_D3D12_DEBUG=1`, diagnostics).
        assert_eq!(host.log_messages(), None);
        assert_eq!(b_bytes[77..177], was[33..133]);
        assert_eq!(b_bytes[1077..1177], was[33..133]);
        assert!(b_bytes[..77].iter().all(|&x| x == 0xee));
        assert_eq!(a_bytes, &was[..]);
        // As the landing does: closed, back to the pool.
        POOL.lock().unwrap().push(own);
    }

    /// A recording on the helper that goes without being done (it panicked)
    /// says so as its guard goes, so that the submitting thread stops the run
    /// (`fail`) instead of waiting for good; one done says done.
    #[test]
    fn a_recording_that_panics_says_so() {
        let ended: Ended = Arc::new((Mutex::new(None), std::sync::Condvar::new()));
        let told = Told { ended: ended.clone(), done: false };
        let helper = std::thread::spawn(move || {
            let _told = told;
            panic!("a recording that panics");
        });
        assert!(helper.join().is_err());
        assert_eq!(*ended.0.lock().unwrap_or_else(|e| e.into_inner()), Some(false));
        let ended: Ended = Arc::new((Mutex::new(None), std::sync::Condvar::new()));
        drop(Told { ended: ended.clone(), done: true });
        AsideRecording(ended).wait();
    }

    /// The whole way, in a process of its own with the relay on:
    /// `VICTORY_RELAY=2 VICTORY_CARD_STEPS=2 cargo test -p victory-gpu --lib
    /// card_steps -- --ignored --test-threads=1`. A flight's list writes
    /// part of what the next submission's copy reads, the title wrote the
    /// rest; the copy is done on the card behind the flight, and a second
    /// one reads what the first wrote. Title memory ends as on the CPU.
    #[test]
    #[ignore = "wants VICTORY_RELAY=2 VICTORY_CARD_STEPS=2 and a process of its own"]
    fn a_copy_behind_a_flight_reads_what_the_flight_wrote() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        const LEN: usize = 4 << 20;
        // Without it (`TEST_UNWATCHED=1`) the title's bytes cannot be put in
        // under a flight's writes: the flights that declared them are waited
        // for.
        let write_watch = if std::env::var_os("TEST_UNWATCHED").is_some() { 0 } else { 0x20_0000 };
        let Some(host) = host() else {
            return;
        };
        assert!(relay_exact() && stage() == 2, "set VICTORY_RELAY=2 VICTORY_CARD_STEPS=2");
        // Two title buffers: in the first a copy within it, from it into the
        // second, and back.
        let (title, start) = {
            // SAFETY: memory of our own, never freed.
            let base = unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT | write_watch, PAGE_READWRITE) }.cast::<u8>();
            assert!(!base.is_null());
            // SAFETY: `LEN` bytes just committed.
            (unsafe { std::slice::from_raw_parts_mut(base, LEN) }, base as usize)
        };
        const HALF: usize = LEN / 2;
        crate::shadow::register(0x1111, start as u64, HALF as u64);
        crate::shadow::register(0x2222, (start + HALF) as u64, HALF as u64);
        let first = crate::shadow::find(start as u64, 64).unwrap();
        let (slow_from, slow_to) = (host.uav_buffer(64 << 20).unwrap(), host.uav_buffer(64 << 20).unwrap());
        let before = DONE[1].load(Ordering::Relaxed);
        let mut lists = Vec::new();
        for round in 0..8usize {
            // The title writes; then a "shader" of a flight writes 300 bytes
            // of what the copy reads, behind some work.
            let seed = |i: usize| (i * 7 + round * 13 + i / 251) as u8;
            for (i, b) in title[4000..6000].iter_mut().enumerate() {
                *b = seed(i);
            }
            let (upload, data) = host.upload_buffer(4096).unwrap();
            for i in 0..300 {
                // SAFETY: inside the mapping.
                unsafe { data.add(i).write(0x80 | (round * 31 + i) as u8) };
            }
            let a = host.new_list().unwrap();
            first.refresh(&a, start as u64, HALF as u64);
            first.gpu_writes(&a, start as u64, HALF as u64);
            // SAFETY: an open list; live buffers.
            unsafe {
                for _ in 0..24 {
                    a.list.CopyBufferRegion(&slow_to, 0, &slow_from, 0, 64 << 20);
                }
                a.list.CopyBufferRegion(&first.buffer, 4500, &upload, 0, 300);
                a.list
                    .ResourceBarrier(&[transition(&first.buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
            }
            a.close();
            host.execute_own(&a);
            // With the flight in the air, beside what it writes.
            for (i, b) in title[5300..5400].iter_mut().enumerate() {
                *b = seed(1300 + i) ^ 0x5c;
            }
            // Thousands of runs of bytes of its own.
            for b in title[1_700_000..1_708_000].iter_mut().step_by(2) {
                *b = 1 + round as u8;
            }
            // Into the second buffer, and within the first.
            let b = host.new_list().unwrap();
            b.defer_copy((start + HALF + 100) as *mut u8, (start + 4001) as *const u8, 1500);
            b.defer_copy((start + 900_001) as *mut u8, (start + 4400) as *const u8, 777);
            b.defer_copy((start + HALF + 10_000) as *mut u8, (start + 1_700_000) as *const u8, 8000);
            // What depends on them: a copy of the first copy, upload memory
            // filled from that, and the first one's bytes copied over.
            b.defer_copy((start + 1_500_000) as *mut u8, (start + HALF + 600) as *const u8, 700);
            let (staging, staged) = b.upload(host, 4096).unwrap();
            b.defer_fill_buffer(&staging, staged, (start + 1_500_100) as *const u8, 500);
            b.defer_copy((start + HALF + 300) as *mut u8, (start + 8000) as *const u8, 64);
            b.close();
            host.execute_own(&b);
            // What the first wrote, read by the next submission.
            let c = host.new_list().unwrap();
            c.defer_copy((start + 1_200_000) as *mut u8, (start + HALF + 100) as *const u8, 1500);
            c.close();
            let number = host.execute_own(&c);
            settle_now(WHY_SYNC);
            assert!(FINISHED.load(Ordering::Acquire) >= number);
            let wanted: Vec<u8> = (0..2000)
                .map(|i| match i {
                    500..800 => 0x80 | (round * 31 + i - 500) as u8,
                    1300..1400 => seed(i) ^ 0x5c,
                    _ => seed(i),
                })
                .collect();
            assert!(title[4000..6000] == wanted[..], "what the flight wrote, round {round}");
            // (The copy over the first one's bytes came last.)
            let mut over = wanted[1..1501].to_vec();
            over[200..264].fill(0);
            assert!(title[HALF + 100..HALF + 1600] == over[..], "the copy to the other buffer, round {round}");
            assert!(title[1_500_000..1_500_700] == wanted[501..1201], "the copy behind a copy, round {round}");
            // SAFETY: the mapping, which the flight wrote and has landed.
            let staged = unsafe { std::slice::from_raw_parts(staged, 500) };
            assert!(staged == &wanted[601..1101], "the fill behind it, round {round}");
            assert!(title[900_001..900_778] == wanted[400..1177], "the copy within the buffer, round {round}");
            assert!(title[1_200_000..1_201_500] == over[..], "the copy of the copy, round {round}");
            assert!(title[HALF..HALF + 100].iter().all(|&x| x == 0));
            assert!(title[HALF + 1600..HALF + 10_000].iter().all(|&x| x == 0));
            assert!(title[HALF + 18_000..].iter().all(|&x| x == 0));
            let runs = &title[HALF + 10_000..HALF + 18_000];
            assert!(runs.chunks(2).all(|b| b == [1 + round as u8, 0]), "the runs, round {round}");
            a.keep(&upload);
            lists.extend([a, b, c]);
        }
        assert_eq!(host.log_messages(), None);
        let done = DONE[1].load(Ordering::Relaxed) - before;
        eprintln!("{done} of 48 copies were done on the card, {} submissions waited", DONE[3].load(Ordering::Relaxed));
        eprintln!("settles for title memory under shader writes: {}", LATE_STATS[WHY_STALE].load(Ordering::Relaxed));
        assert!(done >= 20, "only {done} copies were done on the card");
    }
}

#[cfg(test)]
mod stage12_forward_tests {
    use super::*;
    #[test]
    fn full_containment_only() {
        assert_eq!(forward_range((100,200),(300,400),310,40),Some(110));
        assert_eq!(forward_range((100,200),(300,400),300,100),Some(100));
        assert_eq!(forward_range((100,200),(300,400),390,11),None);
        assert_eq!(forward_range((100,200),(300,400),299,20),None);
        assert_eq!(forward_range((100,200),(150,250),170,20),None);
        assert_eq!(forward_range((100,200),(300,450),310,20),None);
        assert_eq!(forward_range((100,200),(300,400),310,0),None);
        assert_eq!(forward_range((100,200),(300,400),usize::MAX,1),None);
    }
    #[test]
    fn forwarding_preserves_relative_byte_offsets() {
        for n in 1..=32 {
            for offset in 0..32 {
                let result = forward_range((100,132),(200,232),200+offset,n);
                assert_eq!(result, (offset+n <= 32).then_some(100+offset));
            }
        }
    }
    #[test]
    fn direct_source_can_remove_a_placed_dependency() {
        let mut steps = [Does::Placed { dst: 1000, src: 2000, len: 256 },
            Does::Fill { src: 1064, len: 32, asked: true, to: true }];
        assert_eq!(plan(&steps, 2, true, &mut None), Err(BEHIND_PLACED));
        let at = forward_range((2000,2256),(1000,1256),1064,32).unwrap();
        steps[1] = Does::Fill { src: at, len: 32, asked: true, to: true };
        assert_eq!(plan(&steps,2,true,&mut None), Ok(vec![(1,0)]));
        assert!(placed_read_on_cpu(&steps,&[(2000,2256)]).is_none());
    }

}

#[cfg(test)]
mod stage13_scratch_tests {
    use super::*;
    #[test]
    fn exact_snapshot_slices_only() {
        assert_eq!(scratch_slice(1000,256,1016,32),Some(16));
        assert_eq!(scratch_slice(1000,256,1000,256),Some(0));
        assert_eq!(scratch_slice(1000,256,999,2),None);
        assert_eq!(scratch_slice(1000,256,1250,7),None);
        assert_eq!(scratch_slice(1000,256,1000,0),None);
        assert_eq!(scratch_slice(usize::MAX,8,usize::MAX,1),None);
    }
    #[test]
    fn snapshot_fill_no_longer_needs_a_gpu_prelude() {
        let placed = Does::Placed { dst: 1000, src: 2000, len: 256 };
        let fill = Does::Fill { src: 1016, len: 32, asked: true, to: true };
        assert_eq!(plan(&[placed,fill], 2, true, &mut None),Err(BEHIND_PLACED));
        let resolved = Does::Read { from:0, to:0, asked:false };
        assert_eq!(plan(&[placed,resolved], 2, true, &mut None),Ok(Vec::new()));
        assert!(placed_read_on_cpu(&[placed,resolved],&[(1000,1256)]).is_none());
        assert!(placed_read_on_cpu(&[placed,resolved,fill],&[(1000,1256)]).is_some());
    }
}

#[cfg(test)]
mod stage13_island_tests {
    use super::*;
    #[test]
    fn prefix_search_finds_exact_boundary() {
        for n in 0..=64 {
            for boundary in 0..=n {
                assert_eq!(ready_prefix(n, |i| i <= boundary), boundary);
            }
        }
    }
}

#[cfg(test)]
mod stage13_range_tests {
    use super::*;
    #[test]
    fn unrelated_writes_do_not_poison_a_disjoint_slice() {
        let shader = [(100,140), (160,180)];
        let copies = [(240,260)];
        assert!(!slice_conflict((140,160),(280,300),&shader,&copies));
        assert!(slice_conflict((139,160),(280,300),&shader,&copies));
        assert!(slice_conflict((140,160),(259,280),&shader,&copies));
    }
}

#[cfg(test)]
mod stage14_graph_tests {
    use super::*;
    #[test]
    fn stage14_graph_levels_match_pairwise_dependencies() {
        let mut seed = 101u64;
        for _ in 0..512 {
            let mut does = Vec::new();
            for _ in 0..128 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let a = 1+(seed >> 20) as usize % 256;
                let b = 1+(seed >> 36) as usize % 256;
                let len = 1+(seed >> 55) as usize % 16;
                does.push(if seed & 3 == 0 { Does::Copy { dst:b,src:a,len,asked:true } }
                    else { Does::Fill { src:a,len,asked:true,to:true } });
            }
            let order: Vec<_> = (0..does.len()).collect();
            let mut expected: Vec<(usize,u32)> = Vec::new();
            for i in order.iter().copied() {
                let (r,w) = reads_writes(&does[i]).unwrap();
                let level = expected.iter().filter_map(|&(j,l)| {
                    let (jr,jw) = reads_writes(&does[j]).unwrap();
                    (meet(jw,r)||meet(jw,w)||meet(jr,w)).then_some(l+1)
                }).max().unwrap_or(0);
                expected.push((i,level));
            }
            assert_eq!(graph_levels(&does,&order),expected);
        }
    }
    #[test]
    fn stage14_owner_index_includes_nested_ranges_and_appended_writes() {
        let mut writers = vec![Writer{shadow:None,from:10,to:100,copy:false}, Writer{shadow:None,from:20,to:21,copy:false},
            Writer{shadow:None,from:90,to:95,copy:true}];
        let index = OwnerIndex::new(&writers);
        writers.push(Writer{shadow:None,from:29,to:40,copy:true});
        for a in 1..110 { for b in a+1..111 {
            let mut actual: Vec<_> = index.overlapping(&writers,a,b).map(|w|(w.from,w.to)).collect();
            let mut expected: Vec<_> = writers.iter().filter(|w| meet((w.from,w.to),(a,b))).map(|w|(w.from,w.to)).collect();
            actual.sort_unstable(); expected.sort_unstable(); assert_eq!(actual,expected);
        }}
    }
}
