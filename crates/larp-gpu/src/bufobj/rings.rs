//! Diagnostics: the two rings whose write lock stays open while the render
//! side records and submits (147BE0328, 14AB56208).
//! At each open of their lock
//! (`gbuf_ring_lock_write` returned true, on the title's thread) and at each
//! list's first use of a member under its open lock (`crate::shadow`'s
//! owned use), the title's thread state is read as the ring functions read
//! it (`gbuf_ring_lock_write` 0x145121579..0x145121585: the flags byte of
//! the thread's title TLS block, `& 6`, choosing the snapshot count
//! `*0x14ABCE2A8` over the live count 0x14ABCE29C), with the counters and
//! the ring's own counter (ring+0x20: the counter, and the frame it last
//! advanced at). Counted by (ring, thread flags at the open, at the use),
//! the first few of each said with the title's chain and the ask.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use super::Object;
use crate::wcheap::RingWatch;
use crate::writers::{DEPTH, chain_text, title_chain, title_chain_within};

static WATCH: OnceLock<RingWatch> = OnceLock::new();

/// Where the thread state is (`crate::wcheap::watch_rings`).
pub(crate) fn watch(watch: RingWatch) {
    tracing::debug!(
        tls_index = ?watch.tls_index,
        flags_at = format_args!("{:#x}", watch.flags_at),
        flags_mask = format_args!("{:#x}", watch.flags_mask),
        live_counter = format_args!("{:#x}", watch.live_counter),
        snapshot_counter = format_args!("{:#x}", watch.snapshot_counter),
        "buffer objects: the watched rings' thread state is read from the title's TLS block in this slot of the TLS \
         array, and from these counters (diagnostics)"
    );
    let _ = WATCH.set(watch);
}

/// Whether `frame` lies in the title's image (`None`: not known).
pub(crate) fn in_title(frame: u64) -> Option<bool> {
    let w = WATCH.get()?;
    static TITLE: OnceLock<usize> = OnceLock::new();
    let title = *TITLE.get_or_init(|| crate::writers::module_of(w.live_counter));
    (title != 0).then(|| frame != 0 && crate::writers::module_of(frame as usize) == title)
}

/// A chain as the lines print it: said when it has no frame outside the
/// layer, or when its nearest frame is not in the title's image (a thread
/// of the layer's or the system's).
pub(crate) fn chain_words(chain: &[u64; DEPTH]) -> String {
    if chain[0] == 0 {
        "(no frame outside the layer)".to_owned()
    } else if in_title(chain[0]) == Some(false) {
        format!("(nearest frame not the title's) {}", chain_text(chain))
    } else {
        chain_text(chain)
    }
}

/// The calling thread's state as the ring functions read it; `None`: not
/// readable (no title TLS block, no hooks table).
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
struct State {
    /// The flags byte `& mask`.
    flags: Option<u8>,
    live: Option<u32>,
    snapshot: Option<u32>,
}

/// `T` at `at`, if `at` is not null.
fn read<T: Copy>(at: usize) -> Option<T> {
    // SAFETY: the callers pass the title's globals, the title's TLS block
    // of this thread and its TLS array, or a ring object of the title's,
    // each alive while the title runs.
    (at != 0).then(|| unsafe { (at as *const T).read_unaligned() })
}

fn state() -> State {
    let Some(w) = WATCH.get() else { return State::default() };
    let flags = w.tls_index.and_then(|index| {
        let array = tls_array();
        if array == 0 {
            return None;
        }
        let block: usize = read(array + 8 * index as usize)?;
        if block == 0 {
            return None;
        }
        read::<u8>(block + w.flags_at).map(|b| b & w.flags_mask)
    });
    let live = read::<u32>(w.live_counter);
    let snapshot = read::<usize>(w.snapshot_counter).and_then(read::<u32>);
    State { flags, live, snapshot }
}

