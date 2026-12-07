//! Ordered materialization of the reads and writes in one command list.
use super::*;

impl HostList {
    /// Runs the list's submission-time steps; refreshes go into `batch`
    /// (the title's big buffers, a 174 MB one among them, are read by most
    /// lists of a submission, through many ranges). Copies and fills that
    /// `taken` names (by their place) are left out: they are done on the
    /// card ([`card_steps`]).
    pub(super) fn run_deferred(
        &self,
        batch: &mut Batch,
        air: &[(usize, usize)],
        taken: Option<&card_steps::Taken>,
        mirrors: &place::MirrorPlan,
    ) {
        // Only populated for accepted snapshot redirects within this list.
        let mut snapshots: ByCopy<Vec<u8>> = ByCopy::default();
        #[cfg(feature = "diagnostics")]
        use crate::copystat::{C, add};
        // The time and the bytes of the copies and fills, some 13,000 a
        // frame between 20,000 refreshes: summed here and added once.
        let (mut us, mut bytes) = (std::time::Duration::ZERO, 0u64);
        #[cfg(feature = "diagnostics")]
        let (mut copies, mut refreshes, mut refreshed) = (0u64, 0u64, 0u64);
        let mut deferred = self.deferred();
        let mut materialized = constant_fill::Counts::default();
        if refresh_coverage_on() {
            for (counter, count) in REFRESH_COVERAGE.iter().zip(deferred.refresh_coverage_stats) {
                counter.fetch_add(count, Ordering::Relaxed);
            }
        }
        if recent_refresh_on() {
            for (counter, count) in RECENT_REFRESH.iter().zip(deferred.recent_refresh_stats) {
                counter.fetch_add(count, Ordering::Relaxed);
            }
        }
        let Deferred { copies: steps, private_uploads, .. } = &mut *deferred;
        let selection = taken.map(|t| t.selection(self));
        for (i, step) in steps.iter().enumerate() {
            if let &Step::Copy(dst, src, len) = step {
                if selection.as_ref().is_some_and(|t| t.takes(i)) {
                    batch.flush_copy();
                    continue;
                }
                #[cfg(feature = "diagnostics")]
                { copies += 1; }
                bytes += len as u64;
                if join_copies() && batch.join_copy((dst, src, len)) {
                    continue;
                }
                batch.fill();
                batch.title_written();
                batch.copy = Some(((dst, src, len), batch.list_number));
                if !join_copies() {
                    batch.flush_copy();
                }
                continue;
            }
            batch.flush_copy();
            if matches!(step, Step::Fill(..)) && selection.as_ref().is_some_and(|t| t.takes(i)) {
                if let Step::Fill(constant_fill::Destination::Private(_), _, len) = step {
                    materialized.gpu(i, *len, private_uploads);
                }
                continue;
            }
            let (started, copied) = match step {
                Step::Copy(..) => unreachable!("handled above"),
                &Step::Fill(ref destination, src, len) => {
                    let Some(dst) = constant_fill::cpu_destination(self, destination, i, len, private_uploads, &mut materialized) else { continue; };
                    #[cfg(feature = "diagnostics")]
                    {
                        copies += 1;
                    }
                    crate::heapfeed::cpu_read(src as u64,len as u64);
                    crate::port::filled(src, len);
                    if let Some(t) = taken
                        && let Some((producer, offset)) = t.scratch_source(self, i)
                        && let Some(snapshot) = snapshots.get(&producer)
                    {
                        // Exact slice proved before submission. Keep this
                        // CPU fill at its original place, after the producer.
                        let started = std::time::Instant::now();
                        batch.fill();
                        let slice = &snapshot[offset..offset + len];
                        copy_mapped(dst as *mut u8, slice.as_ptr(), len, false);
                        t.note_snapshot_fill();
                        us += started.elapsed();
                        bytes += len as u64;
                        continue;
                    }
                    if wide_fills() {
                        batch.fills.push((dst, src, len));
                        bytes += len as u64;
                        continue;
                    }
                    let started = std::time::Instant::now();
                    copy_mapped(dst as *mut u8, src as *const u8, len, false);
                    (started, len)
                }
                Step::Placed(p) => {
                    crate::heapfeed::cpu_read(p.src as u64,p.len as u64);
                    crate::wc65::cpu_access(p.dst,p.len);
                    if crate::heapfeed::overlaps(p.dst as u64,p.len as u64){crate::heapfeed::stop("pre-recorded mirrored copy into feed",p.dst as u64,p.len as u64);}
                    let started = std::time::Instant::now();
                    if crate::heap_marks::on() && crate::descriptor::in_shader_heap(p.dst, p.len) {
                        crate::heap_marks::prep_wrote();
                    }
                    let free = !touches(air, p.src, p.src + p.len)
                        && !touches(air, p.dst, p.dst + p.len)
                        && !mirrors.skips(self, i, p.len);
                    batch.fill();
                    if free {
                        batch.title_written();
                    }
                    let capture = taken.is_some_and(|t| t.capture_scratch(self, i));
                    let (published, snapshot) = p.prepare(free, capture);
                    if let Some(bytes) = published {
                        batch.placed.push((p.shadow.clone(), p.dst, bytes));
                    }
                    if let Some(bytes) = snapshot {
                        snapshots.insert(i, bytes);
                    }
                    (started, p.len)
                }
                Step::Refresh(shadow, address, len) => {
                    #[cfg(feature = "diagnostics")]
                    {
                        refreshes += 1;
                        refreshed += *len as u64;
                    }
                    batch.add(shadow, *address, *len);
                    continue;
                }
                Step::Run(work) | Step::Host(work, _) => {
                    batch.fill();
                    #[cfg(feature = "diagnostics")]
                    let started = std::time::Instant::now();
                    if matches!(step, Step::Run(_)) {
                        batch.title_written();
                        // (It may write anywhere, a heap's records too.)
                        if crate::heap_marks::on() {
                            crate::heap_marks::prep_wrote();
                        }
                    }
                    let _step = crate::timeline::span("a step of ours");
                    work();
                    // It wrote title memory, where is not known here: the
                    // submission's one asking ends, later refreshes ask anew.
                    if matches!(step, Step::Run(_)) {
                        crate::watch::ask_once_end();
                    }
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::Runs, 1);
                        add(C::RunUs, started.elapsed().as_micros() as u64);
                    }
                    continue;
                }
                Step::GpuWrite(shadow, address, len) => {
                    // The shaders start from the title's data: this copy's
                    // pending refresh first. The other copies' wait for
                    // the next flush of all (flushing all of them at every
                    // range a dispatch writes made thousands of write-watch
                    // askings a frame).
                    batch.flush_one(shadow);
                    #[cfg(feature = "diagnostics")]
                    let snapshot = std::time::Instant::now();
                    shadow.writing(*address, *len);
                    #[cfg(feature = "diagnostics")]
                    {
                        add(C::GpuWrites, 1);
                        add(C::SnapshotUs, snapshot.elapsed().as_micros() as u64);
                    }
                    continue;
                }
                Step::Texture(staging) => {
                    if batch.texture_due(staging) {
                        batch.due.push(staging.clone());
                        if !wide_textures() {
                            batch.refresh_textures();
                        }
                    }
                    continue;
                }
                Step::Plane((_, len), fill) => {
                    let started = std::time::Instant::now();
                    fill();
                    PREPARING[2].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
                    PREPARING[3].fetch_add(*len as u64, Ordering::Relaxed);
                    continue;
                }
            };
            us += started.elapsed();
            bytes += copied as u64;
        }
        drop(deferred);
        materialized.finish();
        PREPARING[0].fetch_add(us.as_micros() as u64, Ordering::Relaxed);
        PREPARING[1].fetch_add(bytes, Ordering::Relaxed);
        SPLIT[7].fetch_add(us.as_nanos() as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        {
            add(C::Copies, copies);
            add(C::CopyBytes, bytes);
            add(C::Refreshes, refreshes);
            add(C::RefreshBytes, refreshed);
        }
    }
}
