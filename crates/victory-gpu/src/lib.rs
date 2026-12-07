//! D3D12.X on host D3D12.
//!
//! D3D12.X records commands from code inlined into the title, which writes
//! packets into the command list while its put pointer is below a limit and
//! calls the list's method otherwise. Our lists keep the limits at zero, so
//! every command arrives here as a call, to be run on host D3D12. The
//! title's GPU addresses are CPU addresses (console memory is unified).
//!
//! [`device`] is the device object titles create, [`dxgi`] its adapter side,
//! [`resource`] heaps and resources, [`fence`] fences, [`queue`] command
//! queues, [`list`] command allocators and lists, [`descriptor`]
//! descriptor heaps, [`root`] root signatures, [`query`] query heaps,
//! [`signature`] command signatures, [`pipeline`] pipeline states,
//! [`frame`] frame pacing, [`object`] what all console graphics objects
//! share, [`console`] which console model the title sees. Planned:
//! `present` (swap chain).

#[cfg(windows)]
mod ahead;
#[cfg(any(windows, test))]
pub mod heapfeed_audit;
#[cfg(any(windows, test))]
pub mod lifecycle64;
#[cfg(windows)]
pub mod wc65;
#[cfg(windows)]
pub mod final68;
#[cfg(windows)]
mod heapfeed;
#[cfg(windows)]
mod byteviews;
/// Compatibility-layer writes that have completed (not a pre-write notice).
#[cfg(windows)]
pub fn stage55_layer_wrote(at: usize, len: usize) { lifecycle64::invalidate(at,len); heapfeed::written(at,len); }
#[cfg(any(windows, test))]
mod memory_admission;
#[cfg(windows)]
mod pooled;
mod ambient;
#[cfg(all(windows, feature = "diagnostics"))]
mod capture;
#[cfg(windows)]
mod compose;
pub(crate) mod shader_sources;
#[cfg(windows)]
pub(crate) mod shaders;
pub mod console;
#[cfg(all(windows, feature = "diagnostics"))]
mod copystat;
#[cfg(all(windows, feature = "diagnostics"))]
mod faultbook;
#[cfg(windows)]
mod cores;
pub mod descriptor;
pub mod device;
#[cfg(windows)]
mod draw;
pub mod dxgi;
#[cfg(windows)]
pub mod external;
pub mod fence;
#[cfg(windows)]
pub(crate) mod fetchmem;
pub mod frame;
#[cfg(all(windows, feature = "diagnostics"))]
mod book;
#[cfg(windows)]
mod heap;
#[cfg(windows)]
mod heap_marks;
#[cfg(windows)]
mod host;
#[cfg(windows)]
pub mod hdr;
/// Hardware ray tracing (`VICTORY_HW_RT=1`, off).
pub mod hwrt;
#[cfg(windows)]
mod indirect;
#[cfg(windows)]
mod inplace;
#[cfg(windows)]
mod port;
#[cfg(windows)]
mod land;
pub mod list;
pub mod object;
pub mod pipeline;
#[cfg(windows)]
mod picked;
#[cfg(windows)]
mod pool;
#[cfg(all(windows, feature = "diagnostics"))]
mod popwatch;
#[cfg(windows)]
mod primitive;
pub mod query;
pub mod queue;
#[cfg(all(windows, feature = "diagnostics"))]
pub mod replay;
#[cfg(windows)]
mod residency;
mod idle_pool;
#[cfg(windows)]
mod idle_release;
mod write_ranges;
#[cfg(any(windows, test))]
mod hot_ranges;
#[cfg(any(windows, test))]
mod card_jobs;
#[cfg(test)]
mod hot_ranges_baseline;
#[cfg(any(windows, test))]
mod submission_batch;
pub mod resource;
pub mod root;
#[cfg(windows)]
mod safecopy;
#[cfg(windows)]
mod sampler;
#[cfg(windows)]
pub mod shader_cache;
#[cfg(windows)]
mod memory;
#[cfg(windows)]
mod shadow;
#[cfg(windows)]
mod tiles;
#[cfg(windows)]
mod tilepool;
mod title;
pub mod signature;
#[cfg(windows)]
pub mod streamline;
mod switch;
#[cfg(all(windows, feature = "diagnostics"))]
mod ab;
#[cfg(windows)]
mod tdr;
#[cfg(windows)]
mod texture;
pub mod timeline;
#[cfg(windows)]
pub mod titlewrite;
#[cfg(windows)]
mod upload;
#[cfg(windows)]
mod watch;
#[cfg(windows)]
mod texback;

