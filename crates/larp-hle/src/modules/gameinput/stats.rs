//! Counts of input's way through the layer, two debug lines per report
//! (`larp_gpu::on_every_report`): the title's reading calls per
//! device and frame, what the gamepad readings it got were (age, how far
//! behind the newest), the poll thread's interval and its host calls, the
//! title's rumble calls, and the time from a change of pad state, as the
//! poll thread reads it, to the title's first read of it and to the
//! presents after.
//!
//! The title reads each pad device's
//! current reading once per input update and walks no pad history, so a
//! pad reading's age is the time since the pad last changed: it measures
//! staleness only while the pad moves. The time since the poll thread last
//! finished (`since poll`) is how old the host state behind any current
//! reading is.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread::ThreadId;
use std::time::Duration;

use super::{DEVICES, PADS, PadState, now};

/// Samples kept per measure and report (the rest are only counted).
const CAP: usize = 1 << 14;
/// Changes followed to their pickup and presents, per device not yet read
/// by the title (a device the title does not read must not push out
/// another's).
const UNREAD: usize = 128;
/// States kept per pad device for matching another pad's (`trails`).
const KEPT: usize = 128;
/// How far back another pad's state is matched (microseconds).
const TRAIL_WINDOW_US: u64 = 10_000_000;
/// Pad devices: host slots and the keyboard's stand-in.
const PAD_DEVICES: usize = PADS + 1;

/// Values (microseconds or counts) since the last report.
#[derive(Default)]
struct Samples {
    values: Vec<u32>,
    count: u64,
    worst: u64,
}

impl Samples {
    fn add(&mut self, value: u64) {
        self.count += 1;
        self.worst = self.worst.max(value);
        if self.values.len() < CAP {
            self.values.push(value.min(u64::from(u32::MAX)) as u32);
        }
    }

    fn add_duration(&mut self, d: Duration) {
        self.add(d.as_micros() as u64);
    }

    /// Count, median and worst, and empties it.
    fn take(&mut self) -> (u64, u64, u64) {
        let mut values = std::mem::take(&mut self.values);
        let median = if values.is_empty() {
            0
        } else {
            let mid = values.len() / 2;
            *values.select_nth_unstable(mid).1 as u64
        };
        let out = (self.count, median, self.worst);
        self.count = 0;
        self.worst = 0;
        out
    }

    /// "median/worst ms" of microsecond samples, or "-" with none.
    fn ms(&mut self) -> String {
        match self.take() {
            (0, ..) => "-".into(),
            (_, median, worst) => format!("{:.1}/{:.1}", median as f64 / 1e3, worst as f64 / 1e3),
        }
    }

    /// "median/worst" of plain counts, or "-" with none.
    fn plain(&mut self) -> String {
        match self.take() {
            (0, ..) => "-".into(),
            (_, median, worst) => format!("{median}/{worst}"),
        }
    }
}

/// The reading functions the title may call, by the table's order.
#[derive(Clone, Copy)]
pub(super) enum Call {
    Current = 0,
    Next = 1,
    Previous = 2,
    Temporal = 3,
}
const CALLS: usize = 4;
const CALL_NAMES: [&str; CALLS] = ["current", "next", "previous", "temporal"];

/// One device's calls (slot `DEVICES`: calls naming no device).
#[derive(Default, Clone, Copy)]
struct Calls {
    total: [u64; CALLS],
    /// The frame the counts below are for.
    frame: u64,
    in_frame: [u32; CALLS],
    /// The most in one frame.
    most: [u32; CALLS],
    /// Answers other than a reading: not found, reference too old.
    not_found: u64,
    too_old: u64,
}

impl Calls {
    fn count(&mut self, call: Call, frame: u64) {
        if frame != self.frame {
            self.frame = frame;
            self.in_frame = [0; CALLS];
        }
        let i = call as usize;
        self.total[i] += 1;
        self.in_frame[i] += 1;
        self.most[i] = self.most[i].max(self.in_frame[i]);
    }
}

/// A change of a pad's state the poll thread read, followed to the title's
/// first read of it (or of a newer one) and to the presents after.
struct Change {
    device: usize,
    sequence: u64,
    at: u64,
    frame: u64,
    /// Presents since the change.
    presents: u32,
    /// When the title first read it (or a newer reading): time, frame, and
    /// the presents since.
    picked: Option<(u64, u64, u32)>,
}

