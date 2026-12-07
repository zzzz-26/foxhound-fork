//! Stage 65: standalone WC buffer ownership, derived from Larp's wcheap
//! creation/ring/lock contract (GPL-3.0-or-later). Never infer GPU ownership
//! from descriptor coverage. A native allocation is optional and bounded.
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::{Acquire,Release,Relaxed}};
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

const MAX_OBJECT: u64=8<<20;
const MAX_NATIVE: u64=128<<20;
const MAX_PENDING: u64=64<<20;
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
struct Candidate { resource:usize, start:u64, len:u64, generation:u64 }
#[derive(Clone,Copy,Default)]
struct Creation { eligible:bool, first:Option<(usize,u64,u64)>, multiple:bool }
thread_local! {
    static CREATIONS:RefCell<Vec<Creation>>=const{RefCell::new(Vec::new())};
    static RINGS:Cell<u32>=const{Cell::new(0)};
}
static ARMED:AtomicBool=AtomicBool::new(false);
static STATS:[AtomicU64;8]=[const{AtomicU64::new(0)};8];
static CLASSIFY:[AtomicU64;5]=[const{AtomicU64::new(0)};5];
static LIVE:AtomicU64=AtomicU64::new(0);
#[derive(Default)]
struct State {
    candidates:BTreeMap<u64,Candidate>,
    native:BTreeMap<u64,Candidate>,
    pending:Vec<(ID3D12Resource,ID3D12Resource,u64)>,
    pending_bytes:u64,
}
static STATE:OnceLock<Mutex<State>>=OnceLock::new();
fn state()->std::sync::MutexGuard<'static,State>{STATE.get_or_init(Default::default).lock().unwrap_or_else(|e|e.into_inner())}
pub fn arm(){ARMED.store(true,Release);}
pub(crate) fn native_on()->bool{
    static ON:OnceLock<bool>=OnceLock::new();
    cfg!(feature="diagnostics") && ARMED.load(Acquire) && *ON.get_or_init(||crate::switch::on("VICTORY_STAGE65_NATIVE_WC")) && !crate::heapfeed::enabled()
}
fn class(bind:u16,flags:u16,allocates:bool,initial:bool,ring:bool)->bool{
    // Smaller than Larp's class: no special rings, initial data, or copy-only binds.
    allocates && !initial && !ring && matches!(bind,0x80|0x88) && flags&3<=1 && (flags>>3)&2==0 && flags&0x1f80!=0x980
}
pub fn ring(enter:bool){RINGS.with(|d|d.set(if enter{d.get().saturating_add(1)}else{d.get().saturating_sub(1)}));}
pub fn begin(bind:u16,flags:u16,allocates:bool,initial:bool){
    let eligible=class(bind,flags,allocates,initial,RINGS.with(Cell::get)!=0);
    CLASSIFY[0].fetch_add(1,Relaxed);if eligible{CLASSIFY[1].fetch_add(1,Relaxed);}
    CREATIONS.with_borrow_mut(|stack|stack.push(Creation{eligible,..Default::default()}));
}
pub(crate) fn registered(resource:usize,start:u64,len:u64){
    if !ARMED.load(Acquire){return;}
    CREATIONS.with_borrow_mut(|stack|if let Some(c)=stack.last_mut(){
        if c.first.is_some(){c.multiple=true;}else{c.first=Some((resource,start,len));}
    });
}
pub fn finish(ok:bool,start:usize,len:usize){
    let Some(c)=CREATIONS.with_borrow_mut(|stack|stack.pop()) else{return;};
    if !ok || !c.eligible || c.multiple || !ARMED.load(Acquire){return;}
    let Some((resource,a,n))=c.first else{CLASSIFY[2].fetch_add(1,Relaxed);return;};
    if a!=start as u64 || n!=len as u64 || n==0 || n>MAX_OBJECT{CLASSIFY[3].fetch_add(1,Relaxed);return;}
    let Some(generation)=crate::lifecycle64::wc_generation(start,len) else{CLASSIFY[4].fetch_add(1,Relaxed);return;};
    let mut s=state();
    if s.candidates.len()>=262144{return;}
    if meets(&s.candidates,a,n)||meets(&s.native,a,n){return;}
    s.candidates.insert(a,Candidate{resource,start:a,len:n,generation});
    STATS[0].fetch_add(1,Relaxed);STATS[1].fetch_add(n,Relaxed);
}
fn meets(map:&BTreeMap<u64,Candidate>,a:u64,n:u64)->bool{
    let Some(end)=a.checked_add(n) else{return true;};
    n!=0 && (map.range(..=a).next_back().is_some_and(|(_,c)|c.start+c.len>a)||map.range(a..end).next().is_some())
}
fn revoke(s:&mut State,a:u64,n:u64){
    let Some(end)=a.checked_add(n) else{return;};
    if n==0{return;}
    let first=s.candidates.range(..=a).next_back().filter(|(_,c)|c.start+c.len>a).map_or(a,|(&k,_)|k);
    let keys:Vec<_>=s.candidates.range(first..end).map(|(&k,_)|k).collect();
    for k in keys {s.candidates.remove(&k);STATS[2].fetch_add(1,Relaxed);}
}
pub(crate) fn overlap(a:u64,n:u64)->bool{
    native_on()&&crate::lifecycle64::wc_intersects(a as usize,n as usize)&&meets(&state().native,a,n)
}
pub(crate) fn reject_native(a:usize,n:usize){if overlap(a as u64,n as u64){stop("unhandled CPU read or write",a as u64,n as u64);}}
pub(crate) fn stop(reason:&str,a:u64,n:u64)->!{crate::host::fail(format_args!("stage65 standalone WC: {reason} at {a:#x}+{n:#x}; disable VICTORY_STAGE65_NATIVE_WC"))}
pub fn cpu_access(a:usize,n:usize){
    if !ARMED.load(Acquire)||n==0{return;}
    // Most CPU activity is outside the WC reservation; reject before locking.
    if !crate::lifecycle64::wc_intersects(a,n){return;}
    let mut s=state();let conflict=meets(&s.native,a as u64,n as u64);
    revoke(&mut s,a as u64,n as u64);drop(s);
    if conflict{stop("CPU access to native buffer",a as u64,n as u64);}
}
pub(crate) fn unregister(resource:usize,a:u64){
    if !ARMED.load(Acquire){return;}
    let mut s=state();
    if s.candidates.get(&a).is_some_and(|c|c.resource==resource){s.candidates.remove(&a);}
    if s.native.get(&a).is_some_and(|c|c.resource==resource){s.native.remove(&a);STATS[5].fetch_add(1,Relaxed);}
}
pub(crate) fn allocation_free(a:usize,n:usize){cpu_access(a,n);}
pub(crate) fn candidate(resource:usize,a:u64,n:u64)->bool{
    if !native_on(){return false;}
    let s=state();s.candidates.get(&a).is_some_and(|c|c.resource==resource&&c.len==n)
}
/// Called with the registered/loose/exact tables excluding competing owners.
/// No queue work here: the initial snapshot is sent at the normal serialized
/// direct-queue submission boundary. Rejected admissions stay legacy.
pub(crate) fn admit(resource:usize,a:u64,n:u64,buffer:&ID3D12Resource)->bool{
    let Some(host)=crate::host::host() else{return false;};
    let Some(c)=({let s=state();s.candidates.get(&a).copied().filter(|c|c.resource==resource&&c.len==n)}) else{return false;};
    if crate::lifecycle64::wc_generation(a as usize,n as usize)!=Some(c.generation) || LIVE.load(Relaxed)+n>MAX_NATIVE {return false;}
    let Some((upload,data))=host.upload_buffer(n) else{return false;};
    let bytes=unsafe{std::slice::from_raw_parts_mut(data,n as usize)};
    if !crate::host::read_into(a as *const u8,bytes){return false;}
    // A producer or lock racing the snapshot revokes the candidate. Do not
    // hold the ownership mutex across any host memory access/driver call.
    let mut s=state();
    if s.candidates.get(&a)!=Some(&c)||crate::lifecycle64::wc_generation(a as usize,n as usize)!=Some(c.generation)
        || s.pending_bytes+n>MAX_PENDING||LIVE.load(Relaxed)+n>MAX_NATIVE{return false;}
    s.candidates.remove(&a);s.native.insert(a,c);
    s.pending.push((buffer.clone(),upload,n));s.pending_bytes+=n;
    LIVE.fetch_add(n,Relaxed);STATS[3].fetch_add(1,Relaxed);STATS[4].fetch_add(n,Relaxed);
    tracing::info!(start=format_args!("{a:#x}"),bytes=n,generation=c.generation,"stage65 standalone native WC buffer admitted");true
}
pub(crate) fn dropped(n:u64){LIVE.fetch_sub(n,Relaxed);}
pub(crate) fn take_uploads()->Vec<(ID3D12Resource,ID3D12Resource,u64)>{
    if !native_on(){return Vec::new();}
    let mut s=state();s.pending_bytes=0;std::mem::take(&mut s.pending)
}
pub(crate) fn uploaded(n:u64){STATS[6].fetch_add(n,Relaxed);}
pub(crate) fn refused(){STATS[7].fetch_add(1,Relaxed);}
pub(crate) fn report(){
    if !ARMED.load(Acquire){return;}
    let s=state();let [candidates,candidate_bytes,revoked,admitted,admitted_bytes,released,initial_upload_bytes,refused]=STATS.each_ref().map(|x|x.load(Relaxed));
    let [creations,class_eligible,no_registration,shape_refused,generation_refused]=CLASSIFY.each_ref().map(|x|x.load(Relaxed));
    tracing::info!(creations,class_eligible,no_registration,shape_refused,generation_refused,candidates,candidate_bytes,revoked,admitted,admitted_bytes,released,initial_upload_bytes,refused,live_bytes=LIVE.load(Relaxed),pending_bytes=s.pending_bytes,eligible_now=s.candidates.len(),native_now=s.native.len(),"stage65 WC ownership census");
}
#[test] fn stage65_class_excludes_rings_readback_initial_and_borrowed(){
    assert!(class(0x88,0,true,false,false));assert!(class(0x80,1,true,false,false));
    assert!(!class(0x88,0,true,false,true));assert!(!class(0x88,16,true,false,false));
    assert!(!class(0x88,0,true,true,false));assert!(!class(0x88,0,false,false,false));assert!(!class(0x108,0,true,false,false));
    assert!(!class(0x88,0x980,true,false,false));
}
#[test] fn stage65_overlap_revoke(){
    let mut s=State::default();s.candidates.insert(100,Candidate{resource:1,start:100,len:20,generation:1});
    assert!(!meets(&s.candidates,120,5));assert!(meets(&s.candidates,119,2));revoke(&mut s,105,1);assert!(s.candidates.is_empty());
}
