//! Diagnostics, `LARP_WATCH_PICKS`: what the view-heap slots a program
//! picks by an index hold when its draws are recorded, said when it changes.
//!
//! A program that picks a texture by an index it reads from memory (a
//! material's table of slot indices, reached through the view of the whole
//! graphics heap at an offset a root constant gives) names no view the
//! frame's listing shows, and a slot that is empty or shows another texture
//! for one frame leaves no trace. With the switch, each draw of the named
//! program reads the indices where the program reads them and asks the host
//! heap what each slot holds (`HostHeap::pick_key`, `describe_pick`); a line
//! is logged for a pick the first time it is seen and whenever its slot, the
//! view the slot was made from, the resource it holds, the view the title
//! has there or its texture's state changes. As at the recording of the
//! draw: a slot that waits for its texture's host copy is made at the
//! submission.
//!
//! `LARP_WATCH_PICKS=<hash>:u<n>:s<slot>+<dword>:<offset>[,<offset>...][:s<slot>+<dword>@<byte>]`
//! (numbers decimal):
//! - `<hash>`: the program (a prefix of its hash);
//! - `u<n>`: the user data whose value is the byte offset of the table of
//!   slot indices in the heap view;
//! - `s<slot>+<dword>`: the heap view, as the listing names it;
//! - the byte offsets in the table of the indices the program picks with;
//! - optionally a constant view or a buffer view and the byte in it of four
//!   floats, said when one of them is below 1 (a stipple the program kills
//!   pixels by).
//!
//! The glass, `b37565055f2f7d3b`: `b37565055f2f7d3b:u14:s0+672:0,4,20:s1+0@16`
//! (its first kill is of the pixels of each 2 x 2 quad whose float, of the
//! four at byte 16 of the buffer view at s1+0, is below 1).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// A view as the frame's listing names it: root parameter and dword.
pub(crate) type Named = (u8, u32);

/// The switch, parsed.
pub(crate) struct Watch {
    pub(crate) hash: String,
    pub(crate) user: u32,
    pub(crate) heap_view: Named,
    pub(crate) offsets: Vec<u32>,
    pub(crate) constants: Option<(Named, u32)>,
}

/// `s<slot>+<dword>`.
fn named(text: &str) -> Option<Named> {
    let (slot, dword) = text.strip_prefix('s')?.split_once('+')?;
    Some((slot.parse().ok()?, dword.parse().ok()?))
}

fn parse(text: &str) -> Option<Watch> {
    let mut parts = text.split(':');
    let hash = parts.next().filter(|h| !h.is_empty())?.to_ascii_lowercase();
    let user = parts.next()?.strip_prefix('u')?.parse().ok()?;
    let heap_view = named(parts.next()?)?;
    let offsets = parts.next()?.split(',').map(|o| o.parse().ok()).collect::<Option<Vec<u32>>>()?;
    let constants = match parts.next() {
        Some(c) => {
            let (view, byte) = c.split_once('@')?;
            Some((named(view)?, byte.parse().ok()?))
        }
        None => None,
    };
    (!offsets.is_empty() && parts.next().is_none()).then_some(Watch { hash, user, heap_view, offsets, constants })
}

/// The switch, if it is set and reads as one.
pub(crate) fn wanted() -> Option<&'static Watch> {
    static WANTED: OnceLock<Option<Watch>> = OnceLock::new();
    WANTED
        .get_or_init(|| {
            let text = std::env::var("LARP_WATCH_PICKS").ok()?;
            let watch = parse(text.trim());
            match &watch {
                Some(w) => tracing::debug!(
                    program = %w.hash,
                    user = w.user,
                    offsets = ?w.offsets,
                    "picks watch (LARP_WATCH_PICKS): the slots this program's draws pick by index, and what each \
                     holds at the draw's recording, are logged when they change"
                ),
                None => tracing::warn!(
                    text,
                    "LARP_WATCH_PICKS: is <hash>:u<n>:s<slot>+<dword>:<offset>[,<offset>...][:s<slot>+<dword>@<byte>] \
                     (numbers decimal): not watched"
                ),
            }
            watch
        })
        .as_ref()
}

/// A value of title memory at `at`, if it is readable.
pub(crate) fn peek<T: Copy + Default>(at: u64) -> Option<T> {
    if at == 0 {
        return None;
    }
    let mut v = T::default();
    // SAFETY: `v` is plain data of that many bytes.
    let bytes = unsafe { std::slice::from_raw_parts_mut((&raw mut v).cast::<u8>(), size_of::<T>()) };
    crate::host::read_title(at as *const u8, bytes).then_some(v)
}

/// What a pick was at its last sight: the slot's index and
/// `HostHeap::pick_key` of it.
type Seen = (u32, (u64, usize, u64, u8));

/// Per table of indices (its title address) and offset in it.
static PICKS: Mutex<Option<HashMap<(u64, u32), Seen>>> = Mutex::new(None);
/// Per table of indices: the floats last said.
static FLOATS: Mutex<Option<HashMap<u64, [u32; 4]>>> = Mutex::new(None);

/// Lines said, and the most that are.
static SAID: AtomicU64 = AtomicU64::new(0);
const MOST: u64 = 20_000;

/// Whether another line may be said (the last one says they end).
fn may_say() -> bool {
    let n = SAID.fetch_add(1, Relaxed);
    if n == MOST {
        tracing::debug!("picks watch: {MOST} lines said, no more");
    }
    n < MOST
}

/// The pick at byte `offset` of the table at `table` names slot `slot`,
/// which is `key` now: whether that is new or changed (it is then said,
/// [`say_pick`]).
pub(crate) fn pick_changed(table: u64, offset: u32, slot: u32, key: (u64, usize, u64, u8)) -> bool {
    let mut picks = PICKS.lock().unwrap_or_else(|e| e.into_inner());
    picks.get_or_insert_with(HashMap::new).insert((table, offset), (slot, key)) != Some((slot, key))
}

/// A changed pick ([`pick_changed`]), with what its slot holds.
pub(crate) fn say_pick(program: &str, table: u64, offset: u32, slot: u32, holds: &str) {
    if may_say() {
        tracing::debug!(
            frame = crate::frame::current(),
            presented = crate::queue::presented(),
            program,
            table = format_args!("{table:#x}"),
            offset,
            slot,
            "picks watch: {holds}"
        );
    }
}

/// The four floats of the draw's constants for the table at `table`: said
/// when one is below 1 and they are not those last said for it, and when
/// they are all 1 or more again.
pub(crate) fn floats(program: &str, table: u64, values: [f32; 4]) {
    let bits = values.map(f32::to_bits);
    let below = values.iter().any(|v| !(*v >= 1.0));
    let mut said = FLOATS.lock().unwrap_or_else(|e| e.into_inner());
    let said = said.get_or_insert_with(HashMap::new);
    let changed = match (below, said.get(&table)) {
        (true, was) => was != Some(&bits),
        (false, was) => was.is_some(),
    };
    if !changed {
        return;
    }
    if below {
        said.insert(table, bits);
    } else {
        said.remove(&table);
    }
    if may_say() {
        tracing::debug!(
            frame = crate::frame::current(),
            presented = crate::queue::presented(),
            program,
            table = format_args!("{table:#x}"),
            "picks watch: the draw's four floats are {values:?}{}",
            if below { " (one below 1)" } else { " (all 1 or more again)" }
        );
    }
}