#[derive(Default)]
struct Stats {
    calls: [Calls; DEVICES + 1],
    timestamps: u64,
    /// Gamepad readings handed out: now minus their timestamp, and how many
    /// readings the device has had since.
    age: Samples,
    behind: Samples,
    /// At each current gamepad reading handed out: time since the poll
    /// thread last finished.
    since_poll: Samples,
    threads: Vec<ThreadId>,
    /// The poll thread: start to start; its wait for the host lock; the
    /// keyboard's query; XInputGetState on a connected slot, and on an
    /// empty one.
    interval: Samples,
    poll_wait: Samples,
    keys: Samples,
    get_state: Samples,
    get_state_empty: Samples,
    /// Rumble: XInputSetState, and the title's wait for the host lock.
    set_state: Samples,
    rumble_wait: Samples,
    rumbles: u64,
    /// Changes: to the title's first read (time, frames begun), to the next
    /// present (time, frames begun), from the first read to the first and
    /// second present after it.
    followed: VecDeque<Change>,
    to_pickup: Samples,
    to_pickup_frames: Samples,
    to_present: Samples,
    to_present_frames: Samples,
    pickup_to_first: Samples,
    pickup_to_second: Samples,
    /// Pad readings made per pad device, and those no longer followed
    /// because `UNREAD` newer ones of the device were not read yet; each one's recent active states
    /// (a button held or a stick or trigger past a quarter) and when; for
    /// each ordered pair, how long after one pad had a state the other
    /// reached the same: two devices of one controller, one late.
    made: [u64; PAD_DEVICES],
    dropped: [u64; PAD_DEVICES],
    recent: [VecDeque<(PadState, u64)>; PAD_DEVICES],
    trails: [[Samples; PAD_DEVICES]; PAD_DEVICES],
    last_poll_start: u64,
    last_frame: u64,
}

static STATS: LazyLock<Mutex<Stats>> = LazyLock::new(Mutex::default);
/// When the poll thread last finished reading the host, by `now`.
static POLLED: AtomicU64 = AtomicU64::new(0);

fn stats() -> MutexGuard<'static, Stats> {
    STATS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn frame() -> u64 {
    larp_gpu::frame::current()
}

/// A reading call of the title's on `device` (`None`: none named).
pub(super) fn call(call: Call, device: Option<usize>) {
    let frame = frame();
    stats().calls[device.unwrap_or(DEVICES).min(DEVICES)].count(call, frame);
}

/// What a reading call answered instead of a reading.
pub(super) fn failed(device: Option<usize>, too_old: bool) {
    let mut s = stats();
    let c = &mut s.calls[device.unwrap_or(DEVICES).min(DEVICES)];
    if too_old {
        c.too_old += 1;
    } else {
        c.not_found += 1;
    }
}

pub(super) fn timestamp() {
    stats().timestamps += 1;
}

/// A gamepad reading handed out: its device, sequence and timestamp, the
/// device's newest sequence, and whether it was the current reading.
pub(super) fn pad_reading(device: usize, sequence: u64, timestamp: u64, newest: u64, current: bool) {
    let at = now();
    let frame = frame();
    let me = std::thread::current().id();
    let mut s = stats();
    s.age.add(at.saturating_sub(timestamp));
    s.behind.add(newest.saturating_sub(sequence));
    if !current {
        return;
    }
    s.since_poll.add(at.saturating_sub(POLLED.load(Ordering::Relaxed)));
    if s.threads.len() < 16 && !s.threads.contains(&me) {
        s.threads.push(me);
    }
    let s = &mut *s;
    for c in s.followed.iter_mut() {
        if c.device == device && c.sequence <= sequence && c.picked.is_none() {
            c.picked = Some((at, frame, 0));
            s.to_pickup.add(at.saturating_sub(c.at));
            s.to_pickup_frames.add(frame.saturating_sub(c.frame));
        }
    }
}

/// The poll thread begins a poll.
pub(super) fn poll_begins() {
    let at = now();
    let mut s = stats();
    if s.last_poll_start != 0 {
        let interval = at.saturating_sub(s.last_poll_start);
        s.interval.add(interval);
    }
    s.last_poll_start = at;
}

