//! Diagnostics: placed texture views that draws read as null.
//!
//! A placed texture view (device 0x230, no resource object) gets its host
//! view from the registry of `crate::texevents`, or at an object's memory
//! from the resource `crate::resource::texture_at` makes for it. Either can
//! leave the host slot null. Counted here per stage bind (a draw's or a
//! dispatch's stage whose tables are made): the table entries it reads
//! that hold such a view made null, by why and by the stage's program
//! (named by its hash, as the drop lines name them), the first few logged
//! in full. Buffer views read as null are counted the same way, by their
//! own reasons, on a line of their own, and so are the buffer views stages
//! read through raw handles that are structured on the host ([`MISMATCH`]).
//! Apart from the reads: the buffer views made, by how, and those made
//! null, by the path that made them and why, on every path (the title
//! slots as the title writes them, the title slots made for a draw, the
//! views of a stage's lists, root views).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::descriptor::View;

/// Why a placed texture view's host slot reads nothing (0: it does not).
/// Registry: no entry at the address; an entry of another description;
/// the view names address 0 (a mip slot's texture before its levels); the
/// host refuses the view (levels, slices, format). Made, but its texture's
/// first copy is not drained yet (it is before the list runs). At an
/// object's memory: no resource made at the address; the resource has no host texture; the
/// host refuses the view. Registry again: a view of a mip handle with no
/// texture yet (its creation view, `crate::mips`), null until the title's
/// next view write for it (no draw is to read it before then).
pub(crate) const NO_ENTRY: u8 = 1;
pub(crate) const OTHER_DESC: u8 = 2;
pub(crate) const NO_MEMORY: u8 = 3;
pub(crate) const REFUSED: u8 = 4;
pub(crate) const NOT_FILLED: u8 = 5;
pub(crate) const OLD_NO_RESOURCE: u8 = 6;
pub(crate) const OLD_NO_HOST: u8 = 7;
pub(crate) const OLD_REFUSED: u8 = 8;
pub(crate) const CREATION: u8 = 9;
/// Buffer views' whys from here on (`crate::descriptor::host::buffer_null`).
const BUF_FIRST: u8 = crate::descriptor::host::buffer_null::NO_COPY;
/// Not null: a structured view whose bytes do not start on 16 of its host
/// copy, made structured. Translated shaders read untyped buffers through
/// raw handles, and D3D12 leaves a raw read through a structured view
/// undefined. None is made so: such a view is made raw from
/// the 16 bytes at or below its start (`crate::descriptor::host`
/// `raw_window`); the count says so.
pub(crate) const MISMATCH: u8 = crate::descriptor::host::buffer_null::STRUCTURED_OFF_16;
const REASONS: usize = 21;
const NAMES: [&str; REASONS] = [
    "",
    "no entry",
    "another description",
    "no memory (address 0)",
    "refused by the host",
    "made, its texture not yet copied",
    "at an object's memory: no resource",
    "at an object's memory: no host texture",
    "at an object's memory: refused by the host",
    "a mip handle's view before its texture (its creation view)",
    "no host copy",
    "not on an element of its copy (a buffer of its own)",
    "not on an element, no buffer on the grid",
    "typeless, channels under 32 bits",
    "no elements",
    "no element inside its copy",
    "raw, refused by the host",
    "refused by the host (format, stride)",
    "unordered, copy not writable",
    "structured, not on 16 bytes (read raw)",
    "root view not on 16 bytes, its program adds no bias",
];

