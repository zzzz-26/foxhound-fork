//! Small host buffers placed in pooled heaps (`VICTORY_BUFFER_POOL=1`, [`buffer_pool_on`]):
//! shared buffers of up to 4 MiB in 16 MiB heaps of the PC's memory, their slots given back
//! when the buffer goes and used again after a rest; card buffers of up to 1 MiB in 4 MiB
//! heaps of the card's, taken in order, a heap going back when its last buffer does.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, HRESULT, IUnknown, Interface};
const SLOT: u64 = crate::ahead::SIZE;
const SHARED_SLOTS: usize = 256;
const SHARED_BLOCK: u64 = (SHARED_SLOTS as u64) * SLOT; // 16 MiB
const SHARED_MAX: u64 = 4 << 20; // 64 slots
const CARD_SLOTS: usize = 64;
const CARD_BLOCK: u64 = (CARD_SLOTS as u64) * SLOT; // 4 MiB
const CARD_MAX: u64 = 1 << 20; // 16 slots
const CARD_MAX_ACTIVE: usize = 2;
const LARGE_CARD_MAX: u64 = 4 << 20;
const LARGE_CARD_SLOTS: u16 = 256;
const LARGE_CARD_BLOCK: u64 = LARGE_CARD_SLOTS as u64 * SLOT;
fn stage44_pool_reclaim() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE44_POOL_RECLAIM")) && stage43_bounded()
}
fn stage44_large_card() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE44_LARGE_CARD")) && stage43_bounded()
}
static STAGE44_RECLAIMED: AtomicU64 = AtomicU64::new(0);
static STAGE44_LARGE_PLACED: AtomicU64 = AtomicU64::new(0);
const REST_MS: u64 = 2500;
const SHARED_SPARES_NORMAL: usize = 2;

fn parse_buffer_pool(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| v.trim() == "1")
}

/// Whether the host's shared and card buffers of up to 4 MiB and 1 MiB are placed in
/// pooled 16 MiB / 4 MiB heaps (`VICTORY_BUFFER_POOL=1`; off unless set: a committed
/// resource each, as before). Each committed buffer costs its own creation, residency
/// call and wait; placed in a heap made once, a buffer costs a placement. After MiniVI
/// c15df49b (Androtim, #289), whose figure was the submitting thread's preparing from 38.4
/// to 25.8 ms a frame, with video memory creeping on a 6 GB card (card heaps go back only
/// when the last buffer placed in them does).
fn buffer_pool_on() -> bool {
    #[cfg(feature = "diagnostics")]
    if stage43_bounded() && crate::replay::record::on() { return false; }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse_buffer_pool(std::env::var("VICTORY_BUFFER_POOL").ok().as_deref()))
}

// Charge the full live heap lifetime (including driver references retained
// by a placed resource), not merely the registry's active cursors.
use crate::host::upload_blocks::{Charge, attach_charge};
static STAGE43_SHARED_LIVE: AtomicU64 = AtomicU64::new(0);
static STAGE43_CARD_LIVE: AtomicU64 = AtomicU64::new(0);
static STAGE43_REFUSED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
fn stage43_bounded() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE43_BOUNDED_POOL"))
}
fn stage43_limit(card: bool, pressure: bool, critical: bool, over_budget: bool) -> u64 {
    if critical || (card && over_budget) { return 0; }
    match (card, pressure) {
        (false, false) => 128 << 20,
        (false, true) => 32 << 20,
        (true, false) => 64 << 20,
        (true, true) => 16 << 20,
    }
}
/// None = refuse optional heap growth, Some(None) = old policy, otherwise
/// a lifetime charge reserved before the potentially concurrent allocation.
fn stage43_charge(card: bool, bytes: u64) -> Option<Option<Charge>> {
    if !stage43_bounded() { return Some(None); }
    let limit = stage43_limit(card, crate::residency::pressured(),
        crate::residency::critical_commit() || crate::residency::physical_critical(),
        card && crate::resource::over_budget());
    let live = if card { &STAGE43_CARD_LIVE } else { &STAGE43_SHARED_LIVE };
    let charge = Charge::take_from(live, bytes, limit);
    if charge.is_none() { STAGE43_REFUSED[usize::from(card)].fetch_add(1, Ordering::Relaxed); }
    charge.map(Some)
}
pub(crate) fn stage43_trim() {
    if !buffer_pool_on() || !stage43_bounded() { return; }
    trim_card_warm();
    let critical = crate::residency::critical_commit() || crate::residency::physical_critical();
    let pressure = crate::residency::pressured();
    trim_shared_pool(pressure, critical, true);
    if critical || crate::resource::over_budget() {
        // Placed card buffers own their heap references independently. No
        // live resource is evicted, and unused cursor tails are not reused.
        let old = std::mem::take(&mut CARD_POOL.lock().unwrap_or_else(|e| e.into_inner()).active);
        let bytes = old.len() as u64 * CARD_BLOCK;
        crate::idle_release::release(CardBumpPool { active: old }, bytes);
    }
    if critical || pressure || crate::resource::over_budget() {
        let old = std::mem::take(&mut LARGE_CARD_POOL.lock().unwrap_or_else(|e| e.into_inner()).active);
        let bytes = old.len() as u64 * LARGE_CARD_BLOCK;
        crate::idle_release::release(CardBumpPool { active: old }, bytes);
    }
}
pub(crate) fn stage43_log() {
    if !buffer_pool_on() || !stage43_bounded() { return; }
    let [shared_refused, card_refused] = STAGE43_REFUSED.each_ref().map(|n| n.load(Ordering::Relaxed));
    tracing::info!(shared_live_bytes = STAGE43_SHARED_LIVE.load(Ordering::Relaxed),
        card_live_bytes = STAGE43_CARD_LIVE.load(Ordering::Relaxed), shared_refused, card_refused,
        "stage43 bounded shared and card heaps (cumulative)");
    if stage45_card_warm() {
        let [requested, made, consumed, discarded] = CARD_WARM_STATS.each_ref().map(|n| n.load(Ordering::Relaxed));
        tracing::info!(requested, made, consumed, discarded, "stage45 device-local heap prewarm (cumulative)");
    }
    if stage44_pool_reclaim() || stage44_large_card() {
        tracing::info!(unusable_shared_heaps = STAGE44_RECLAIMED.load(Ordering::Relaxed),
            large_card_placed = STAGE44_LARGE_PLACED.load(Ordering::Relaxed),
            "stage44 pooled buffer admission (cumulative)");
    }
}