/// The poll thread waited `wait` for the host lock and the keyboard's query
/// took `keys`.
pub(super) fn poll_host(wait: Duration, keys: Duration) {
    let mut s = stats();
    s.poll_wait.add_duration(wait);
    s.keys.add_duration(keys);
}

/// The poll thread has read the host and recorded what changed.
pub(super) fn polled() {
    POLLED.store(now(), Ordering::Relaxed);
}

/// One XInputGetState: how long, and whether the slot had a pad.
pub(super) fn get_state(took: Duration, connected: bool) {
    let mut s = stats();
    if connected {
        s.get_state.add_duration(took);
    } else {
        s.get_state_empty.add_duration(took);
    }
}

/// One XInputSetState.
pub(super) fn set_state(took: Duration) {
    stats().set_state.add_duration(took);
}

/// The title's rumble call took `wait` (it leaves the levels for the rumble thread).
pub(super) fn rumble(wait: Duration) {
    let mut s = stats();
    s.rumbles += 1;
    s.rumble_wait.add_duration(wait);
}

/// A state worth matching across devices: not at rest.
fn active(p: &PadState) -> bool {
    p.buttons != 0
        || [p.left_trigger, p.right_trigger, p.left_x, p.left_y, p.right_x, p.right_y]
            .iter()
            .any(|v| v.abs() > 0.25)
}

/// The same state, to a few hundredths on each axis.
fn same(a: &PadState, b: &PadState) -> bool {
    let axes = |p: &PadState| [p.left_trigger, p.right_trigger, p.left_x, p.left_y, p.right_x, p.right_y];
    a.buttons == b.buttons && axes(a).iter().zip(axes(b)).all(|(x, y)| (x - y).abs() < 0.03)
}

/// The poll thread made a gamepad reading: the pad's state changed.
pub(super) fn changed(device: usize, sequence: u64, at: u64, state: &PadState) {
    if device >= PAD_DEVICES {
        return;
    }
    let frame = frame();
    let mut s = stats();
    {
        s.made[device] += 1;
        if active(state) {
            let s = &mut *s;
            for other in (0..PAD_DEVICES).filter(|&o| o != device) {
                let found = s.recent[other]
                    .iter()
                    .rev()
                    .take_while(|(_, then)| at.saturating_sub(*then) <= TRAIL_WINDOW_US)
                    .find(|(p, _)| same(p, state));
                if let Some((_, then)) = found {
                    s.trails[device][other].add(at.saturating_sub(*then));
                }
            }
            let recent = &mut s.recent[device];
            if recent.len() == KEPT {
                recent.pop_front();
            }
            recent.push_back((*state, at));
        }
    }
    let mut unread = s.followed.iter().filter(|c| c.device == device && c.picked.is_none());
    if unread.clone().count() >= UNREAD
        && let Some(oldest) = unread.next().map(|c| c.sequence)
    {
        s.followed.retain(|c| !(c.device == device && c.sequence == oldest));
        s.dropped[device] += 1;
    }
    s.followed.push_back(Change {
        device,
        sequence,
        at,
        frame,
        presents: 0,
        picked: None,
    });
}

/// After each present (`larp_gpu::queue::on_present`).
pub(super) fn presented() {
    let at = now();
    let frame = frame();
    let mut s = stats();
    let s = &mut *s;
    for c in s.followed.iter_mut() {
        c.presents += 1;
        if c.presents == 1 {
            s.to_present.add(at.saturating_sub(c.at));
            s.to_present_frames.add(frame.saturating_sub(c.frame));
        }
        if let Some((picked, _, n)) = &mut c.picked {
            *n += 1;
            match *n {
                1 => s.pickup_to_first.add(at.saturating_sub(*picked)),
                2 => s.pickup_to_second.add(at.saturating_sub(*picked)),
                _ => {}
            }
        }
    }
    // Done with: read, and its second present after.
    s.followed
        .retain(|c| !matches!(c.picked, Some((_, _, n)) if n >= 2));
}