/// The path that makes a buffer view ([`path`]): a title slot as the title
/// writes it (device calls, copies of descriptors); a title slot made for
/// a draw (its tables, and the whole heap for programs that pick buffers
/// by an index they compute); a view of a stage's lists (staged, or a
/// list's single slot); a root view.
pub(crate) const PATH_WRITTEN: u8 = 0;
pub(crate) const PATH_DRAW: u8 = 1;
pub(crate) const PATH_LIST: u8 = 2;
pub(crate) const PATH_ROOT: u8 = 3;
const PATHS: usize = 4;
const PATH_NAMES: [&str; PATHS] = [
    "title slots as written",
    "title slots made for a draw",
    "views of lists",
    "root views",
];
/// Buffer views made null since the last line, by path and why.
static MADE_NULL: [[AtomicU64; REASONS]; PATHS] = [const { [const { AtomicU64::new(0) }; REASONS] }; PATHS];

thread_local! {
    /// Why the last placed texture view this thread made reads nothing.
    static MADE: Cell<u8> = const { Cell::new(0) };
    /// The null entries of the stage bind this thread records.
    static STAGE: RefCell<Vec<Seen>> = const { RefCell::new(Vec::new()) };
    /// The null buffer entries of that stage bind, by why.
    static BUFFER_STAGE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    /// Its entries read raw through a structured view ([`MISMATCH`]).
    static MISMATCH_STAGE: Cell<u64> = const { Cell::new(0) };
    /// The path making views on this thread ([`PATH_WRITTEN`] and the others).
    static PATH: Cell<u8> = const { Cell::new(PATH_WRITTEN) };
}

/// A table entry of a stage bind that reads a null placed texture view.
struct Seen {
    why: u8,
    /// Root parameter and the entry's dword offset in the table.
    slot: u8,
    offset: u32,
    view: View,
}

/// The view being made reads nothing for `why` (0: it reads its texture).
pub(crate) fn made(why: u8) {
    MADE.set(why);
}

/// The buffer view being made reads nothing for `why` (one of
/// `crate::descriptor::host::buffer_null`): as [`made`], and counted for
/// the path making it ([`path`]).
pub(crate) fn made_null(why: u8) {
    MADE.set(why);
    let path = usize::from(PATH.get()).min(PATHS - 1);
    MADE_NULL[path][usize::from(why).min(REASONS - 1)].fetch_add(1, Relaxed);
}

/// The views this thread makes from here on are made by `path`.
pub(crate) fn path(path: u8) {
    PATH.set(path);
}

/// Before making a view whose outcome [`last`] is asked for.
pub(crate) fn clear() {
    MADE.set(0);
}

/// Why the view made since [`clear`] reads nothing (0: it does, or none was
/// made).
pub(crate) fn last() -> u8 {
    MADE.get()
}

/// `why` if it is a buffer view's ([`BUF_FIRST`] and after), else 0: the
/// list path notes only buffer views (placed textures read through lists
/// are not counted here).
pub(crate) fn buffer_why(why: u8) -> u8 {
    if why >= BUF_FIRST { why } else { 0 }
}

/// The words for why `why` ([`NO_ENTRY`] and the others).
pub(crate) fn name(why: u8) -> &'static str {
    NAMES.get(usize::from(why)).copied().unwrap_or("an unknown reason")
}

/// The stage bind about to make its tables.
pub(crate) fn begin() {
    STAGE.with_borrow_mut(Vec::clear);
    BUFFER_STAGE.with_borrow_mut(Vec::clear);
    MISMATCH_STAGE.set(0);
}

/// A table entry of the stage bind (root parameter `slot`, dword `offset`)
/// holds `view`, whose host slot reads nothing for `why` (0: nothing to
/// count).
///
/// A buffer view's why ([`BUF_FIRST`] and after) is counted apart from
/// textures' ([`buffer_line`]), for buffer views of title slots and of
/// lists alike.
pub(crate) fn note(why: u8, slot: u8, offset: u32, view: &View) {
    if why == MISMATCH {
        MISMATCH_STAGE.set(MISMATCH_STAGE.get() + 1);
        return;
    }
    if why >= BUF_FIRST {
        BUFFER_STAGE.with_borrow_mut(|s| s.push(why));
        return;
    }
    if why == 0 || !matches!(view, View::Placed(false, r, _) if r[0] != 1) {
        return;
    }
    STAGE.with_borrow_mut(|s| {
        if s.len() < 64 {
            s.push(Seen { why, slot, offset, view: view.clone() });
        }
    });
}