fn buffer_desc(size: u64) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    }
}

struct SharedBlock {
    id: u64,
    heap: Option<ID3D12Heap>,
    taken: [u64; 4],
    ever_used: [u64; 4],
    live: u16,
    resting: VecDeque<(u64, u16, u16)>,
}

// SAFETY: `ID3D12Heap` is free-threaded and only mutated under `SHARED_POOL`'s mutex.
unsafe impl Send for SharedBlock {}

impl SharedBlock {
    fn new(id: u64, heap: Option<ID3D12Heap>) -> Self {
        Self {
            id,
            heap,
            taken: [0; 4],
            ever_used: [0; 4],
            live: 0,
            resting: VecDeque::new(),
        }
    }

    fn range_bits(first: u16, count: u16, mut f: impl FnMut(usize, u64)) {
        let start = usize::from(first);
        let end = start.saturating_add(usize::from(count)).min(SHARED_SLOTS);
        if start >= end {
            return;
        }
        let first_word = start / 64;
        let last_word = (end - 1) / 64;
        for w in first_word..=last_word {
            let lo = if w == first_word { start & 63 } else { 0 };
            let hi = if w == last_word && (end & 63) != 0 { end & 63 } else { 64 };
            let mask = ((!0u64) << lo) & ((!0u64) >> (64 - hi));
            f(w, mask);
        }
    }

    fn mark_range(words: &mut [u64; 4], first: u16, count: u16) {
        Self::range_bits(first, count, |w, mask| words[w] |= mask);
    }

    fn clear_range(words: &mut [u64; 4], first: u16, count: u16) {
        Self::range_bits(first, count, |w, mask| words[w] &= !mask);
    }

    fn any_set(words: &[u64; 4], first: u16, count: u16) -> bool {
        let mut hit = false;
        Self::range_bits(first, count, |w, mask| hit |= (words[w] & mask) != 0);
        hit
    }

    fn find_run(words: &[u64; 4], slots: u16) -> Option<u16> {
        let n = usize::from(slots);
        if n == 0 || n > SHARED_SLOTS {
            return None;
        }
        let mut run = 0usize;
        for (w, &word) in words.iter().enumerate() {
            if word == 0 {
                let run_start = w * 64 - run;
                run += 64;
                if run >= n {
                    return Some(run_start as u16);
                }
            } else if word == u64::MAX {
                run = 0;
            } else {
                let tz = word.trailing_zeros() as usize;
                if run + tz >= n {
                    return Some((w * 64 - run) as u16);
                }
                if n <= 64 {
                    let mut free = (!word) & !((1u64 << tz) - 1);
                    while free != 0 {
                        let bit = free.trailing_zeros() as usize;
                        let len = (!(free >> bit)).trailing_zeros() as usize;
                        if len >= n {
                            return Some((w * 64 + bit) as u16);
                        }
                        let next_bit = bit + len;
                        if next_bit >= 64 {
                            break;
                        }
                        free &= !0u64 << next_bit;
                    }
                }
                run = word.leading_zeros() as usize;
            }
        }
        None
    }

