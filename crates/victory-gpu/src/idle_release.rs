//! Stage 53: defer destruction of already-detached cache objects, never
//! the ownership decision or GPU retirement itself. No host/submission lock
//! is acquired by the worker. The charge remains live until drop returns.
use std::sync::{OnceLock, mpsc::{SyncSender, TrySendError, sync_channel}};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed, Ordering::AcqRel};

const MIB: u64 = 1 << 20;
const QUEUE: usize = 32;
static PENDING: AtomicU64 = AtomicU64::new(0);
static PEAK: AtomicU64 = AtomicU64::new(0);
// queued jobs, queued bytes, completed jobs, completed bytes, worker us,
// max worker us, emergency sync, saturated sync, sync us, max sync us.
static STATS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
// physical-only attempts, actual commit emergency, oversize single queued,
// physical-only queued, oversize single refused.
static STAGE54: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

pub(crate) fn incremental() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE54_RELEASE_BATCHES"))
}

fn stage54_limit(pressure: bool, commit: bool, physical: bool, single: bool, bytes: u64) -> u64 {
    // Never bypass an actual commitment shortage or recent allocation failure.
    if commit { return 0; }
    let cap = if physical { 64 * MIB } else { limit(pressure, false) };
    // One indivisible, already allocated resource can exceed the ordinary
    // backlog cap. Charging exactly its size requires an empty backlog, and
    // prevents other admissions while it is outstanding.
    if single && bytes > cap && bytes <= 512 * MIB { bytes } else { cap }
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE53_IDLE_RELEASE"))
}
fn limit(pressure: bool, emergency: bool) -> u64 {
    if emergency { 0 } else if pressure { 192 * MIB } else { 256 * MIB }
}
struct Charge { bytes: u64, counter: &'static AtomicU64 }
impl Charge {
    fn reserve(counter: &'static AtomicU64, bytes: u64, cap: u64) -> Option<Self> {
        counter.fetch_update(AcqRel, Relaxed, |old| old.checked_add(bytes).filter(|&n| n <= cap)).ok()?;
        Some(Self { bytes, counter })
    }
}
impl Drop for Charge {
    fn drop(&mut self) { self.counter.fetch_sub(self.bytes, AcqRel); }
}
struct Job {
    // Field order matters for both worker and rejected channel sends.
    value: Box<dyn Send>,
    charge: Charge,
}
fn sender() -> Option<&'static SyncSender<Job>> {
    static TX: OnceLock<Option<SyncSender<Job>>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = sync_channel::<Job>(QUEUE);
        std::thread::Builder::new().name("victory-idle-release".into()).spawn(move || {
            while let Ok(Job { value, charge }) = rx.recv() {
                let began = std::time::Instant::now();
                let _span = crate::timeline::span("maintenance: release detached cache objects");
                drop(value);
                let us = began.elapsed().as_micros() as u64;
                STATS[2].fetch_add(1, Relaxed);
                STATS[3].fetch_add(charge.bytes, Relaxed);
                STATS[4].fetch_add(us, Relaxed);
                STATS[5].fetch_max(us, Relaxed);
                drop(charge);
            }
        }).ok().map(|_| tx)
    }).as_ref()
}
fn synchronous<T>(value: T, reason: usize) {
    let began = std::time::Instant::now();
    drop(value);
    let us = began.elapsed().as_micros() as u64;
    STATS[reason].fetch_add(1, Relaxed);
    STATS[8].fetch_add(us, Relaxed);
    STATS[9].fetch_max(us, Relaxed);
}

/// `value` must have already been removed under its ordinary pool lock,
/// and be independently safe to drop now. No unsafe Send conversion.
/// `bytes` is a conservative logical backing charge, not measured RSS.
pub(crate) fn release<T: Send + 'static>(value: T, bytes: u64) {
    release_impl(value, bytes, false);
}

/// Only for one retired resource, not a vector or other aggregate.
pub(crate) fn release_single<T: Send + 'static>(value: T, bytes: u64) {
    release_impl(value, bytes, true);
}

fn release_impl<T: Send + 'static>(value: T, bytes: u64, single: bool) {
    if !enabled() || bytes == 0 { drop(value); return; }
    let commit = crate::residency::critical_commit();
    let physical = crate::residency::physical_critical();
    let pressure = crate::residency::pressured();
    let bytes = bytes.max(64 << 10);
    let new = incremental();
    let cap = if new { stage54_limit(pressure, commit, physical, single, bytes) }
        else { limit(pressure, commit || physical) };
    let oversized = new && single && bytes > (if physical { 64*MIB } else { limit(pressure,false) });
    if new {
        if physical && !commit { STAGE54[0].fetch_add(1, Relaxed); }
        if commit { STAGE54[1].fetch_add(1, Relaxed); }
    }
    if cap == 0 { synchronous(value, 6); return; }
    let Some(tx) = sender() else { synchronous(value, 7); return; };
    let Some(charge) = Charge::reserve(&PENDING, bytes, cap) else {
        if oversized { STAGE54[4].fetch_add(1, Relaxed); }
        synchronous(value, 7); return;
    };
    PEAK.fetch_max(PENDING.load(Relaxed), Relaxed);
    match tx.try_send(Job { value: Box::new(value), charge }) {
        Ok(()) => {
            STATS[0].fetch_add(1, Relaxed);
            STATS[1].fetch_add(bytes, Relaxed);
            if new && physical { STAGE54[3].fetch_add(1, Relaxed); }
            if oversized { STAGE54[2].fetch_add(1, Relaxed); }
        }
        Err(TrySendError::Full(job) | TrySendError::Disconnected(job)) => {
            if oversized { STAGE54[4].fetch_add(1, Relaxed); }
            synchronous(job, 7);
        }
    }
}