#[derive(Default)]
struct Totals {
    /// Entries, and stage binds with at least one, by why.
    entries: [u64; REASONS],
    binds: [u64; REASONS],
    /// Entries by program (stage and hash), by why; since the last line.
    programs: HashMap<String, [u64; REASONS]>,
    /// Lines logged in full, in all and per program (since the start).
    logged: u64,
    logged_by: HashMap<String, u64>,
}

static TOTALS: Mutex<Option<Totals>> = Mutex::new(None);
/// [`TOTALS`] of buffer views.
static BUFFER_TOTALS: Mutex<Option<Totals>> = Mutex::new(None);
/// Entries read raw through a structured view ([`MISMATCH`]), by program,
/// and root views made null, by program and why; since the last line.
static MISMATCH_TOTALS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);
static ROOT_TOTALS: Mutex<Option<HashMap<String, [u64; REASONS]>>> = Mutex::new(None);

/// Typed buffer views made, since the last line: not on an element of
/// their copy, made on a buffer of the same bytes on the grid
/// (`crate::shadow::Shadow::on_element`), all, then of 12-byte elements; typeless
/// typed views made as their float format.
pub(crate) static BUFFER_MADE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
pub(crate) const MADE_ON_GRID: usize = 0;
pub(crate) const MADE_ON_GRID_12: usize = 1;
pub(crate) const MADE_AS_FLOAT: usize = 2;
/// Buffer views made (not null) since the last line, shader views and
/// unordered access views, by how: a structured view as a raw view from
/// the 16 bytes at or below its bytes, by the bytes it begins early (0, 4,
/// 8, 12: `crate::descriptor::host` `raw_window`), and the title's raw view
/// likewise; a structured view left structured as its bytes do not start
/// on 16 ([`MISMATCH`]; none is, any start on 4 is made raw); one left
/// structured for its stride or size; a typed view.
pub(crate) static BUFFER_HOW: [[AtomicU64; HOWS]; 2] = [const { [const { AtomicU64::new(0) }; HOWS] }; 2];
/// The first of four, by shift / 4.
pub(crate) const HOW_STRUCTURED_RAW: usize = 0;
/// The first of four, by shift / 4.
pub(crate) const HOW_RAW: usize = 4;
pub(crate) const HOW_STRUCTURED_OFF_16: usize = 8;
pub(crate) const HOW_STRUCTURED_OTHER: usize = 9;
pub(crate) const HOW_TYPED: usize = 10;
const HOWS: usize = 11;
const HOW_NAMES: [&str; HOWS] = [
    "structured as raw, shift 0",
    "structured as raw, shift 4",
    "structured as raw, shift 8",
    "structured as raw, shift 12",
    "the title's raw, shift 0",
    "the title's raw, shift 4",
    "the title's raw, shift 8",
    "the title's raw, shift 12",
    "structured, not on 16 bytes",
    "structured (stride or size)",
    "typed",
];

/// A view the stage bind of `stage`'s program `hash` binds as a root view
/// was made null now (the outcome since [`clear`]): counted for the
/// program.
pub(crate) fn root_made(stage: &str, hash: &str) {
    let why = MADE.get();
    if why < BUF_FIRST {
        return;
    }
    let mut t = ROOT_TOTALS.lock().unwrap_or_else(|e| e.into_inner());
    t.get_or_insert_with(HashMap::new).entry(format!("{stage} {hash}")).or_default()
        [usize::from(why).min(REASONS - 1)] += 1;
}
/// Stage binds counted, for the line's denominator.
static BINDS: AtomicU64 = AtomicU64::new(0);