    fn alloc_slots(&mut self, slots: u16) -> Option<(u16, bool)> {
        self.alloc_slots_with_policy(slots, stage43_bounded())
    }

    fn alloc_slots_with_policy(&mut self, slots: u16, fresh_only: bool) -> Option<(u16, bool)> {
        // Bounded mode never aliases a previous resource's heap range.
        // Keep the old rest-based recycling path only in legacy mode.
        let first = Self::find_run(if fresh_only { &self.ever_used } else { &self.taken }, slots)?;
        Self::mark_range(&mut self.taken, first, slots);
        let needs_zero = Self::any_set(&self.ever_used, first, slots);
        Self::mark_range(&mut self.ever_used, first, slots);
        self.live += 1;
        Some((first, needs_zero))
    }

    fn retire_rested(&mut self, now_ms: u64) {
        while let Some(&(freed_ms, first, count)) = self.resting.front() {
            if now_ms.saturating_sub(freed_ms) < REST_MS {
                break;
            }
            self.resting.pop_front();
            Self::clear_range(&mut self.taken, first, count);
        }
    }

    fn give(&mut self, first: u16, count: u16, now_ms: u64) {
        self.live = self.live.saturating_sub(1);
        self.resting.push_back((now_ms, first, count));
    }

    fn cancel(&mut self, first: u16, count: u16) {
        self.live = self.live.saturating_sub(1);
        Self::clear_range(&mut self.taken, first, count);
    }

    fn is_empty(&self) -> bool {
        self.live == 0 && self.resting.is_empty()
    }
}

struct SharedPool {
    next_id: u64,
    blocks: Vec<SharedBlock>,
}

impl SharedPool {
    const fn new() -> Self {
        Self {
            next_id: 1,
            blocks: Vec::new(),
        }
    }

    fn take(&mut self, slots: u16, now_ms: u64) -> Option<(u64, u16, ID3D12Heap, bool)> {
        // Retire rested slots and prefer non-empty blocks so truly idle heaps can drain and be trimmed.
        for block in &mut self.blocks {
            block.retire_rested(now_ms);
        }
        for empty_pass in [false, true] {
            for block in &mut self.blocks {
                if block.is_empty() != empty_pass {
                    continue;
                }
                if let Some((first, needs_zero)) = block.alloc_slots(slots) {
                    let heap = block.heap.clone()?;
                    return Some((block.id, first, heap, needs_zero));
                }
            }
        }
        None
    }

    fn insert(&mut self, heap: ID3D12Heap, slots: u16) -> (u64, u16) {
        let id = self.next_id;
        self.next_id += 1;
        let mut block = SharedBlock::new(id, Some(heap));
        let (first, _) = block
            .alloc_slots(slots)
            .expect("fresh shared block must fit requested slot run");
        self.blocks.push(block);
        (id, first)
    }

    fn give(&mut self, block_id: u64, first: u16, count: u16, now_ms: u64) {
        if let Some(block) = self.blocks.iter_mut().find(|b| b.id == block_id) {
            block.give(first, count, now_ms);
        }
    }

    fn cancel(&mut self, block_id: u64, first: u16, count: u16) {
        if let Some(block) = self.blocks.iter_mut().find(|b| b.id == block_id) {
            block.cancel(first, count);
        }
    }

    /// Only on a failed allocation search. Never touch a live block or
    /// a block that could satisfy the pending request with fresh offsets.
    fn trim_unusable(&mut self, slots: u16) -> Vec<SharedBlock> {
        let mut dropped = Vec::new();
        let mut i = 0;
        while i < self.blocks.len() {
            let b = &self.blocks[i];
            if b.is_empty() && SharedBlock::find_run(&b.ever_used, slots).is_none() {
                dropped.push(self.blocks.swap_remove(i));
            } else { i += 1; }
        }
        dropped
    }

    fn trim(&mut self, now_ms: u64, max_spares: usize) -> Vec<SharedBlock> {
        let mut empty = 0usize;
        let mut dropped = Vec::new();
        let mut i = 0;
        while i < self.blocks.len() {
            self.blocks[i].retire_rested(now_ms);
            if self.blocks[i].is_empty() {
                if empty >= max_spares || (stage43_bounded() && self.blocks[i].ever_used.iter().all(|&w| w == u64::MAX)) {
                    dropped.push(self.blocks.swap_remove(i));
                    continue;
                }
                empty += 1;
            }
            i += 1;
        }
        dropped
    }
}

static SHARED_POOL: Mutex<SharedPool> = Mutex::new(SharedPool::new());
static POOL_STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
const STAT_SHARED_HEAPS: usize = 0;
const STAT_SHARED_BUFFERS: usize = 1;
const STAT_CARD_HEAPS: usize = 2;
const STAT_CARD_BUFFERS: usize = 3;

