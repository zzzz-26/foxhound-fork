//! Stage 64: Larp streamed.rs / wcdemand.rs lifecycle architecture,
//! adapted under GPL-3.0-or-later. Streamed generations are observation-only;
//! the WC allocator can independently reserve without committing unused pages.
//! Neither path changes a descriptor, disables refresh, or admits heapfeed.
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::{Acquire, Release, Relaxed}};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_LIVE: usize = 262_144;
type Span = (usize, usize);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Range { end: usize, generation: u64, final_valid: bool }

#[derive(Default)]
struct Ledger {
    live: BTreeMap<usize, Range>,
    generation: u64,
    invalid: bool,
    placed: u64,
    released: u64,
    replaced: u64,
    revoked: u64,
    bytes: u64,
    peak: u64,
}
impl Ledger {
    // Remove whole overlapping records, even for a partial release. Never
    // manufacture a lifetime for a remainder of a former allocation.
    fn remove(&mut self, a: usize, b: usize) {
        if a >= b { return; }
        let first = self.live.range(..=a).next_back()
            .filter(|(_, r)| r.end > a).map_or(a, |(&k, _)| k);
        while let Some((&k,_))=self.live.range(first..b).next() {
            if let Some(r) = self.live.remove(&k) {
                self.bytes -= (r.end - k) as u64;
                self.released += 1;
            }
        }
    }
    fn insert(&mut self, a: usize, n: usize) {
        let Some(b) = a.checked_add(n).filter(|&b| a != 0 && b > a) else { return; };
        if self.invalid { return; }
        let old = self.released;
        self.remove(a, b);
        self.replaced += self.released - old;
        if self.live.len() >= MAX_LIVE || self.generation == u64::MAX {
            self.invalid = true;
            self.live.clear(); self.bytes = 0;
            return;
        }
        self.generation += 1;
        self.live.insert(a, Range { end: b, generation: self.generation, final_valid: true });
        self.placed += 1;
        self.bytes += n as u64;
        self.peak = self.peak.max(self.bytes);
    }
    fn revoke(&mut self,a:usize,b:usize){
        if a>=b{return;}
        let first=self.live.range(..=a).next_back().filter(|(_,r)|r.end>a).map_or(a,|(&k,_)|k);
        for (_,r) in self.live.range_mut(first..b){
            if r.final_valid {r.final_valid=false;self.revoked+=1;}
        }
    }
    fn contains(&self, a: usize, b: usize) -> bool {
        !self.invalid && a < b && self.live.range(..=a).next_back().is_some_and(|(_, r)| r.end >= b)
    }
    fn free_start(&mut self, a: usize) -> bool {
        if let Some(r) = self.live.remove(&a) {
            self.bytes -= (r.end-a) as u64;
            self.released += 1;
            true
        } else { false }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Windows { pub cpu: usize, pub size: usize, pub gpu: usize }
impl Windows {
    fn bound(self, a: usize, n: usize) -> Option<Span> {
        let off = a.checked_sub(self.cpu)?;
        if self.cpu == 0 || self.gpu == 0 || n == 0 || off.checked_add(n)? > self.size { return None; }
        let b = self.gpu.checked_add(off)?;
        Some((b, b.checked_add(n)?))
    }
}

#[derive(Default)]
struct StreamState { windows: Option<Windows>, ledger: Ledger }
static STREAM: OnceLock<Mutex<StreamState>> = OnceLock::new();
static WC: OnceLock<Mutex<Ledger>> = OnceLock::new();
// Broad monotonic bounds for the common negative query. Writers publish
// bounds before placing a generation; readers still verify the ledger.
static STREAM_GPU_MIN: AtomicUsize = AtomicUsize::new(usize::MAX);
static STREAM_GPU_MAX: AtomicUsize = AtomicUsize::new(0);
static STREAM_CPU_MIN: AtomicUsize = AtomicUsize::new(usize::MAX);
static STREAM_CPU_MAX: AtomicUsize = AtomicUsize::new(0);
static STREAM_ON: AtomicUsize = AtomicUsize::new(0);
static WC_ON: AtomicUsize = AtomicUsize::new(0);
static REFRESHES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static UNKNOWN_FREES: AtomicU64 = AtomicU64::new(0);
static LAST: Mutex<Option<Instant>> = Mutex::new(None);
fn stream() -> std::sync::MutexGuard<'static, StreamState> {
    STREAM.get_or_init(Default::default).lock().unwrap_or_else(|e|e.into_inner())
}
fn wc() -> std::sync::MutexGuard<'static, Ledger> {
    WC.get_or_init(Default::default).lock().unwrap_or_else(|e|e.into_inner())
}
pub fn arm_streamed() { STREAM_ON.store(1, Release); }
pub fn streamed_active()->bool { STREAM_ON.load(Acquire)!=0 }
pub fn arm_wc(allocator: usize) { WC_ON.store(allocator, Release); }