/// This thread's TLS array (`TEB.ThreadLocalStoragePointer`).
#[cfg(target_arch = "x86_64")]
fn tls_array() -> usize {
    let array: usize;
    // SAFETY: reads the TEB field of the calling thread.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    array
}

#[cfg(not(target_arch = "x86_64"))]
fn tls_array() -> usize {
    0
}

fn flags_words(flags: Option<u8>) -> String {
    match flags {
        Some(f) => format!("flags {f:#x}"),
        None => "no title TLS block".to_owned(),
    }
}

fn number(n: Option<u32>) -> String {
    n.map_or_else(|| "?".to_owned(), |n| n.to_string())
}

/// The ring's own counter: the count, and the frame it advanced at.
fn counter_words(counter: Option<u64>) -> String {
    counter.map_or_else(|| "?".to_owned(), |c| format!("{} (advanced at frame {})", c as u32, c >> 32))
}

#[derive(Clone, Copy)]
struct Open {
    state: State,
    counter: u64,
}

struct Ring {
    /// Its global's offset in the image.
    name: usize,
    /// The ring object.
    ring: usize,
    /// The members' memory, `count` of them.
    members: [usize; 3],
    count: u8,
    /// The last open of each member.
    opens: [Option<Open>; 3],
}

static RINGS: Mutex<Vec<Ring>> = Mutex::new(Vec::new());
/// Opens by (ring, thread flags, live == snapshot).
static OPENS: Mutex<Option<HashMap<(usize, Option<u8>, bool), u64>>> = Mutex::new(None);
/// Uses by (ring, thread flags at the member's last open (`None`: no open
/// seen), at the use, whether the nearest frame outside the layer at the
/// use is the title's).
type UseKey = (usize, Option<Option<u8>>, Option<u8>, bool);
static USES: Mutex<Option<HashMap<UseKey, u64>>> = Mutex::new(None);

/// The first of each key said.
const SAY: u64 = 4;

fn ring_words(name: usize) -> String {
    format!("title+{name:#x}")
}

/// A write lock on the watched ring whose global is at image offset `name`
/// opened on this thread: `ring` the ring object, `member` the index of
/// the member locked (`None`: not one of `members`), `members` the memory
/// of its `count` members, `counter` its counter after the lock.
pub(crate) fn opened(name: usize, ring: usize, member: Option<u8>, members: [usize; 3], count: u8, counter: u64) {
    let state = state();
    let same = state.live.is_some() && state.live == state.snapshot;
    {
        let mut rings = RINGS.lock().unwrap_or_else(|e| e.into_inner());
        let at = match rings.iter().position(|r| r.name == name) {
            Some(at) => at,
            None => {
                rings.push(Ring { name, ring, members, count, opens: [None; 3] });
                rings.len() - 1
            }
        };
        let r = &mut rings[at];
        if r.members != members {
            r.opens = [None; 3];
        }
        (r.ring, r.members, r.count) = (ring, members, count);
        if let Some(m) = member {
            r.opens[m as usize] = Some(Open { state, counter });
        }
    }
    let times = {
        let mut opens = OPENS.lock().unwrap_or_else(|e| e.into_inner());
        let n = opens.get_or_insert_with(HashMap::new).entry((name, state.flags, same)).or_default();
        *n += 1;
        *n
    };
    if times <= SAY {
        let chain = title_chain();
        tracing::debug!(
            ring = ring_words(name),
            member = member.map_or_else(|| "?".to_owned(), |m| m.to_string()),
            member_memory = format_args!("{:#x}", member.map_or(0, |m| members[m as usize])),
            thread = flags_words(state.flags),
            live = number(state.live),
            snapshot = number(state.snapshot),
            ring_counter = counter_words(Some(counter)),
            opened_by = chain_words(&chain),
            "buffer objects: a write lock on a watched ring opened (the first {SAY} of each ring, thread flags and live \
             == snapshot; counted)"
        );
    }
}