#[repr(C)]
struct SharedReclaim {
    methods: &'static [*const (); 3],
    references: AtomicU32,
    block_id: u64,
    first_slot: u16,
    count: u16,
}

struct SharedReclaimMethods([*const (); 3]);
// SAFETY: function pointers only.
unsafe impl Sync for SharedReclaimMethods {}

static SHARED_RECLAIM_METHODS: SharedReclaimMethods = SharedReclaimMethods([
    shared_reclaim_query as *const (),
    shared_reclaim_add_ref as *const (),
    shared_reclaim_release as *const (),
]);

const SHARED_RECLAIM_KEY: GUID = GUID::from_u128(0x8c1e3a42_7d04_4f9b_a12e_94c51b0e3f21);
const CARD_HEAP_KEY: GUID = GUID::from_u128(0x3a91c804_5f12_4e87_9b63_d41720fa8e19);

unsafe extern "system" fn shared_reclaim_query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    const E_NOINTERFACE: HRESULT = HRESULT(0x8000_4002_u32 as i32);
    // SAFETY: COM query arguments follow D3D12's `SetPrivateDataInterface` contract.
    unsafe {
        if out.is_null() {
            return HRESULT(0x8000_4003_u32 as i32);
        }
        if iid.as_ref().is_some_and(|iid| *iid == IUnknown::IID) {
            shared_reclaim_add_ref(this);
            *out = this;
            return HRESULT(0);
        }
        *out = std::ptr::null_mut();
    }
    E_NOINTERFACE
}

unsafe extern "system" fn shared_reclaim_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: `this` stays alive while any COM reference remains.
    unsafe { (*this.cast::<SharedReclaim>()).references.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn shared_reclaim_release(this: *mut c_void) -> u32 {
    // SAFETY: last release reclaims the `Box` and returns its range to `SHARED_POOL`.
    unsafe {
        let left = (*this.cast::<SharedReclaim>()).references.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            let gone = Box::from_raw(this.cast::<SharedReclaim>());
            SHARED_POOL
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .give(gone.block_id, gone.first_slot, gone.count, crate::host::now_ms());
        }
        left
    }
}

fn attach_shared_reclaim(buffer: &ID3D12Resource, block_id: u64, first_slot: u16, count: u16) {
    let made = Box::into_raw(Box::new(SharedReclaim {
        methods: &SHARED_RECLAIM_METHODS.0,
        references: AtomicU32::new(1),
        block_id,
        first_slot,
        count,
    }));
    // SAFETY: `made` is a valid `IUnknown` COM object with refcount 1; `object` drops its
    // stack ref while `buffer` keeps one ref on success.
    unsafe {
        let object = IUnknown::from_raw(made.cast());
        if buffer.SetPrivateDataInterface(&SHARED_RECLAIM_KEY, &object).is_err() {
            // Never return the range if the destructor hook failed to attach.
            std::mem::forget(object);
        }
    }
}

fn note_pool_progress() {
    let sb = POOL_STATS[STAT_SHARED_BUFFERS].load(Ordering::Relaxed);
    let cb = POOL_STATS[STAT_CARD_BUFFERS].load(Ordering::Relaxed);
    let total = sb + cb;
    if total == 1 || total.is_multiple_of(2000) {
        tracing::info!(
            shared_buffers = sb,
            shared_heaps = POOL_STATS[STAT_SHARED_HEAPS].load(Ordering::Relaxed),
            card_buffers = cb,
            card_heaps = POOL_STATS[STAT_CARD_HEAPS].load(Ordering::Relaxed),
            "buffer pools served placed resources without per-buffer MakeResident/mapped stalls"
        );
    }
}