fn observe_windows(s: &mut StreamState, w: Windows) {
    if s.windows != Some(w) {
        // An address translation change invalidates the entire prior map.
        s.ledger.live.clear(); s.ledger.bytes = 0;
        s.windows = Some(w);
        if let Some(end)=w.gpu.checked_add(w.size).filter(|_|w.gpu!=0){
            STREAM_GPU_MIN.fetch_min(w.gpu,Relaxed);STREAM_GPU_MAX.fetch_max(end,Release);
        }
        if let Some(end)=w.cpu.checked_add(w.size).filter(|_|w.cpu!=0){
            STREAM_CPU_MIN.fetch_min(w.cpu,Relaxed);STREAM_CPU_MAX.fetch_max(end,Release);
        }
    }
}
pub fn placed(w: Windows, chunks: &[(usize, usize)]) {
    if STREAM_ON.load(Acquire) == 0 { return; }
    let mut s = stream();
    observe_windows(&mut s,w);
    for &(a,n) in chunks {
        if let Some((a,b))=w.bound(a,n) { s.ledger.insert(a,b-a); }
    }
    drop(s); report();
}
pub fn released(w: Windows, a: usize, n: usize) {
    if STREAM_ON.load(Acquire) == 0 { return; }
    let mut s = stream();
    observe_windows(&mut s,w);
    if let Some((a,b))=w.bound(a,n) { s.ledger.remove(a,b); }
}
/// Cheap negative filter; exact generation is always obtained under the book.
fn stream_gpu_maybe(a:usize,b:usize)->bool{
    a<b && a<STREAM_GPU_MAX.load(Acquire) && b>STREAM_GPU_MIN.load(Relaxed)
}
pub(crate) fn stream_maybe(a:usize,b:usize)->bool{
    stream_gpu_maybe(a,b) || (a<b && a<STREAM_CPU_MAX.load(Acquire) && b>STREAM_CPU_MIN.load(Relaxed))
}
#[cfg(windows)]
pub(crate) fn stream_generation(a:usize,b:usize)->Option<u64>{
    if !stream_gpu_maybe(a,b){return None;}
    let s=stream();
    if !s.ledger.contains(a,b){return None;}
    s.ledger.live.range(..=a).next_back().filter(|(_,r)|r.final_valid).map(|(_,r)|r.generation)
}
/// Layer writes and GPU-write declarations revoke producer finality.
/// Both streamed aliases are translated, including partial overlaps.
pub(crate) fn invalidate(a: usize,n: usize) {
    #[cfg(windows)] crate::final68::invalidate(a,n);
    let Some(b)=a.checked_add(n).filter(|&b|b>a) else{return;};
    if STREAM_ON.load(Acquire)==0 || !stream_maybe(a,b){return;}
    let mut s=stream();
    s.ledger.revoke(a,b);
    if let Some(w)=s.windows {
        let lo=a.max(w.cpu);let hi=b.min(w.cpu.saturating_add(w.size));
        if lo<hi && let Some((a,b))=w.bound(lo,hi-lo){s.ledger.revoke(a,b);}
    }
}
pub(crate) fn refresh(a: usize,b: usize) {
    // Stage 64 used both global mutexes for every refresh. Exclude the
    // overwhelmingly common out-of-region requests before either lock.
    if STREAM_ON.load(Acquire)!=0 && stream_gpu_maybe(a,b) && stream().ledger.contains(a,b) {
        REFRESHES[0].fetch_add(1,Relaxed);
        REFRESHES[1].fetch_add((b-a) as u64,Relaxed);
    }
    let base=BASE.load(Acquire);
    if WC_ON.load(Acquire)!=0 && (base==0 || (a<END.load(Relaxed)&&b>base)) && wc().contains(a,b) {
        REFRESHES[2].fetch_add(1,Relaxed);
        REFRESHES[3].fetch_add((b-a) as u64,Relaxed);
    }
}