pub(crate) fn log() {
    if !enabled() { return; }
    let [queued, queued_bytes, completed, completed_bytes, worker_us, worker_max_us,
        emergency_sync, saturated_sync, sync_us, sync_max_us] = STATS.each_ref().map(|x| x.load(Relaxed));
    tracing::info!(queued, queued_bytes, completed, completed_bytes, worker_us, worker_max_us,
        emergency_sync, saturated_sync, sync_us, sync_max_us, pending_bytes = PENDING.load(Relaxed),
        peak_bytes = PEAK.load(Relaxed), "stage53 detached idle release (cumulative)");
    if incremental() {
        let [physical_only,commit_emergency,oversize_queued,physical_queued,oversize_refused] = STAGE54.each_ref().map(|x|x.load(Relaxed));
        tracing::info!(physical_only,commit_emergency,oversize_queued,physical_queued,oversize_refused,
            "stage54 release pressure causes (cumulative)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stage54_release_limits_distinguish_pressure_and_emergency() {
        assert_eq!(stage54_limit(true,true,true,true,512*MIB),0);
        assert_eq!(stage54_limit(true,false,true,false,128*MIB),64*MIB);
        assert_eq!(stage54_limit(true,false,true,true,512*MIB),512*MIB);
        assert_eq!(stage54_limit(true,false,false,true,513*MIB),192*MIB);
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let small=Charge::reserve(&COUNTER,MIB,64*MIB).unwrap();
        assert!(Charge::reserve(&COUNTER,512*MIB,512*MIB).is_none());
        drop(small);
        let large=Charge::reserve(&COUNTER,512*MIB,512*MIB).unwrap();
        assert!(Charge::reserve(&COUNTER,MIB,256*MIB).is_none());
        drop(large);
        assert_eq!(COUNTER.load(Relaxed),0);
    }
    #[test]
    fn stage53_release_charge_is_bounded_and_returns_on_drop() {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let a = Charge::reserve(&COUNTER, 128*MIB, 192*MIB).unwrap();
        let b = Charge::reserve(&COUNTER, 64*MIB, 192*MIB).unwrap();
        assert!(Charge::reserve(&COUNTER, 1, 192*MIB).is_none());
        drop(a);
        assert_eq!(COUNTER.load(Relaxed), 64*MIB);
        drop(b);
        assert_eq!(COUNTER.load(Relaxed), 0);
        assert_eq!(limit(true,true),0);
        assert_eq!(limit(true,false),192*MIB);
    }
    #[test]
    fn stage53_release_rejected_job_drops_before_returning_charge() {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        struct Check;
        impl Drop for Check { fn drop(&mut self) { assert_eq!(COUNTER.load(Relaxed), MIB); } }
        let (tx, rx) = sync_channel::<Job>(0);
        let job = Job { value: Box::new(Check), charge: Charge::reserve(&COUNTER,MIB,MIB).unwrap() };
        let Err(TrySendError::Full(job)) = tx.try_send(job) else { panic!("zero capacity"); };
        drop(job);
        assert_eq!(COUNTER.load(Relaxed),0);
        drop(rx);
    }
    #[test]
    fn stage53_release_worker_keeps_charge_until_destructor_finishes() {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        struct Check(SyncSender<()>);
        impl Drop for Check { fn drop(&mut self) { assert_eq!(COUNTER.load(Relaxed), MIB); self.0.send(()).unwrap(); } }
        let (done, wait) = sync_channel(0);
        let job = Job { value: Box::new(Check(done)), charge: Charge::reserve(&COUNTER,MIB,MIB).unwrap() };
        let worker = std::thread::spawn(move || { let Job { value, charge } = job; drop(value); drop(charge); });
        wait.recv().unwrap();
        worker.join().unwrap();
        assert_eq!(COUNTER.load(Relaxed),0);
    }
    #[test]
    #[ignore = "native D3D12 upload release latency probe"]
    fn stage53_gpu_detached_upload_release() {
        assert!(enabled(), "set VICTORY_STAGE53_IDLE_RELEASE=1");
        let host = crate::host::host().expect("D3D12 host");
        fn make(host: &crate::host::Host) -> Vec<windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
            (0..8).map(|_| {
                let (buffer, data) = host.upload_buffer(8*MIB).expect("64 MiB total upload stock");
                assert!(!data.is_null());
                // Never submitted to the GPU; touch pages before measuring destruction.
                unsafe { data.write_bytes(0x5a, (8*MIB) as usize); }
                buffer
            }).collect()
        }
        for mode in [false,true,true,false] {
            let stock = make(host);
            let queued = STATS[0].load(Relaxed);
            let completed = STATS[2].load(Relaxed);
            let began = std::time::Instant::now();
            if mode { release(stock,64*MIB); } else { drop(stock); }
            let caller_us = began.elapsed().as_micros();
            let activated = STATS[0].load(Relaxed) > queued;
            if mode && activated {
                while STATS[2].load(Relaxed) == completed || PENDING.load(Relaxed) != 0 {
                    assert!(began.elapsed().as_secs() < 30, "release worker did not complete");
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
            println!("STAGE53_GPU_RELEASE,mode={mode},activated={activated},caller_us={caller_us},complete_us={}", began.elapsed().as_micros());
            if mode && !activated { println!("STAGE53_INCONCLUSIVE,worker not activated (pressure, queue cap or spawn failure)"); }
        }
    }

}