/// The stage bind's tables are made: its null entries are counted for
/// `stage`'s program `hash`.
pub(crate) fn end(stage: &str, hash: &str) {
    BINDS.fetch_add(1, Relaxed);
    let mismatched = MISMATCH_STAGE.replace(0);
    if mismatched > 0 {
        let mut t = MISMATCH_TOTALS.lock().unwrap_or_else(|e| e.into_inner());
        *t.get_or_insert_with(HashMap::new).entry(format!("{stage} {hash}")).or_default() += mismatched;
    }
    let buffers = BUFFER_STAGE.with_borrow_mut(std::mem::take);
    if !buffers.is_empty() {
        let mut t = BUFFER_TOTALS.lock().unwrap_or_else(|e| e.into_inner());
        let t = t.get_or_insert_with(Totals::default);
        let counts = t.programs.entry(format!("{stage} {hash}")).or_default();
        let mut any = [false; REASONS];
        for &why in &buffers {
            let why = usize::from(why).min(REASONS - 1);
            counts[why] += 1;
            t.entries[why] += 1;
            any[why] = true;
        }
        for (why, hit) in any.into_iter().enumerate() {
            t.binds[why] += u64::from(hit);
        }
    }
    let seen = STAGE.with_borrow_mut(std::mem::take);
    if seen.is_empty() {
        return;
    }
    const LOGGED: u64 = 64;
    const LOGGED_EACH: u64 = 3;
    let program = format!("{stage} {hash}");
    let mut t = TOTALS.lock().unwrap_or_else(|e| e.into_inner());
    let t = t.get_or_insert_with(Totals::default);
    let mut any = [false; REASONS];
    let counts = t.programs.entry(program.clone()).or_default();
    for s in &seen {
        let why = usize::from(s.why).min(REASONS - 1);
        counts[why] += 1;
        any[why] = true;
    }
    for (why, s) in seen.iter().map(|s| (usize::from(s.why).min(REASONS - 1), s)) {
        t.entries[why] += 1;
        let each = t.logged_by.entry(program.clone()).or_default();
        if t.logged < LOGGED && *each < LOGGED_EACH {
            t.logged += 1;
            *each += 1;
            if let View::Placed(_, resource, desc) = &s.view {
                tracing::warn!(
                    program = %program,
                    root = s.slot,
                    offset = s.offset,
                    why = NAMES[why],
                    address = format_args!("{:#x}", u64::from(desc[10]) | u64::from(desc[11]) << 32),
                    view = ?&desc[..10],
                    resource = ?resource,
                    "placed texture view: a draw reads one made null"
                );
            }
        }
    }
    for (why, hit) in any.into_iter().enumerate() {
        t.binds[why] += u64::from(hit);
    }
}