#[cfg(windows)]
pub(crate) fn wc_generation(a:usize,n:usize)->Option<u64>{
    let b=a.checked_add(n)?;let w=wc();
    let base=BASE.load(Acquire);
    if n==0||base==0||a<base||b>END.load(Relaxed)||w.invalid||w.replaced!=0||UNKNOWN_FREES.load(Relaxed)!=0{return None;}
    let r=w.live.get(&a)?; (r.end>=b).then_some(r.generation)
}
#[cfg(windows)]
pub(crate) fn wc_intersects(a:usize,n:usize)->bool{
    let base=BASE.load(Acquire);base!=0&&n!=0&&a<END.load(Relaxed)&&base<a.saturating_add(n)
}
#[cfg(windows)]
pub(crate) fn whole_wc_len(a:usize)->usize{
    let base=BASE.load(Acquire);if base!=0&&a==base{END.load(Relaxed).saturating_sub(base)}else{0}
}
const PAGE: usize=4096;
fn pages(a:usize,n:usize)->Option<Span> {
    let end=a.checked_add(n.max(1))?.checked_next_multiple_of(PAGE)?;
    Some((a & !(PAGE-1),end))
}

// Larp's reserve-on-demand WC heap. Initial reserve slack is never committed;
// free-time decommit intentionally omitted until shadow/texture lifetime
// invalidation is proven. Committed pages preserve their previous contents.
static RESERVE_ARMED: AtomicUsize=AtomicUsize::new(0);
static BASE: AtomicUsize=AtomicUsize::new(0);
static END: AtomicUsize=AtomicUsize::new(0);
static PROTECT: AtomicUsize=AtomicUsize::new(0);
static COMMITS: AtomicU64=AtomicU64::new(0);
static COMMIT_BYTES: AtomicU64=AtomicU64::new(0);
static FAULTS: AtomicU64=AtomicU64::new(0);
#[cfg(windows)] static WC_MUTATION:Mutex<()>=Mutex::new(());
static DECOMMITS:AtomicU64=AtomicU64::new(0);
static DECOMMIT_BYTES:AtomicU64=AtomicU64::new(0);
static DECOMMIT_REFUSED:AtomicU64=AtomicU64::new(0);
fn interior(a:usize,n:usize)->Option<Span>{
    // Match the legacy watch block granularity, not just the OS page.
    const BLOCK:usize=64<<10;
    let lo=a.checked_next_multiple_of(BLOCK)?;let hi=a.checked_add(n)?&!(BLOCK-1);
    (lo<hi).then_some((lo,hi))
}
#[cfg(windows)]
pub(crate) fn decommit_on()->bool{
    static ON:OnceLock<bool>=OnceLock::new();
    cfg!(feature="diagnostics")&&*ON.get_or_init(||std::env::var_os("VICTORY_STAGE65_WC_DECOMMIT").is_some_and(|v|v=="1")&&std::env::var_os("VICTORY_DECOMMIT_NOTED").is_some_and(|v|v=="1")&&!std::env::var_os("VICTORY_STAGE65_NATIVE_WC").is_some_and(|v|v=="1")&&!std::env::var_os("VICTORY_STAGE55_HEAP_FEED").is_some_and(|v|v=="1"))
}
#[cfg(windows)]
fn note_decommit(a:usize,b:usize){
    let base=BASE.load(Acquire);if base==0||a<base||b>END.load(Relaxed){return;}
    let mut first=(a-base)/PAGE;let last=(b-base)/PAGE;
    while first<last{
        let word=first/64;if word>=BIT_WORDS{return;}let end=last.min((word+1)*64);
        let mask=commit_mask(first%64,end-word*64);
        let old=COMMITTED[word].fetch_and(!mask,Relaxed);
        UNIQUE.fetch_sub((old&mask).count_ones() as u64,Relaxed);first=end;
    }
}
// Track pages observed successfully committed, not cumulative allocation
// requests. Fixed 4 GiB capacity (the supported heaps are smaller).
const BIT_WORDS:usize=16384;
static COMMITTED:[AtomicU64;BIT_WORDS]=[const {AtomicU64::new(0)};BIT_WORDS];
static UNIQUE:AtomicU64=AtomicU64::new(0);

