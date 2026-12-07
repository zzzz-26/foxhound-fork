//! The loop report (diagnostics builds, `LARP_LOOP_REPORT=1`): which
//! translated loops end at the translator's iteration limit and not by
//! their own test (`larp_shader::emit::loop_report`).
//!
//! A translation made with the switch stores, where the limit stops a
//! lane, its program's hash and the loop header's console offset into a
//! buffer every view heap shows at one slot
//! (`larp_shader::emit::loop_report_slot`, [`show`]). The buffer lies in
//! memory the CPU maps: [`report`], with the diagnostics report, says each
//! loop the first time its entry is found, and clears what it read, so an
//! entry two loops share shows both in turn.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::host;
use crate::hostmem::Pool;

/// The buffer's dwords: four an entry.
const DWORDS: usize = larp_shader::emit::LOOP_REPORT_ENTRIES as usize * 4;

struct Made {
    buffer: ID3D12Resource,
    data: usize,
}

// SAFETY: D3D12 objects are free-threaded; `data` is a persistent mapping.
unsafe impl Send for Made {}
// SAFETY: as above.
unsafe impl Sync for Made {}

static MADE: OnceLock<Option<Made>> = OnceLock::new();

fn made() -> Option<&'static Made> {
    MADE.get_or_init(|| {
        let (buffer, data) = host()?.shared_buffer(Pool::Diagnostics, DWORDS as u64 * 4)?;
        crate::host::name(&buffer, || "loop report".into());
        tracing::debug!(
            slot = larp_shader::emit::loop_report_slot(),
            "loop report: translated loops stopped by the iteration limit are named (LARP_LOOP_REPORT)"
        );
        Some(Made { buffer, data: data as usize })
    })
    .as_ref()
}

/// Shows the report's buffer in view heap `heap` at the slot shaders store
/// through, if the switch is on and `first_dynamic`, the heap's first
/// dynamic slot, puts that slot where shaders know it.
pub(crate) fn show(heap: &crate::descriptor::host::HostHeap, first_dynamic: u32) {
    if !larp_shader::emit::loop_report() {
        return;
    }
    let slot = larp_shader::emit::loop_report_slot();
    if first_dynamic + 1 != slot {
        tracing::warn!(first_dynamic, slot, "loop report: not shown in a view heap whose slots lie elsewhere");
        return;
    }
    if let Some(made) = made() {
        heap.raw_uav_at(slot, &made.buffer, 0, DWORDS as u64 * 4);
    }
}

/// The loops found so far, by program and loop offset: the reports that
/// found each.
static FOUND: Mutex<BTreeMap<(u64, u32), u64>> = Mutex::new(BTreeMap::new());

/// Says the loops stopped by the limit since the last report.
pub(crate) fn report() {
    let Some(Some(made)) = MADE.get() else { return };
    let data = made.data as *mut u32;
    let mut found = FOUND.lock().unwrap_or_else(|e| e.into_inner());
    let (mut again, mut torn) = (0u64, 0u64);
    for entry in 0..DWORDS / 4 {
        // SAFETY: the mapping of DWORDS dwords. Shaders store into it while it is read and
        // cleared: an entry read or cleared in the middle of a store is told by its mark, and
        // its loop stores again on its next stop.
        let d: [u32; 4] = std::array::from_fn(|i| unsafe { data.add(entry * 4 + i).read_volatile() });
        if d == [0; 4] {
            continue;
        }
        for i in 0..4 {
            // SAFETY: as above.
            unsafe { data.add(entry * 4 + i).write_volatile(0) };
        }
        let Some((hash, offset)) = larp_shader::emit::loop_report_read(d) else {
            torn += 1;
            continue;
        };
        let reports = found.entry((hash, offset)).or_insert(0);
        *reports += 1;
        if *reports == 1 {
            tracing::warn!(
                hash = format_args!("{hash:016x}"),
                loop_at = format_args!("{offset:#x}"),
                "loop report: a translated loop was stopped by the iteration limit (said once per loop)"
            );
        } else {
            again += 1;
        }
    }
    let programs = found.keys().map(|k| k.0).collect::<std::collections::BTreeSet<_>>().len();
    tracing::debug!(
        loops = found.len(),
        programs,
        stopped_again = again,
        torn_entries = torn,
        "  loop report: loops stopped by the iteration limit since the start, their programs, those found again \
         since the last report, entries read in the middle of a store"
    );
}
