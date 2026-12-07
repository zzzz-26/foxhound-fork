//! Producer-owned finality for the existing backing, derived from Larp's
//! finals.rs, streamed.rs and wcheap.rs (GPL-3.0-or-later).
//! Unlike standalone WC objects, this never changes a GPU VA, descriptor,
//! resource owner, or submission policy. Audit first; skipping is a separate
//! diagnostic trial, not a proof that every title producer has been hooked.
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::{Acquire, Release, Relaxed}};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Token { pub class: u8, pub generation: u64 }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Final { end: usize, generation: u64 }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resource { pub start: usize, pub len: usize, pub bind: u16, pub flags: u16 }
impl Resource {
    fn end(self) -> Option<usize> { self.start.checked_add(self.len).filter(|_|self.start!=0 && self.len!=0) }
    fn readonly(self) -> bool {
        self.flags & 4 != 0 && self.flags & 3 <= 1 && self.flags & 16 == 0
            && self.flags & 0x1f80 != 0x980 && self.bind != 0
            && self.bind & 0x80 == 0 && !matches!(self.bind,0x104|0x108)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lock { pub resource: Resource, pub ptr: usize, pub len: usize, pub mode: u8 }
#[derive(Clone, Copy)]
struct Open { resource: Resource, generation: Option<u64>, lock: Option<Lock> }
#[derive(Default)]
struct Book { finals: BTreeMap<usize,Final>, opens: BTreeMap<usize,Open>, serial: u64, invalid: bool }
impl Book {
    fn remove(&mut self,a:usize,b:usize) {
        if a>=b{return;}
        let first=self.finals.range(..=a).next_back().filter(|(_,f)|f.end>a).map_or(a,|(&k,_)|k);
        // Avoid allocating a key vector for the common no-overlap case.
        while let Some((&key,_))=self.finals.range(first..b).next(){self.finals.remove(&key);}
    }
    fn open_over(&self,a:usize,b:usize)->bool {
        self.opens.values().any(|o| (o.resource.start<b && o.resource.end().is_some_and(|e|e>a))
            || o.lock.is_some_and(|l|l.ptr<b && l.ptr.saturating_add(l.len)>a))
    }
    fn make(&mut self,a:usize,b:usize)->bool {
        if self.invalid || a>=b || self.open_over(a,b){return false;}
        self.remove(a,b);
        if self.finals.len()>=262144 || self.serial==u64::MAX {self.disable();return false;}
        self.serial+=1;self.finals.insert(a,Final{end:b,generation:self.serial});true
    }
    fn disable(&mut self){self.invalid=true;self.finals.clear();self.opens.clear();}
    fn token(&self,a:usize,b:usize)->Option<Token>{
        if self.invalid || a>=b{return None;}
        let (_,f)=self.finals.range(..=a).next_back()?;
        (f.end>=b).then_some(Token{class:1,generation:f.generation})
    }
}
static BOOK:Mutex<Book>=Mutex::new(Book{finals:BTreeMap::new(),opens:BTreeMap::new(),serial:0,invalid:false});
static ACTIVE:AtomicBool=AtomicBool::new(false);
static FAULT_EPOCH:AtomicU64=AtomicU64::new(1);
static WC_ARMED:AtomicBool=AtomicBool::new(false);
static STATS:[AtomicU64;17]=[const{AtomicU64::new(0)};17];
fn book()->std::sync::MutexGuard<'static,Book>{BOOK.lock().unwrap_or_else(|e|e.into_inner())}
pub fn enabled()->bool {
    static ON:OnceLock<bool>=OnceLock::new();
    let yes=cfg!(feature="diagnostics") && *ON.get_or_init(||std::env::var_os("VICTORY_STAGE68_FINALS").is_some_and(|v|v=="1")
        && !std::env::var_os("VICTORY_STAGE65_NATIVE_WC").is_some_and(|v|v=="1")
        && !std::env::var_os("VICTORY_STAGE55_HEAP_FEED").is_some_and(|v|v=="1"));
    if yes && !ACTIVE.load(Relaxed){ACTIVE.store(true,Release);}
    yes
}
pub(crate) fn skip()->bool {
    static ON:OnceLock<bool>=OnceLock::new();
    enabled() && *ON.get_or_init(||std::env::var_os("VICTORY_STAGE68_FINALS_SKIP").is_some_and(|v|v=="1"))
}
pub fn arm_wc(){if enabled(){WC_ARMED.store(true,Release);}}
pub fn wc_active()->bool{wc_on()}
fn wc_on()->bool{WC_ARMED.load(Acquire)&&enabled()}
fn wc_span(a:usize,n:usize)->bool{wc_on() && crate::lifecycle64::wc_intersects(a,n)}
fn add(i:usize,n:u64){STATS[i].fetch_add(n,Relaxed);}
pub(crate) fn invalidate(a:usize,n:usize){
    if wc_span(a,n){book().remove(a,a.saturating_add(n));}
}
// The allocator hooks invalidate on free/reuse, including address reuse by
// an object with exactly the same shape. No final generation survives it.
pub(crate) fn allocated(a:usize,n:usize){invalidate(a,n);}
pub(crate) fn freed(a:usize,n:usize){
    if !wc_span(a,n){return;}
    let mut b=book();let end=a.saturating_add(n);b.remove(a,end);
    if b.open_over(a,end){b.disable();add(12,1);}
}
pub(crate) fn clear_wc(){if wc_on(){book().disable();}}
pub fn created(r:Resource,initial:bool,allocates:bool,ring:bool){
    if !wc_span(r.start,r.len){return;}
    let Some(end)=r.end() else{return;};
    // Borrowed objects and other unexpected aliases revoke rather than
    // publish. Only an allocator-proven, owned read-only object is final.
    let mut b=book();b.remove(r.start,end);
    let generation=crate::lifecycle64::wc_generation(r.start,r.len);
    if initial && allocates && !ring && r.readonly() && generation.is_some() && b.make(r.start,end){add(0,1);}
}
/// Entry to the lock, before the original may make changes. Track the whole
/// object while a lock is opening/open/closing; publishing any subrange
/// while another lock on the object is open is forbidden.
pub fn lock_begin(key:usize,r:Resource){
    if key==0 || !wc_span(r.start,r.len){return;}
    let Some(end)=r.end() else{return;};
    let mut b=book();if b.invalid{return;}
    let generation=crate::lifecycle64::wc_generation(r.start,r.len);
    b.remove(r.start,end);
    if b.opens.contains_key(&key)||b.opens.len()>=65536 {b.disable();add(12,1);return;}
    b.opens.insert(key,Open{resource:r,generation,lock:None});
}
pub fn lock_end(key:usize,ok:bool,l:Lock){
    if !wc_on(){return;}
    if !ok{if wc_span(l.resource.start,l.resource.len){book().opens.remove(&key);}return;}
    if !wc_span(l.ptr,l.len) && !wc_span(l.resource.start,l.resource.len){return;}
    let mut b=book();
    if b.invalid{return;}
    b.remove(l.ptr,l.ptr.saturating_add(l.len));
    if let Some(o)=b.opens.get_mut(&key){o.lock=Some(l);}
    else {
        // A successful lock without a recognized entry is not a producer
        // certificate. Keep its extent busy until unlock nevertheless.
        let resource=Resource{start:l.ptr,len:l.len,bind:0,flags:0};
        if b.opens.len()>=65536 {b.disable();add(12,1);return;}
        b.opens.insert(key,Open{resource,generation:None,lock:Some(l)});add(11,1);
    }
}
/// Called after the original unlock, with the header saved before it ran.
/// Only the same successful mode-2 lock can publish its exact byte interval.
pub fn unlocked(key:usize,l:Lock){
    if !wc_on(){return;}
    if !wc_span(l.ptr,l.len) && !wc_span(l.resource.start,l.resource.len){return;}
    let mut b=book();
    let generation=crate::lifecycle64::wc_generation(l.resource.start,l.resource.len);
    let Some(o)=b.opens.remove(&key) else{b.remove(l.ptr,l.ptr.saturating_add(l.len));add(11,1);return;};
    let Some(end)=l.ptr.checked_add(l.len) else{return;};
    if o.lock!=Some(l)||o.resource!=l.resource||generation.is_none()||generation!=o.generation
        || l.mode!=2 || !l.resource.readonly() || l.len==0 || l.ptr<l.resource.start
        || l.resource.end().is_none_or(|e|end>e) || b.open_over(l.resource.start,l.resource.end().unwrap_or(0)) {return;}
    if b.make(l.ptr,end){add(1,1);}
}
// Exception path: no locks, allocations, environment reads or book mutation.
// A guarded write in either tracked arena invalidates cached proof epochs.
pub(crate) fn fault_write(at:usize){
    if ACTIVE.load(Acquire) && (crate::lifecycle64::stream_maybe(at,at.saturating_add(1)) || crate::lifecycle64::wc_intersects(at,1)){
        FAULT_EPOCH.fetch_add(1,Release);
    }
}
pub(crate) fn epoch()->u64{FAULT_EPOCH.load(Acquire)}
pub(crate) fn token(a:usize,b:usize)->Option<Token>{
    if !enabled() || a>=b{return None;}
    if wc_span(a,b-a){return book().token(a,b);}
    crate::lifecycle64::stream_generation(a,b).map(|generation|Token{class:0,generation})
}

// Cache proof of exact byte coverage, not just generation or allocation
// identity. Bounded thread-local direct-mapped cache: no extra lock on the
// hot hit, no retained COM objects or byte mirrors, no unbounded history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Proof {pub id:u64,pub revision:u64,pub epoch:u64,pub from:usize,pub to:usize,pub token:Token}
const SLOTS:usize=256;
thread_local!{static CACHE:std::cell::RefCell<[Option<Proof>;SLOTS]>=const{std::cell::RefCell::new([None;SLOTS])};}
fn slot(p:Proof)->usize{(p.id.wrapping_mul(0x9e3779b97f4a7c15) as usize ^ (p.from>>6))%SLOTS}
pub(crate) fn held(p:Proof)->bool{CACHE.with_borrow(|c|c[slot(p)].is_some_and(|q|q.id==p.id&&q.revision==p.revision&&q.epoch==p.epoch&&q.token==p.token&&q.from<=p.from&&q.to>=p.to))}
pub(crate) fn remember(p:Proof){CACHE.with_borrow_mut(|c|c[slot(p)]=Some(p));}
pub(crate) fn forget(p:Proof){CACHE.with_borrow_mut(|c|c[slot(p)]=None);}
pub(crate) fn hit(p:Proof)->bool{
    let count=STATS[2+p.token.class as usize*2].fetch_add(1,Relaxed)+1;
    add(3+p.token.class as usize*2,(p.to-p.from) as u64);
    // First run audits every proposed skip. Skip trial still checks every
    // 64th hit in each class; a mismatch stops instead of hiding stale data.
    !skip() || count%64==1
}
// Bound diagnostic byte traffic even when thousands of ranges are first
// encountered in a frame. Budget in 4 KiB units, with a 48-bit frame tag.
const AUDIT_UNITS:u64=8192; // at most 32 MiB of title bytes per frame
static AUDIT_BUDGET:AtomicU64=AtomicU64::new(0);
fn budget_next(old:u64,frame:u64,units:u64)->Option<u64>{
    let previous=old>>16;
    if frame<previous{return None;}
    let used=if frame==previous{old&0xffff}else{0};
    let next=used.checked_add(units)?;
    (next<=AUDIT_UNITS).then_some((frame<<16)|next)
}
pub(crate) fn audit_room(n:usize)->bool{
    let frame=crate::frame::current()&((1u64<<48)-1);
    let units=n.div_ceil(4096) as u64;
    let ok=AUDIT_BUDGET.fetch_update(Relaxed,Relaxed,|old|budget_next(old,frame,units)).is_ok();
    if !ok{add(16,1);}
    ok
}
pub(crate) fn compared(n:usize,ok:bool,repeat:bool){add(6,n as u64);add(if ok{7}else{8},1);if !ok{add(if repeat{14}else{15},1);}}
pub(crate) fn skipped(n:usize){add(9,1);add(10,n as u64);}
pub(crate) fn seeded(){add(13,1);}
pub(crate) fn report(){
    if !enabled(){return;}
    let b=book();let [creates,unlocks,stream_hits,stream_bytes,wc_hits,wc_bytes,checked_bytes,checks_ok,checks_failed,skips,skipped_bytes,unmatched_locks,disabled,seeded,repeat_mismatch,seed_failed,budget_refused]=STATS.each_ref().map(|v|v.load(Relaxed));
    tracing::info!(creates,unlocks,stream_hits,stream_bytes,wc_hits,wc_bytes,checked_bytes,checks_ok,checks_failed,skips,skipped_bytes,unmatched_locks,disabled,seeded,repeat_mismatch,seed_failed,budget_refused,wc_finals=b.finals.len(),open=b.opens.len(),invalid=b.invalid,fault_epoch=epoch(),skip=skip(),"stage68 producer finality census");
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn stage68_final_range_reuse_and_partial_invalidation(){let mut b=Book::default();assert!(b.make(100,200));let old=b.token(105,195).unwrap();assert!(b.token(99,105).is_none());b.remove(150,151);assert!(b.token(105,110).is_none());assert!(b.make(100,200));assert_ne!(b.token(105,195),Some(old));}
    #[test]fn stage68_open_blocks_publication(){let mut b=Book::default();let r=Resource{start:100,len:100,bind:8,flags:4};b.opens.insert(1,Open{resource:r,generation:Some(1),lock:None});assert!(!b.make(150,160));assert!(b.make(200,210));b.opens.clear();assert!(b.make(150,160));}
    #[test]fn stage68_exact_proof_identity_and_revision(){let p=Proof{id:1,revision:1,epoch:1,from:64,to:100,token:Token{class:0,generation:1}};remember(p);assert!(held(p));assert!(!held(Proof{revision:2,..p}));assert!(!held(Proof{to:101,..p}));assert!(!held(Proof{token:Token{class:1,generation:1},..p}));forget(p);assert!(!held(p));}
    #[test]fn stage68_budget_does_not_reopen_old_frames(){
        let full=budget_next(0,3,AUDIT_UNITS).unwrap();assert!(budget_next(full,3,1).is_none());
        assert!(budget_next(full,2,1).is_none());assert_eq!(budget_next(full,4,2),Some((4<<16)|2));
    }
    #[test]fn stage68_readonly_exclusions(){let r=Resource{start:100,len:100,bind:8,flags:4};assert!(r.readonly());for bind in [0,0x80,0x88,0x104,0x108]{assert!(!Resource{bind,..r}.readonly());}for flags in [0,7,20,0x984]{assert!(!Resource{flags,..r}.readonly());}}
}