#[cfg(windows)]
pub use host::on_failure;
/// Reserves the address space for memory shaders read by address; call it
/// first thing, before the process's other allocations can fill [4 GiB, 2^37).
#[cfg(windows)]
pub use upload::reserve_space as reserve_upload_space;

/// Whether `switch` is on now, if it is one of those `VICTORY_AB` turns on and
/// off while the title runs (`ab`).
#[cfg(all(windows, feature = "diagnostics"))]
pub fn switched(switch: &str) -> Option<bool> {
    ab::pick(switch)
}

/// What the frame is at (`copystat::phase`), for the sampling profiler.
#[cfg(all(windows, feature = "diagnostics"))]
pub fn frame_phase() -> u32 {
    copystat::phase()
}

/// Frames the title has begun (its frame waits that ended), for logs.
pub fn frames_begun() -> u64 {
    frame::current()
}
/// How many slots that shaders pick by index hold a view of a placed
/// texture with bytes in title memory `[at, at + len)` now (for the runtime's
/// streaming lines; takes the locks of the heaps' spans, nothing else).
#[cfg(windows)]
pub fn texture_slots_holding(at: usize, len: usize) -> usize {
    descriptor::host::slots_holding(at as u64, at.saturating_add(len) as u64)
}
#[cfg(windows)]
pub use inplace::{title_memory_freeing, title_memory_section, title_memory_section_gone, title_memory_view};
#[cfg(windows)]
pub use shadow::{
    card_may_have_written, gpu_readonly_noted, title_memory_gpu_readonly, title_memory_gpu_writable,
    title_memory_write_combined,
};
#[cfg(windows)]
pub use shadow::reserve_watched;
#[cfg(windows)]
pub use watch::{
    SoftViews, free_guest_pages, kernel_writing, soft_view_guards, title_memory_allocated, title_memory_decommitted, title_memory_freed,
    title_memory_freeing_span, title_memory_made_real,
    title_memory_protecting, title_memory_reading, title_memory_notes_gathered, title_memory_remapped, title_memory_remapping,
    title_memory_splitting, title_memory_unmapping,
    title_memory_written, use_lazy_views, use_soft_views, writing as kernel_will_write,
};

/// What of the lock file the translator's fingerprint takes (`build.rs`), here for its tests.
#[cfg(test)]
#[path = "../lockfile.rs"]
mod lockfile;

#[cfg(test)]
mod lockfile_tests {
    const LOCK: &str = r#"
[[package]]
name = "victory-shader"
version = "0.1.0"
dependencies = [
 "thiserror",
 "zlib-rs",
]

[[package]]
name = "thiserror"
version = "2.0.1"
checksum = "aa"
dependencies = [
 "thiserror-impl",
]

[[package]]
name = "thiserror-impl"
version = "2.0.1"
checksum = "bb"

[[package]]
name = "zlib-rs"
version = "0.4.0"
checksum = "cc"

[[package]]
name = "victory-core"
version = "0.1.0"
dependencies = [
 "anyhow",
]

[[package]]
name = "anyhow"
version = "1.0.0"
checksum = "dd"
"#;

    /// The translator's packages, however deep, and nothing else.
    #[test]
    fn only_the_translators_packages_count() {
        let got = super::lockfile::built_from(LOCK, "victory-shader");
        assert_eq!(got, "thiserror 2.0.1 aa
thiserror-impl 2.0.1 bb
victory-shader 0.1.0 
zlib-rs 0.4.0 cc");
    }

    /// A dependency added to another crate, or another crate's dependency changed, leaves the
    /// translator's packages as they were; a change of one of them does not.
    #[test]
    fn another_crates_dependencies_do_not_count() {
        let before = super::lockfile::built_from(LOCK, "victory-shader");
        let added = LOCK.replace(" \"anyhow\",
", " \"anyhow\",
 \"victory-shader\",
").replace("checksum = \"dd\"", "checksum = \"ee\"");
        assert_ne!(added, LOCK);
        assert_eq!(super::lockfile::built_from(&added, "victory-shader"), before);
        let changed = LOCK.replace("checksum = \"cc\"", "checksum = \"ff\"");
        assert_ne!(super::lockfile::built_from(&changed, "victory-shader"), before);
    }
}