/// A list's first use of `object` under an open write lock: an ask for
/// `asked` bytes at `address` (`kept` of them inside the object's copy),
/// made by `who`. Counted if it is a member of a watched ring.
pub(crate) fn used(object: &Object, address: u64, asked: u64, kept: u64, who: &str) {
    let found = {
        let rings = RINGS.lock().unwrap_or_else(|e| e.into_inner());
        rings.iter().find_map(|r| {
            r.members[..r.count as usize]
                .iter()
                .position(|&m| m == object.start)
                .map(|m| (r.name, r.ring, m, r.opens[m]))
        })
    };
    let Some((name, ring, member, open)) = found else { return };
    let state = state();
    let chain = title_chain_within::<48>();
    let title = in_title(chain[0]).unwrap_or(false);
    let times = {
        let mut uses = USES.lock().unwrap_or_else(|e| e.into_inner());
        let key = (name, open.map(|o| o.state.flags), state.flags, title);
        let n = uses.get_or_insert_with(HashMap::new).entry(key).or_default();
        *n += 1;
        *n
    };
    if times > SAY {
        return;
    }
    let now = read::<u64>(ring + 0x20);
    let (start, len) = (object.start as u64, object.len as u64);
    tracing::debug!(
        ring = ring_words(name),
        member,
        opened_thread = open.map_or_else(|| "no open seen".to_owned(), |o| flags_words(o.state.flags)),
        opened_live = number(open.and_then(|o| o.state.live)),
        opened_snapshot = number(open.and_then(|o| o.state.snapshot)),
        opened_ring_counter = counter_words(open.map(|o| o.counter)),
        thread = flags_words(state.flags),
        live = number(state.live),
        snapshot = number(state.snapshot),
        ring_counter = counter_words(now),
        address = format_args!("{address:#x}"),
        asked,
        kept,
        who,
        member_base = format_args!("{start:#x}"),
        member_width = len,
        offset = address.wrapping_sub(start),
        past_end = address + asked > start + len,
        asked_by = chain_words(&chain),
        "buffer objects: a list uses a watched ring's member under its open write lock (the first {SAY} of each ring \
         and thread flags at the open and at the use; counted)"
    );
}

/// The report line.
pub(crate) fn report() {
    let opens: Vec<String> = {
        let opens = OPENS.lock().unwrap_or_else(|e| e.into_inner());
        let mut rows: Vec<(&(usize, Option<u8>, bool), &u64)> = opens.iter().flatten().collect();
        rows.sort_by_key(|r| *r.0);
        rows.iter()
            .map(|((name, flags, same), n)| {
                format!(
                    "{} {}{} {n}",
                    ring_words(*name),
                    flags_words(*flags),
                    if *same { " live == snapshot" } else { "" }
                )
            })
            .collect()
    };
    let uses: Vec<String> = {
        let uses = USES.lock().unwrap_or_else(|e| e.into_inner());
        let mut rows: Vec<(&UseKey, &u64)> = uses.iter().flatten().collect();
        rows.sort_by_key(|r| *r.0);
        rows.iter()
            .map(|((name, opened, used, title), n)| {
                format!(
                    "{} opened {} used {}{} {n}",
                    ring_words(*name),
                    opened.map_or_else(|| "(no open seen)".to_owned(), flags_words),
                    flags_words(*used),
                    if *title { "" } else { " (nearest frame not the title's)" }
                )
            })
            .collect()
    };
    tracing::debug!(
        "  buffer objects, the watched rings since the start: write locks opened by (ring, thread flags, live == \
         snapshot): {}; lists' first uses of a member under its open write lock by (ring, thread flags at the open, at \
         the use, said when the nearest frame at the use is not the title's): {}",
        if opens.is_empty() { "none".to_owned() } else { opens.join(", ") },
        if uses.is_empty() { "none".to_owned() } else { uses.join(", ") },
    );
}