fn commit_mask(first:usize,last:usize)->u64 {
    debug_assert!(first<last && last<=64);
    (u64::MAX << first) & (u64::MAX >> (64-last))
}
fn note_commit(a:usize,b:usize) {
    let base=BASE.load(Acquire);
    if base==0 || a<base || b>END.load(Relaxed) || a>=b {return;}
    let mut first=(a-base)/PAGE;
    let last=(b-base)/PAGE;
    while first<last {
        let word=first/64;
        if word>=BIT_WORDS {return;}
        let end=last.min((word+1)*64);
        let mask=commit_mask(first%64,end-word*64);
        let old=COMMITTED[word].fetch_or(mask,Relaxed);
        UNIQUE.fetch_add((mask & !old).count_ones() as u64,Relaxed);
        first=end;
    }
}
/// Called after a successful intercepted whole reservation release. Never
/// allow the exception handler to commit pages in a subsequently reused VA.
/// A demand reservation is a once-per-process experiment.
pub fn reservation_freed(at:usize) {
    if at!=0 && BASE.compare_exchange(at,0,Release,Relaxed).is_ok() {
        RESERVE_ARMED.store(0,Release);
        #[cfg(windows)] crate::final68::clear_wc();
        tracing::info!("stage64 WC demand reservation released");
    }
}

