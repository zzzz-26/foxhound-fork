//! The swap chain's Present call on a thread of its own
//! (`VICTORY_PRESENT_ASIDE=1`; off unless asked for, and only with
//! `VICTORY_SUBMIT_SPLIT` working).
//!
//! A profile (2026-12-01, 1440p, DLSS Balanced, frame generation 4x, a 57 ms
//! frame) had the line's thread inside Present for 8 to 17 ms of each frame:
//! frame generation's pacing waits there. The line's thread prepares the
//! title's submissions too, and the next frame's waited behind it.
//!
//! Here the line's thread records and sends the present's copy and sets frame
//! generation's markers, constants and tags as before ([`crate::streamline::present_begins`]),
//! then hands the Present call to [`presenter`] and goes on preparing.
//!
//! Order on the card stays the title's: frame generation's work goes to the
//! queue in the Present call, and reads the tagged textures (valid until the
//! present). So nothing of ours goes to the drawing queue while a present is
//! out: the sender waits before each published submission, and every other
//! submission waits in [`super::wait_sent`] under the submission lock. The
//! next present waits for this one first too (the back buffer's index is the
//! swap chain's after the call). At most one is out.
//!
//! Locks: the presenting thread takes Streamline's call lock (`present_ends` takes `calls()`)
//! and no other of ours; it waits in the call.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::Win32::Graphics::Dxgi::{DXGI_PRESENT, DXGI_PRESENT_ALLOW_TEARING, IDXGISwapChain3};

/// Whether the switch is on (and the split sender, which it needs, works).
pub(crate) fn on() -> bool {
    crate::asked_for!("VICTORY_PRESENT_ASIDE") && super::split_send()
}

/// A present handed to [`presenter`].
pub(crate) struct Job {
    pub swap_chain: IDXGISwapChain3,
    pub tearing: bool,
    pub presenting: Option<crate::streamline::Presenting>,
    /// The planes shown, held until the call has returned.
    pub keep: (ID3D12Resource, Option<ID3D12Resource>),
}

// SAFETY: DXGI and D3D12 objects are free-threaded; Streamline's frame token
// is a handle it gives out for any thread. The line's thread hands the job
// over and touches it no more.
unsafe impl Send for Job {}

/// Presents handed over and done.
static COUNT: Mutex<(u64, u64)> = Mutex::new((0, 0));
static MOVED: Condvar = Condvar::new();
static JOBS: Mutex<Option<std::sync::mpsc::Sender<Job>>> = Mutex::new(None);
/// A present shown at once was refused on the presenting thread.
static TEARING_REFUSED: AtomicBool = AtomicBool::new(false);

/// Whether a present shown at once was refused (frames wait for the refresh
/// from here on).
pub(crate) fn refused_tearing() -> bool {
    TEARING_REFUSED.load(Ordering::Relaxed)
}

/// Waits until no present is out. Cheap when none is.
pub(crate) fn wait() {
    let mut count = COUNT.lock().unwrap_or_else(|e| e.into_inner());
    while count.0 != count.1 {
        count = MOVED.wait(count).unwrap_or_else(|e| e.into_inner());
    }
}

/// Hands `job` to [`presenter`] (the one before it is done: [`wait`] came first).
pub(crate) fn hand(job: Job) {
    wait();
    let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    if jobs.is_none() {
        let (sender, receiver) = std::sync::mpsc::channel::<Job>();
        if let Err(e) = std::thread::Builder::new().name("victory-present".into()).spawn(move || presenter(receiver)) {
            // No thread: this present (and the next, which try again) on this thread, and no
            // job counted, so `wait` does not wait for one that never ends.
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::error!("no thread to present on (VICTORY_PRESENT_ASIDE): {e}; presented on the line's thread (said once)"));
            drop(jobs);
            let Job { swap_chain, mut tearing, presenting, keep } = job;
            let was = tearing;
            present(&swap_chain, &mut tearing, presenting);
            if was && !tearing {
                TEARING_REFUSED.store(true, Ordering::Relaxed);
            }
            drop(keep);
            return;
        }
        tracing::info!("the swap chain's Present is called by a thread of its own (VICTORY_PRESENT_ASIDE)");
        *jobs = Some(sender);
    }
    COUNT.lock().unwrap_or_else(|e| e.into_inner()).0 += 1;
    if jobs.as_ref().is_some_and(|s| s.send(job).is_err()) {
        super::fail(format_args!("the presenting thread is gone (VICTORY_PRESENT_ASIDE)"));
    }
}

fn presenter(jobs: std::sync::mpsc::Receiver<Job>) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
    // SAFETY: this thread's own priority.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
    crate::cores::keep_on_fast_cores("victory-present");
    crate::queue::no_drain_here();
    for job in jobs {
        let Job { swap_chain, mut tearing, presenting, keep } = job;
        let was = tearing;
        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| present(&swap_chain, &mut tearing, presenting)));
        if ended.is_err() {
            super::fail(format_args!("the presenting thread panicked (VICTORY_PRESENT_ASIDE)"));
        }
        if was && !tearing {
            TEARING_REFUSED.store(true, Ordering::Relaxed);
        }
        drop(keep);
        COUNT.lock().unwrap_or_else(|e| e.into_inner()).1 += 1;
        MOVED.notify_all();
    }
}