/// The report's line (`larp_gpu::on_every_report`).
pub(super) fn report() {
    let packets: Vec<u64> =
        super::HOST_PACKETS.iter().map(|n| n.swap(0, std::sync::atomic::Ordering::Relaxed)).collect();
    let steps: Vec<u64> =
        super::HOST_PACKET_STEPS.iter().map(|n| n.swap(0, std::sync::atomic::Ordering::Relaxed)).collect();
    tracing::debug!(
        "host pads since the last line: packet number changes per slot {packets:?}, its rise per slot {steps:?} \
         (a rise above the changes: several changes of the host's state between two polls); a host pad used since \
         the start: {}",
        super::HOST_PAD_USED.load(std::sync::atomic::Ordering::Relaxed),
    );
    let frame = frame();
    let mut s = stats();
    let s = &mut *s;
    let frames = frame.saturating_sub(s.last_frame).max(1);
    s.last_frame = frame;
    let mut devices = String::new();
    for (i, c) in s.calls.iter_mut().enumerate() {
        if c.total.iter().all(|&n| n == 0) && c.not_found == 0 && c.too_old == 0 {
            continue;
        }
        let name = if i == DEVICES {
            "none named".to_string()
        } else {
            format!("device {i}")
        };
        let per: Vec<String> = (0..CALLS)
            .filter(|&k| c.total[k] != 0)
            .map(|k| {
                format!(
                    "{} {:.2}/frame (most {})",
                    CALL_NAMES[k],
                    c.total[k] as f64 / frames as f64,
                    c.most[k]
                )
            })
            .collect();
        devices.push_str(&format!(
            "; {name}: {}, not found {}, reference too old {}",
            per.join(", "),
            c.not_found,
            c.too_old
        ));
        let frame = c.frame;
        *c = Calls {
            frame,
            ..Calls::default()
        };
    }
    let threads = std::mem::take(&mut s.threads).len();
    let mut made = Vec::new();
    for i in 0..PAD_DEVICES {
        let (n, dropped) = (std::mem::take(&mut s.made[i]), std::mem::take(&mut s.dropped[i]));
        if n != 0 || dropped != 0 {
            let unread = s.followed.iter().filter(|c| c.device == i && c.picked.is_none()).count();
            made.push(format!(
                "device {i} {n} ({unread} not read by the title yet, {dropped} no longer followed)"
            ));
        }
    }
    let mut trails = Vec::new();
    for (late, row) in s.trails.iter_mut().enumerate() {
        for (early, t) in row.iter_mut().enumerate() {
            let n = t.count;
            if n != 0 {
                trails.push(format!("device {late} after device {early} {} ms ({n})", t.ms()));
            }
        }
    }
    let empty_calls = s.get_state_empty.count;
    tracing::debug!(
        "input over {frames} frames: reading calls{devices}{}; GetCurrentTimestamp {}; gamepad readings \
         handed out: age {} ms, readings behind the newest {}, since the poll thread last read the host {} ms \
         (median/worst; current readings from {threads} threads); poll thread: interval {} ms, its wait for \
         the host lock {} ms, keyboard query {} ms, XInputGetState {} ms on a pad, {} on an empty slot on a thread of its own ({} calls); \
         rumble: {:.2} calls/frame, XInputSetState {} ms on the rumble thread, the call itself {} ms; pad changes by device: \
         {}; the same active state reached by another pad later: {}; from a change: to the title's first read {} ms ({} frames \
         begun), to the next present {} ms ({} frames begun), the first read to the first present after it {} ms, \
         to the second {} ms",
        if devices.is_empty() { ": none" } else { "" },
        std::mem::take(&mut s.timestamps),
        s.age.ms(),
        s.behind.plain(),
        s.since_poll.ms(),
        s.interval.ms(),
        s.poll_wait.ms(),
        s.keys.ms(),
        s.get_state.ms(),
        s.get_state_empty.ms(),
        empty_calls,
        std::mem::take(&mut s.rumbles) as f64 / frames as f64,
        s.set_state.ms(),
        s.rumble_wait.ms(),
        if made.is_empty() { "none".into() } else { made.join(", ") },
        if trails.is_empty() { "none".into() } else { trails.join(", ") },
        s.to_pickup.ms(),
        s.to_pickup_frames.plain(),
        s.to_present.ms(),
        s.to_present_frames.plain(),
        s.pickup_to_first.ms(),
        s.pickup_to_second.ms(),
    );
}