/// A slot is given back when its buffer's last reference goes, and used again after
/// [`REST_MS`] by the clock, not by a fence: as everywhere in this layer, a buffer is
/// let go only when no list the card has yet to run holds it (lists keep what they use
/// until their submission has run), so the rest is a margin, not the guarantee.
///
/// Sub-allocates a CPU-visible `WRITE_BACK` `L0` buffer of `size` bytes inside a 16 MiB
/// pooled `ID3D12Heap`, returning `None` to fall back to a committed buffer when outside cap
/// or disabled (`VICTORY_BUFFER_POOL=0`).
pub(crate) fn alloc_pooled_shared(host: &crate::host::Host, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    if !buffer_pool_on() || size == 0 || size > SHARED_MAX {
        return None;
    }
    let slots = size.div_ceil(SLOT) as u16;
    let now_ms = crate::host::now_ms();
    // Empty blocks past the spares go back now and then.
    static ASKED: AtomicU64 = AtomicU64::new(0);
    if ASKED.fetch_add(1, Ordering::Relaxed).is_multiple_of(256) {
        trim_shared_pool(crate::residency::pressured(), crate::residency::critical_commit(), false);
    }
    let existing = {
        let mut pool = SHARED_POOL.lock().unwrap_or_else(|e| e.into_inner());
        pool.take(slots, now_ms)
    };
    let (block_id, first_slot, heap, needs_zero) = match existing {
        Some(found) => found,
        None => {
            if stage44_pool_reclaim() {
                let old = SHARED_POOL.lock().unwrap_or_else(|e| e.into_inner()).trim_unusable(slots);
                STAGE44_RECLAIMED.fetch_add(old.len() as u64, Ordering::Relaxed);
                drop(old); // driver destruction outside registry lock, before charging a new heap
            }
            let charge = stage43_charge(false, SHARED_BLOCK)?;
            let desc = D3D12_HEAP_DESC {
                SizeInBytes: SHARED_BLOCK,
                Properties: D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_CUSTOM,
                    CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                    MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                    ..Default::default()
                },
                Alignment: 0,
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | crate::host::not_resident(),
            };
            let mut heap: Option<ID3D12Heap> = None;
            // SAFETY: plain heap creation + residency sync once per 16 MiB block.
            let made_heap = unsafe { host.device.CreateHeap(&desc, &mut heap) }.and_then(|()| {
                let h = heap.as_ref().ok_or_else(windows::core::Error::empty)?;
                crate::host::resident(&host.device, h)?;
                crate::host::mapped(&host.device)?;
                Ok(())
            });
            let Ok(()) = made_heap else {
                return None;
            };
            let heap = heap?;
            if let Some(charge) = charge { attach_charge(&heap, charge).ok()?; }
            POOL_STATS[STAT_SHARED_HEAPS].fetch_add(1, Ordering::Relaxed);
            let (block_id, first_slot) = {
                let mut pool = SHARED_POOL.lock().unwrap_or_else(|e| e.into_inner());
                pool.insert(heap.clone(), slots)
            };
            (block_id, first_slot, heap, false)
        }
    };
    let offset = u64::from(first_slot) * SLOT;
    let desc = buffer_desc(size);
    let mut buffer: Option<ID3D12Resource> = None;
    let mut data = std::ptr::null_mut();
    // SAFETY: `offset..offset + slots*SLOT` lies exclusively inside `heap` and is 64 KiB aligned.
    let made = unsafe {
        host.device
            .CreatePlacedResource(&heap, offset, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer)
            .and_then(|()| {
                let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                b.Map(0, None, Some(&mut data))
            })
    };
    match (made, buffer) {
        (Ok(()), Some(b)) => {
            if needs_zero {
                // SAFETY: `b` mapped `[0..size.max(1))` in write-back CPU memory.
                unsafe { std::ptr::write_bytes(data.cast::<u8>(), 0, size.max(1) as usize) };
            }
            attach_shared_reclaim(&b, block_id, first_slot, slots);
            POOL_STATS[STAT_SHARED_BUFFERS].fetch_add(1, Ordering::Relaxed);
            note_pool_progress();
            Some((b, data.cast()))
        }
        _ => {
            SHARED_POOL
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .cancel(block_id, first_slot, slots);
            None
        }
    }
}

struct CardBumpPool {
    active: Vec<(ID3D12Heap, u16)>,
}

// SAFETY: `ID3D12Heap` is free-threaded; entries are accessed only under `CARD_POOL`.
unsafe impl Send for CardBumpPool {}

impl CardBumpPool {
    const fn new() -> Self {
        Self { active: Vec::new() }
    }

    fn take(&mut self, slots: u16, capacity: u16) -> Option<(ID3D12Heap, u16)> {
        for (heap, next) in &mut self.active {
            if *next + slots <= capacity {
                let first = *next;
                *next += slots;
                return Some((heap.clone(), first));
            }
        }
        None
    }

    fn install(&mut self, heap: ID3D12Heap, taken_slots: u16, max_active: usize) {
        if self.active.len() >= max_active
            && let Some((idx, _)) = self.active.iter().enumerate().max_by_key(|(_, (_, next))| *next)
        {
            self.active.swap_remove(idx);
        }
        self.active.push((heap, taken_slots));
    }
}

static CARD_POOL: Mutex<CardBumpPool> = Mutex::new(CardBumpPool::new());
static LARGE_CARD_POOL: Mutex<CardBumpPool> = Mutex::new(CardBumpPool::new());