#[cfg(windows)]
pub fn enable_demand() {
    use windows_sys::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler;
    // Install before the reservation is made; no activation on failure.
    let handler=unsafe { AddVectoredExceptionHandler(1,Some(outside)) };
    if !handler.is_null() { RESERVE_ARMED.store(1,Release); }
    else {tracing::warn!("stage64 WC demand: exception handler installation failed; using original commit");}
}
#[cfg(windows)]
pub fn wants_reserve(kind:u32,flags:u64,protect:u32)->bool {
    RESERVE_ARMED.load(Acquire)!=0 && BASE.load(Acquire)==0
        && (kind,flags,protect)==(0x2000_3000,0x283,0x2404)
}
#[cfg(windows)]
pub fn reserved(a:usize,n:usize,protect:u32) {
    if let Some(b)=a.checked_add(n).filter(|_|a!=0 && n!=0) {
        PROTECT.store(protect as usize,Relaxed);
        END.store(b,Relaxed); BASE.store(a,Release);
        tracing::info!(base=format_args!("{a:#x}"),bytes=n,"stage64 WC demand reservation active");
    }
}
#[cfg(windows)]
fn commit(a:usize,b:usize)->bool {
    use windows_sys::Win32::System::Memory::{VirtualAlloc,MEM_COMMIT};
    a<b && !unsafe { VirtualAlloc(a as *const _,b-a,MEM_COMMIT,PROTECT.load(Relaxed) as u32) }.is_null()
}
#[cfg(windows)]
unsafe extern "system" fn outside(info:*mut windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS)->i32 {
    use windows_sys::Win32::Foundation::EXCEPTION_ACCESS_VIOLATION;
    use windows_sys::Win32::System::Diagnostics::Debug::{EXCEPTION_CONTINUE_EXECUTION,EXCEPTION_CONTINUE_SEARCH};
    let r=unsafe {&*(*info).ExceptionRecord};
    if r.ExceptionCode!=EXCEPTION_ACCESS_VIOLATION as i32 || r.NumberParameters<2 {return EXCEPTION_CONTINUE_SEARCH;}
    let (what,a)=(r.ExceptionInformation[0],r.ExceptionInformation[1]);
    let base=BASE.load(Acquire);
    if what>1 || base==0 || a<base || a>=END.load(Relaxed) {return EXCEPTION_CONTINUE_SEARCH;}
    // Do not swallow write faults on pages already committed (including
    // write-watch/guard protections). Only handle actual reserved pages.
    use windows_sys::Win32::System::Memory::{VirtualQuery,MEMORY_BASIC_INFORMATION,MEM_RESERVE};
    let mut mbi: MEMORY_BASIC_INFORMATION=unsafe {std::mem::zeroed()};
    if unsafe {VirtualQuery(a as *const _,&mut mbi,std::mem::size_of_val(&mbi))}==0
        || mbi.State!=MEM_RESERVE || mbi.AllocationBase as usize!=base {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let lo=a & !(PAGE-1);
    if commit(lo,lo+PAGE) {
        note_commit(lo,lo+PAGE);
        FAULTS.fetch_add(1,Relaxed);
        EXCEPTION_CONTINUE_EXECUTION
    } else {EXCEPTION_CONTINUE_SEARCH}
}
#[cfg(windows)]
pub fn allocated(allocator:usize,a:usize,n:usize) {
    if allocator!=WC_ON.load(Acquire) || allocator==0 || a==0 {return;}
    let gate=WC_MUTATION.lock().unwrap_or_else(|e|e.into_inner());
    let n=n.max(1);
    #[cfg(windows)]
    if crate::wc65::page_policy() && crate::wc65::overlap(a as u64,n as u64){
        crate::wc65::stop("new allocator lifetime overlaps live native owner",a as u64,n as u64);
    }
    let base=BASE.load(Acquire);
    if base!=0 && base<=a && a<END.load(Relaxed) {
        let Some((lo,hi))=pages(a,n).filter(|&(lo,hi)|lo>=base && hi<=END.load(Relaxed)) else {
            tracing::error!("stage64 WC allocator returned out-of-range allocation");std::process::abort();
        };
        if !commit(lo,hi) {
            tracing::error!(bytes=hi-lo,"stage64 WC demand commit refused");std::process::abort();
        }
        // A newly available page cannot stay in Foxhound's known-hole cache.
        crate::title_memory_allocated(lo,hi-lo);
        note_commit(lo,hi);
        COMMITS.fetch_add(1,Relaxed);
        COMMIT_BYTES.fetch_add((hi-lo) as u64,Relaxed);
    }
    wc().insert(a,n);
    crate::final68::allocated(a,n);
    drop(gate);report();
}
pub fn freeing(allocator:usize,a:usize) {
    if allocator==0||allocator!=WC_ON.load(Acquire)||a==0{return;}
    #[cfg(windows)] let gate=WC_MUTATION.lock().unwrap_or_else(|e|e.into_inner());
    let (n,valid)={let w=wc();(w.live.get(&a).map(|r|r.end-a),!w.invalid&&w.replaced==0&&UNKNOWN_FREES.load(Relaxed)==0)};
    #[cfg(windows)]
    if let Some(n)=n{crate::wc65::allocation_free(a,n);}
    if !wc().free_start(a){UNKNOWN_FREES.fetch_add(1,Relaxed);#[cfg(windows)] crate::final68::clear_wc();}
    #[cfg(windows)] if let Some(n)=n{crate::final68::freed(a,n);}
    #[cfg(windows)]
    if decommit_on()&&valid&&let Some((lo,hi))=n.and_then(|n|interior(a,n)){
        let base=BASE.load(Acquire);
        if base!=0&&lo>=base&&hi<=END.load(Relaxed)&&crate::shadow::stage65_no_shadow(lo as u64,hi as u64)
            &&crate::resource::stage65_texture_guard(lo as u64,hi as u64).is_some(){
            use windows_sys::Win32::System::Memory::{VirtualFree,MEM_DECOMMIT};
            // The allocator has not made the range available to a new caller.
            // Preserve the reservation-wide WC protection record: the
            // ordinary free_guest_pages() removes that entire record for
            // any intersecting free. Only invalidate the changed pages.
            let done={
                let _mapping=crate::title_memory_remapping();
                let done=unsafe{VirtualFree(lo as *mut _,hi-lo,MEM_DECOMMIT)};
                if done!=0{crate::title_memory_unmapping(lo,hi-lo);note_decommit(lo,hi);}
                done
            };
            if done!=0{crate::title_memory_decommitted(lo,hi);DECOMMITS.fetch_add(1,Relaxed);DECOMMIT_BYTES.fetch_add((hi-lo) as u64,Relaxed);}
            else{DECOMMIT_REFUSED.fetch_add(1,Relaxed);}
        }else{DECOMMIT_REFUSED.fetch_add(1,Relaxed);}
    }
    #[cfg(windows)] drop(gate);
    let _=(n,valid);
}
fn report() {
    let now=Instant::now();
    {
        let mut l=LAST.lock().unwrap_or_else(|e|e.into_inner());
        if l.is_some_and(|t|now.saturating_duration_since(t)<Duration::from_secs(5)) {return;}
        *l=Some(now);
    }
    let s=stream(); let w=wc();
    let base=BASE.load(Acquire);
    let v=REFRESHES.each_ref().map(|v|v.load(Relaxed));
    tracing::info!(stream_live=s.ledger.live.len(),stream_bytes=s.ledger.bytes,
        stream_peak=s.ledger.peak,stream_placements=s.ledger.placed,stream_releases=s.ledger.released,
        stream_replacements=s.ledger.replaced,stream_finality_revoked=s.ledger.revoked,stream_invalid=s.ledger.invalid,
        wc_live=w.live.len(),wc_bytes=w.bytes,wc_peak=w.peak,wc_allocations=w.placed,wc_frees=w.released,
        wc_invalid=w.invalid,unknown_frees=UNKNOWN_FREES.load(Relaxed),
        streamed_refreshes=v[0],streamed_refresh_bytes=v[1],wc_refreshes=v[2],wc_refresh_bytes=v[3],
        reserved_bytes=if base!=0 {END.load(Relaxed)-base} else {0},
        commit_calls=COMMITS.load(Relaxed),requested_commit_bytes=COMMIT_BYTES.load(Relaxed),
        observed_unique_committed_bytes=UNIQUE.load(Relaxed)*PAGE as u64,
        unexpected_fault_commits=FAULTS.load(Relaxed),
        decommits=DECOMMITS.load(Relaxed),decommit_bytes=DECOMMIT_BYTES.load(Relaxed),decommit_refused=DECOMMIT_REFUSED.load(Relaxed),
        "stage64 allocation lifecycle census");
    drop(w);drop(s);
    #[cfg(windows)]
    crate::wc65::report();
    #[cfg(windows)] crate::final68::report();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn stage68_revocation_is_not_a_release(){
        let mut l=Ledger::default();l.insert(100,100);let generation=l.live[&100].generation;
        l.revoke(150,151);assert!(l.contains(100,200));assert_eq!(l.released,0);assert_eq!(l.bytes,100);
        assert!(!l.live[&100].final_valid);assert_eq!(l.revoked,1);l.revoke(150,151);assert_eq!(l.revoked,1);
        l.remove(100,200);l.insert(100,100);assert!(l.live[&100].final_valid);assert!(l.live[&100].generation>generation);
    }
    #[test] fn stage64_partial_release_invalidates_whole_generation() {
        let mut l=Ledger::default();l.insert(100,100);
        assert!(l.contains(110,190));let old=l.live[&100].generation;
        l.remove(150,151);assert!(!l.contains(110,120));assert_eq!(l.bytes,0);
        l.insert(100,100);assert!(l.live[&100].generation>old);
    }
    #[test] fn stage64_overlaps_and_exact_free() {
        let mut l=Ledger::default();l.insert(100,100);l.insert(300,100);l.insert(190,130);
        assert_eq!(l.live.len(),1);assert_eq!(l.bytes,130);assert_eq!(l.replaced,2);
        assert!(!l.free_start(200));assert!(l.free_start(190));assert_eq!(l.bytes,0);
    }
    #[test] fn stage65_decommit_only_interior_pages(){
        assert_eq!(interior(65535,65538),Some((65536,131072)));
        assert_eq!(interior(65537,65535),None);assert_eq!(interior(65536,65536),Some((65536,131072)));
        assert_eq!(interior(usize::MAX,1),None);
    }
    #[test] fn stage64_commit_masks() {
        assert_eq!(commit_mask(0,64),u64::MAX);assert_eq!(commit_mask(63,64),1<<63);
        assert_eq!(commit_mask(2,5),0b11100);
    }
    #[test] fn stage64_alias_and_page_bounds() {
        let w=Windows{cpu:1000,gpu:2000,size:100};
        assert_eq!(w.bound(1050,50),Some((2050,2100)));assert_eq!(w.bound(1050,51),None);
        assert_eq!(w.bound(999,2),None);assert_eq!(pages(4095,2),Some((0,8192)));
        assert_eq!(pages(usize::MAX,1),None);
    }
}