/// The line, per frame (in every report).
pub(crate) fn line(frames: f64) {
    let binds = BINDS.swap(0, Relaxed) as f64 / frames;
    let (entries, stage_binds, mut programs) = {
        let mut t = TOTALS.lock().unwrap_or_else(|e| e.into_inner());
        let t = t.get_or_insert_with(Totals::default);
        (
            std::mem::take(&mut t.entries),
            std::mem::take(&mut t.binds),
            std::mem::take(&mut t.programs).into_iter().collect::<Vec<_>>(),
        )
    };
    let by_why = |n: &[u64; REASONS], per: f64| -> String {
        (1..REASONS)
            .filter(|&i| n[i] > 0)
            .map(|i| format!("{} {:.1}", NAMES[i], n[i] as f64 / per))
            .collect::<Vec<_>>()
            .join(", ")
    };
    programs.sort_unstable_by(|a, b| b.1.iter().sum::<u64>().cmp(&a.1.iter().sum::<u64>()).then_with(|| a.0.cmp(&b.0)));
    let top: Vec<String> = programs
        .iter()
        .take(16)
        .map(|(p, n)| format!("{p}: {}", by_why(n, frames)))
        .collect();
    tracing::debug!(
        "  placed texture views draws read as null, per frame ({binds:.0} stage binds): entries by why [{}]; stage \
         binds with one, by why [{}]; by program, most first ({} programs) [{}]",
        by_why(&entries, frames),
        by_why(&stage_binds, frames),
        programs.len(),
        top.join("; "),
    );
    let (entries, stage_binds, mut programs) = {
        let mut t = BUFFER_TOTALS.lock().unwrap_or_else(|e| e.into_inner());
        let t = t.get_or_insert_with(Totals::default);
        (
            std::mem::take(&mut t.entries),
            std::mem::take(&mut t.binds),
            std::mem::take(&mut t.programs).into_iter().collect::<Vec<_>>(),
        )
    };
    programs.sort_unstable_by(|a, b| b.1.iter().sum::<u64>().cmp(&a.1.iter().sum::<u64>()).then_with(|| a.0.cmp(&b.0)));
    let top: Vec<String> = programs
        .iter()
        .take(16)
        .map(|(p, n)| format!("{p}: {}", by_why(n, frames)))
        .collect();
    let made = BUFFER_MADE.each_ref().map(|n| n.swap(0, Relaxed) as f64 / frames);
    tracing::debug!(
        "  buffer views stages read as null, per frame: entries by why [{}]; stage binds with one, by why [{}]; by \
         program, most first ({} programs) [{}]; typed views not on an element of their copy made on a buffer on its \
         grid {:.1} ({:.1} of 12-byte elements), typeless typed views made as their float format {:.1}",
        by_why(&entries, frames),
        by_why(&stage_binds, frames),
        programs.len(),
        top.join("; "),
        made[MADE_ON_GRID],
        made[MADE_ON_GRID_12],
        made[MADE_AS_FLOAT],
    );
    let mut mismatched: Vec<(String, u64)> = {
        let mut t = MISMATCH_TOTALS.lock().unwrap_or_else(|e| e.into_inner());
        t.get_or_insert_with(HashMap::new).drain().collect()
    };
    mismatched.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let entries: u64 = mismatched.iter().map(|m| m.1).sum();
    let top: Vec<String> = mismatched
        .iter()
        .take(16)
        .map(|(p, n)| format!("{p}: {:.1}", *n as f64 / frames))
        .collect();
    tracing::debug!(
        "  buffer views stages read raw through a structured view not on 16 bytes, per frame: entries {:.1}; by \
         program, most first ({} programs) [{}]",
        entries as f64 / frames,
        mismatched.len(),
        top.join("; "),
    );
    let how = |unordered: usize| -> String {
        (0..HOWS)
            .map(|i| format!("{} {:.1}", HOW_NAMES[i], BUFFER_HOW[unordered][i].swap(0, Relaxed) as f64 / frames))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let (shader, unordered) = (how(0), how(1));
    let nulls: Vec<String> = (0..PATHS)
        .map(|p| {
            let n = MADE_NULL[p].each_ref().map(|n| n.swap(0, Relaxed));
            format!("{} [{}]", PATH_NAMES[p], by_why(&n, frames))
        })
        .collect();
    let mut roots: Vec<(String, [u64; REASONS])> = {
        let mut t = ROOT_TOTALS.lock().unwrap_or_else(|e| e.into_inner());
        t.get_or_insert_with(HashMap::new).drain().collect()
    };
    roots.sort_unstable_by(|a, b| b.1.iter().sum::<u64>().cmp(&a.1.iter().sum::<u64>()).then_with(|| a.0.cmp(&b.0)));
    let top: Vec<String> = roots
        .iter()
        .take(16)
        .map(|(p, n)| format!("{p}: {}", by_why(n, frames)))
        .collect();
    tracing::debug!(
        "  buffer views made per frame, by how: shader views [{shader}]; unordered access views [{unordered}]; made \
         null, by path and why: {}; root views made null, by program ({} programs) [{}]",
        nulls.join("; "),
        roots.len(),
        top.join("; "),
    );
}