// Stage 45: one ready large-card heap, charged to the existing local
// budget even while the worker is preparing it. Never wait for the worker
// in alloc_pooled_card, and never publish an incompletely admitted heap.
fn stage45_card_warm() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE45_CARD_PREWARM")) && stage44_large_card()
}
fn stage45_card_warm_allowed() -> bool {
    !crate::residency::pressured() && !crate::residency::physical_stock_paused()
        && !crate::residency::physical_critical() && !crate::residency::critical_commit()
        && !crate::resource::over_budget()
}
struct CardWarm {
    pending: bool,
    ready: Option<(ID3D12Heap, u64)>,
    retry_at: u64,
}
// SAFETY: only a free-threaded D3D12 heap behind CARD_WARM's lock.
unsafe impl Send for CardWarm {}
static CARD_WARM: Mutex<CardWarm> = Mutex::new(CardWarm { pending: false, ready: None, retry_at: 0 });
// requested, made, consumed, discarded/refused
static CARD_WARM_STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
fn make_card_heap(device: &ID3D12Device, bytes: u64) -> Option<ID3D12Heap> {
    let charge = stage43_charge(true, bytes)?;
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: bytes,
        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | crate::host::not_resident(),
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain heap creation and the same resident/mapped admission
    // as the old synchronous path, completed before the heap is published.
    unsafe { device.CreateHeap(&desc, &mut heap) }.ok()?;
    let heap = heap?;
    crate::host::resident(device, &heap).ok()?;
    crate::host::mapped(device).ok()?;
    if let Some(charge) = charge { attach_charge(&heap, charge).ok()?; }
    POOL_STATS[STAT_CARD_HEAPS].fetch_add(1, Ordering::Relaxed);
    crate::host::keep_high(device, &heap);
    Some(heap)
}
struct CardWarmJob(ID3D12Device);
// SAFETY: a COM reference to the free-threaded device.
unsafe impl Send for CardWarmJob {}
fn card_warm_worker() -> Option<&'static std::sync::mpsc::SyncSender<CardWarmJob>> {
    static WORKER: std::sync::OnceLock<Option<std::sync::mpsc::SyncSender<CardWarmJob>>> = std::sync::OnceLock::new();
    WORKER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<CardWarmJob>(1);
        std::thread::Builder::new().name("victory-card-warm".into()).spawn(move || {
            while let Ok(CardWarmJob(device)) = rx.recv() {
                let heap = if stage45_card_warm_allowed() { make_card_heap(&device, LARGE_CARD_BLOCK) } else { None };
                let keep = heap.is_some() && stage45_card_warm_allowed();
                let mut warm = CARD_WARM.lock().unwrap_or_else(|e| e.into_inner());
                warm.pending = false;
                if keep && warm.ready.is_none() {
                    warm.ready = heap.map(|h| (h, crate::host::coarse_ms()));
                    CARD_WARM_STATS[1].fetch_add(1, Ordering::Relaxed);
                } else {
                    warm.retry_at = crate::host::coarse_ms().saturating_add(500);
                    drop(warm);
                    drop(heap);
                    CARD_WARM_STATS[3].fetch_add(1, Ordering::Relaxed);
                }
            }
        }).ok()?;
        Some(tx)
    }).as_ref()
}
fn stage45_should_card_warm(next: u16) -> bool {
    next >= LARGE_CARD_SLOTS / 2 && next < LARGE_CARD_SLOTS
}
fn request_card_warm(device: &ID3D12Device) {
    if !stage45_card_warm() || !stage45_card_warm_allowed() { return; }
    let needs = LARGE_CARD_POOL.lock().unwrap_or_else(|e| e.into_inner()).active.iter()
        .any(|(_, next)| stage45_should_card_warm(*next));
    if !needs { return; }
    let mut warm = CARD_WARM.lock().unwrap_or_else(|e| e.into_inner());
    if warm.pending || warm.ready.is_some() || crate::host::coarse_ms() < warm.retry_at { return; }
    let Some(tx) = card_warm_worker() else { return; };
    warm.pending = true;
    if tx.try_send(CardWarmJob(device.clone())).is_ok() { CARD_WARM_STATS[0].fetch_add(1, Ordering::Relaxed); }
    else { warm.pending = false; }
}
fn take_card_warm() -> Option<ID3D12Heap> {
    if !stage45_card_warm() { return None; }
    let (heap, at) = CARD_WARM.lock().unwrap_or_else(|e| e.into_inner()).ready.take()?;
    if !stage45_card_warm_allowed() || crate::host::coarse_ms().saturating_sub(at) >= 1500 {
        CARD_WARM_STATS[3].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    CARD_WARM_STATS[2].fetch_add(1, Ordering::Relaxed);
    Some(heap)
}
fn trim_card_warm() {
    if !stage45_card_warm() { return; }
    let old = {
        let mut warm = CARD_WARM.lock().unwrap_or_else(|e| e.into_inner());
        if !stage45_card_warm_allowed() || warm.ready.as_ref().is_some_and(|(_, at)| crate::host::coarse_ms().saturating_sub(*at) >= 1500) {
            warm.ready.take()
        } else { None }
    };
    if old.is_some() { CARD_WARM_STATS[3].fetch_add(1, Ordering::Relaxed); }
    drop(old);
}

#[test]
fn stage45_card_warm_threshold() {
    assert!(!stage45_should_card_warm(0));
    assert!(!stage45_should_card_warm(LARGE_CARD_SLOTS / 2 - 1));
    assert!(stage45_should_card_warm(LARGE_CARD_SLOTS / 2));
    assert!(stage45_should_card_warm(LARGE_CARD_SLOTS - 1));
    assert!(!stage45_should_card_warm(LARGE_CARD_SLOTS));
}


// The large class shares the existing 64 MiB lifetime cap, rather than
// adding another budget. No new large heap is admitted under pressure.
fn card_class(size: u64, large_on: bool) -> Option<(bool, u64, u16, usize)> {
    if size == 0 { return None; }
    if size <= CARD_MAX { Some((false, CARD_BLOCK, CARD_SLOTS as u16, CARD_MAX_ACTIVE)) }
    else if large_on && size <= LARGE_CARD_MAX { Some((true, LARGE_CARD_BLOCK, LARGE_CARD_SLOTS, 1)) }
    else { None }
}

/// Sub-allocates a device-local UAV buffer of `size` bytes inside a zero-initialized 4 MiB
/// `ID3D12Heap`, attaching the heap to each placed resource so the heap frees automatically
/// when the last buffer placed on it drops.
pub(crate) fn alloc_pooled_card(host: &crate::host::Host, size: u64) -> Option<ID3D12Resource> {
    if !buffer_pool_on() { return None; }
    let (large, block_bytes, capacity, max_active) = card_class(size, stage44_large_card())?;
    let pool = if large { &LARGE_CARD_POOL } else { &CARD_POOL };
    let slots = size.div_ceil(SLOT) as u16;
    let existing = pool.lock().unwrap_or_else(|e| e.into_inner()).take(slots, capacity);
    let (heap, first_slot) = match existing {
        Some(found) => found,
        None => {
            if large {
                if crate::residency::pressured() || crate::residency::physical_stock_paused() { return None; }
                // A full bump cursor has no future use. Drop only pool
                // references; placed resources retain their own heaps.
                let old = {
                    let mut p = pool.lock().unwrap_or_else(|e| e.into_inner());
                    if p.active.iter().all(|(_,next)| *next + slots > capacity) {
                        std::mem::take(&mut p.active)
                    } else { Vec::new() }
                };
                drop(old);
            }
            let heap = (if large { take_card_warm() } else { None })
                .or_else(|| make_card_heap(&host.device, block_bytes))?;
            pool.lock().unwrap_or_else(|e| e.into_inner()).install(heap.clone(), slots, max_active);
            (heap, 0)
        }
    };
    let offset = u64::from(first_slot) * SLOT;
    let desc = buffer_desc(size);
    let mut buffer: Option<ID3D12Resource> = None;
    // SAFETY: disjoint 64 KiB-aligned slot inside `heap`; `heap_unk` keeps `heap` alive until `b` drops.
    let made = unsafe {
        host.device
            .CreatePlacedResource(&heap, offset, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer)
    };
    let (Ok(()), Some(b)) = (made, buffer) else {
        return None;
    };
    let Ok(heap_unk) = heap.cast::<IUnknown>() else {
        return None;
    };
    // SAFETY: `b` holds a direct reference to `heap_unk` until `b` is destroyed.
    if unsafe { b.SetPrivateDataInterface(&CARD_HEAP_KEY, &heap_unk) }.is_err() {
        return None;
    }
    POOL_STATS[STAT_CARD_BUFFERS].fetch_add(1, Ordering::Relaxed);
    if large {
        STAGE44_LARGE_PLACED.fetch_add(1, Ordering::Relaxed);
        request_card_warm(&host.device);
    }
    note_pool_progress();
    Some(b)
}

fn trim_shared_pool(pressured: bool, critical: bool, sweep: bool) {
    let max_spares = if pressured || critical { 0 } else { SHARED_SPARES_NORMAL };
    let now_ms = crate::host::now_ms();
    let dropped = SHARED_POOL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .trim(now_ms, max_spares);
    let bytes = dropped.len() as u64 * SHARED_BLOCK;
    if sweep { crate::idle_release::release(dropped, bytes); } else { drop(dropped); }
}

#[cfg(test)]
mod stage43_tests {
    use super::*;
    #[test]
    #[ignore = "paced device-local heap allocation benchmark"]
    fn stage45_card_prewarm_paced() {
        let host = crate::host::host().expect("D3D12 host");
        assert!(buffer_pool_on() && stage44_large_card());
        let before = CARD_WARM_STATS.each_ref().map(|n| n.load(Ordering::Relaxed));
        let mut times = Vec::new();
        for _ in 0..24 {
            let mut held = Vec::new();
            for _ in 0..4 {
                let began = std::time::Instant::now();
                held.push(host.uav_buffer(4 << 20).expect("local buffer"));
                times.push(began.elapsed().as_secs_f64()*1e6);
                std::thread::sleep(std::time::Duration::from_millis(3));
            }
            drop(held);
        }
        times.sort_by(|a,b| a.total_cmp(b));
        let [requested,made,consumed,discarded] = std::array::from_fn(|i| CARD_WARM_STATS[i].load(Ordering::Relaxed)-before[i]);
        println!("STAGE45_CARD_WARM,n={},p50_us={:.3},p95_us={:.3},p99_us={:.3},sum_us={:.3},requested={requested},made={made},consumed={consumed},discarded={discarded},live_bytes={}",
            times.len(),times[times.len()/2],times[(times.len()*95).div_ceil(100)-1],times[(times.len()*99).div_ceil(100)-1],times.iter().sum::<f64>(),STAGE43_CARD_LIVE.load(Ordering::Relaxed));
        if stage45_card_warm() && consumed == 0 { println!("STAGE45_INCONCLUSIVE,no ready large heaps consumed"); }
    }

    #[test]
    fn stage44_card_classes_keep_budgets_and_sizes() {
        assert_eq!(card_class(0,true),None);
        assert_eq!(card_class(CARD_MAX,true),Some((false,CARD_BLOCK,CARD_SLOTS as u16,2)));
        assert_eq!(card_class(CARD_MAX+1,false),None);
        assert_eq!(card_class(LARGE_CARD_MAX,true),Some((true,LARGE_CARD_BLOCK,LARGE_CARD_SLOTS,1)));
        assert_eq!(card_class(LARGE_CARD_MAX+1,true),None);
        assert_eq!(stage43_limit(true,true,false,false), LARGE_CARD_BLOCK);
    }
    #[test]
    fn stage44_reclaim_only_dead_unusable_heaps() {
        let mut p = SharedPool::new();
        for id in 1..=3 { p.blocks.push(SharedBlock::new(id,None)); }
        p.blocks[0].ever_used.fill(u64::MAX);
        p.blocks[1].ever_used.fill(u64::MAX);
        p.blocks[1].live = 1;
        let removed = p.trim_unusable(64);
        assert_eq!(removed.len(),1);
        assert_eq!(removed[0].id,1);
        assert_eq!(p.blocks.len(),2);
        assert!(p.blocks.iter().any(|b| b.id == 2));
        assert!(p.blocks.iter().any(|b| b.id == 3));
    }
    #[test]
    fn stage43_shared_heap_never_reuses_returned_offsets() {
        let mut block = SharedBlock::new(1, None);
        let (a, zero) = block.alloc_slots_with_policy(64, true).unwrap();
        assert_eq!(a,0);
        assert!(!zero);
        block.give(a,64,1);
        block.retire_rested(REST_MS + 1);
        assert!(block.is_empty());
        let (b, zero) = block.alloc_slots_with_policy(64, true).unwrap();
        assert_eq!(b,64);
        assert!(!zero);
        block.cancel(b,64);
        assert_eq!(block.alloc_slots_with_policy(128,true),Some((128,false)));
        assert_eq!(block.alloc_slots_with_policy(1,true),None);
    }
    #[test]
    fn stage43_pool_growth_limits_and_lifetime_charges() {
        assert_eq!(stage43_limit(false, false, false, false), 128 << 20);
        assert_eq!(stage43_limit(false, true, false, true), 32 << 20);
        assert_eq!(stage43_limit(true, false, false, false), 64 << 20);
        assert_eq!(stage43_limit(true, true, false, false), 16 << 20);
        for card in [false,true] {
            assert_eq!(stage43_limit(card,false,true,false),0);
        }
        assert_eq!(stage43_limit(true,false,false,true),0);
        static LIVE: AtomicU64 = AtomicU64::new(0);
        let a = Charge::take_from(&LIVE, SHARED_BLOCK, 2 * SHARED_BLOCK).unwrap();
        let b = Charge::take_from(&LIVE, SHARED_BLOCK, 2 * SHARED_BLOCK).unwrap();
        assert!(Charge::take_from(&LIVE, SHARED_BLOCK, SHARED_BLOCK).is_none());
        drop(a);
        assert!(Charge::take_from(&LIVE, SHARED_BLOCK, SHARED_BLOCK).is_none());
        drop(b);
        assert_eq!(LIVE.load(Ordering::Relaxed),0);
    }
}