/// The Present call with frame generation's timing and closing markers.
pub(crate) fn present(swap_chain: &IDXGISwapChain3, tearing: &mut bool, presenting: Option<crate::streamline::Presenting>) {
    let called = crate::streamline::present_called(&presenting);
    let stall_started = super::stage39_stall_log().then(super::now_ms);
    let mut success;
    // SAFETY: our swap chain; its back buffer's copy is on the queue.
    #[cfg(feature = "diagnostics")]
    let mut completed;
    unsafe {
        let shown = swap_chain.Present(0, if *tearing { DXGI_PRESENT_ALLOW_TEARING } else { DXGI_PRESENT(0) });
        success = shown.0 == 0;
        #[cfg(feature = "diagnostics")]
        { completed = (shown.0 == 0).then(crate::timeline::ticks); }
        crate::streamline::present_answered(shown.is_ok());
        answered(shown.0 as u32);
        if shown.is_err() && *tearing {
            // Refused (full screen, say): at the next refresh from here on.
            tracing::warn!(error = ?shown, "a present shown at once was refused: frames wait for the refresh from here on");
            *tearing = false;
            let retry = swap_chain.Present(0, DXGI_PRESENT(0));
            success = retry.0 == 0;
            #[cfg(feature = "diagnostics")]
            { completed = (retry.0 == 0).then(crate::timeline::ticks); }
            crate::streamline::present_answered(retry.is_ok());
            answered(retry.0 as u32);
        } else if shown.is_err() {
            // What Present answered was thrown away: a removal it is the first to report then
            // looked as if the next call found it. Said once. (After fxceless a59a95c57.)
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::error!(
                    "Present answered {:#010x} (said once): the first call to report it, frame {}",
                    shown.0 as u32,
                    crate::frame::current()
                );
            });
        }
    }
    if let Some(started) = stall_started {
        use std::sync::atomic::AtomicU64;
        static LAST_OK: AtomicU64 = AtomicU64::new(0);
        let now = super::now_ms();
        let call_ms = now.saturating_sub(started);
        if success {
            // The zero sentinel distinguishes the first successful call.
            let previous = LAST_OK.swap(now.saturating_add(1), Ordering::Relaxed);
            let gap_ms = if previous == 0 { 0 } else { now.saturating_sub(previous - 1) };
            if gap_ms >= 250 || call_ms >= 100 {
                tracing::warn!(frame = crate::frame::current(), runtime_ms = now,
                    gap_ms, call_ms, "stage39 long host Present interval");
            }
        } else if call_ms >= 100 {
            tracing::warn!(frame = crate::frame::current(), runtime_ms = now,
                call_ms, "stage39 slow non-S_OK Present");
        }
    }
    crate::streamline::present_returned(called);
    crate::streamline::present_ends(presenting);
    #[cfg(feature = "diagnostics")]
    if let Some(at) = completed { crate::timeline::host_presented(at); }
}

/// What Present answered, said when it changes (the first 64 times): its status codes are
/// success codes and were never seen, `0x087a0001` (DXGI_STATUS_OCCLUDED: the window is
/// covered or minimized, nothing is shown) among them. A picture that stops while the sound
/// goes on is told by it.
fn answered(code: u32) {
    use std::sync::atomic::{AtomicU32, AtomicU64};
    static LAST: AtomicU32 = AtomicU32::new(0);
    static SAID: AtomicU64 = AtomicU64::new(0);
    let was = LAST.swap(code, Ordering::Relaxed);
    if was == code || SAID.fetch_add(1, Ordering::Relaxed) >= 64 {
        return;
    }
    let name = match code {
        0 => "S_OK",
        0x087a_0001 => "DXGI_STATUS_OCCLUDED",
        0x087a_0007 => "DXGI_STATUS_MODE_CHANGED",
        0x087a_0008 => "DXGI_STATUS_MODE_CHANGE_IN_PROGRESS",
        0x887a_0005 => "DXGI_ERROR_DEVICE_REMOVED",
        0x887a_0007 => "DXGI_ERROR_DEVICE_RESET",
        0x887a_0001 => "DXGI_ERROR_INVALID_CALL",
        _ => "another code",
    };
    tracing::info!(code = format_args!("{code:#010x}"), was = format_args!("{was:#010x}"), name, frame = crate::frame::current(), "Present's answer changed");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_returns_when_every_present_handed_is_done() {
        *COUNT.lock().unwrap() = (3, 2);
        let waiter = std::thread::spawn(wait);
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(!waiter.is_finished(), "one present is still out");
        COUNT.lock().unwrap().1 += 1;
        MOVED.notify_all();
        waiter.join().unwrap();
        assert_eq!(*COUNT.lock().unwrap(), (3, 3));
    }
}
