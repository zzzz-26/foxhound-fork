//! Stage 65: standalone WC buffer ownership, derived from Larp's wcheap
//! creation/ring/lock contract (GPL-3.0-or-later). Never infer GPU ownership
//! from descriptor coverage. A native allocation is optional and bounded.
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap,BTreeSet};
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::{Acquire,Release,Relaxed}};
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

const MAX_OBJECT: u64=8<<20;
const MAX_NATIVE: u64=128<<20;
const MAX_PENDING: u64=64<<20;
// Stable cuts survive resource release: a descriptor that was made beside a
// taken resource must not silently resolve to a newly enlarged window later.
const MAX_CUTS:usize=16384;
const CUT_ALIGN:u64=256;
// A native resource owns complete physical-sized buffer pages, not a
// byte-sized island with an exclusion rounded out over its neighbours.
// Keep the existing tiled-window path usable on either side of each cut.
const OWNER_PAGE:u64=64<<10;
static PAGE_STATS:[AtomicU64;4]=[const{AtomicU64::new(0)};4];
static RESOLVER_STATS:[AtomicU64;5]=[const{AtomicU64::new(0)};5];
static HAS_CUTS:AtomicBool=AtomicBool::new(false);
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
    cuts:BTreeSet<u64>,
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
pub(crate) fn page_policy()->bool{
    static ON:OnceLock<bool>=OnceLock::new();
    *ON.get_or_init(||crate::switch::on("VICTORY_STAGE67_WC_PAGE_OWNERS"))
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
enum PageClass { Exclusive, Small, Partial }
fn page_class(a:u64,n:u64)->PageClass{
    if n<OWNER_PAGE {return PageClass::Small;}
    if a%OWNER_PAGE!=0 || n%OWNER_PAGE!=0 || a.checked_add(n).is_none(){return PageClass::Partial;}
    PageClass::Exclusive
}
pub(crate) fn batch_on()->bool{
    static ON:OnceLock<bool>=OnceLock::new();
    page_policy() && *ON.get_or_init(||crate::switch::on("VICTORY_STAGE67_WC_BATCH"))
}
pub(crate) fn resolver_on()->bool{
    static ON:OnceLock<bool>=OnceLock::new();
    native_on() && (page_policy() || *ON.get_or_init(||crate::switch::on("VICTORY_STAGE66_WC_RESOLVER")))
}
/// Window origins remain 256-byte aligned so a shifted root CBV or raw
/// descriptor preserves the original address alignment. The padding is
/// not a claim of GPU ownership; it is only an exclusion for loose windows.
pub(crate) fn cut_bounds(a:u64,n:u64)->Option<(u64,u64)>{
    if n==0{return None;}
    Some((a & !(CUT_ALIGN-1),a.checked_add(n)?.checked_next_multiple_of(CUT_ALIGN)?))
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
enum WindowPlan{Keep,Clip(u64,u64),Reject(&'static str)}
// Larp's shadow::window_reach distinguishes the reach of an ask from its
// rounded window. Unlike Larp's overlapping mirrors, carve a disjoint
// segment here, never allowing a root to lose any of its original suffix.
fn window_plan(s:&State,a:u64,b:u64,start:u64,len:u64,root:bool)->WindowPlan{
    let Some(last)=start.checked_add(len) else{return WindowPlan::Reject("window extent overflow");};
    if a<start || a>=b || b>last{return WindowPlan::Reject("invalid window reach");}
    let reach=if root{last}else{b};
    if meets(&s.native,a,reach-a){return WindowPlan::Reject("actual window reach intersects native allocation");}
    let lo=s.cuts.range(start..=a).next_back().copied().unwrap_or(start);
    let hi=s.cuts.range(reach..=last).next().copied().unwrap_or(last);
    // Cuts remain after a free, but only live native ranges are excluded.
    // A request spanning historical cuts can retain its original reach.
    if meets(&s.native,lo,hi-lo){return WindowPlan::Reject("alignment padding intersects native allocation");}
    if lo==start && hi==last{WindowPlan::Keep}else{WindowPlan::Clip(lo,hi-lo)}
}
/// Called while the loose table is write-locked. Admission holds its read
/// guard until publication, so no new native range can appear mid-plan.
pub(crate) fn resolve_window(a:u64,b:u64,start:u64,len:u64,root:bool)->(u64,u64){
    if !resolver_on() || !crate::lifecycle64::wc_intersects(start as usize,len as usize){return (start,len);}
    let plan={let s=state();window_plan(&s,a,b,start,len,root)};
    match plan{
        WindowPlan::Keep=>(start,len),
        WindowPlan::Clip(lo,n)=>{
            let count=RESOLVER_STATS[0].fetch_add(1,Relaxed)+1;
            RESOLVER_STATS[1].fetch_add(len-n,Relaxed);
            if count<=16 || count.is_power_of_two(){tracing::info!(request=format_args!("{a:#x}"),request_bytes=b-a,root,nominal=format_args!("{start:#x}"),nominal_bytes=len,chosen=format_args!("{lo:#x}"),chosen_bytes=n,count,"stage66 allocation-aware loose window");}
            (lo,n)
        }
        WindowPlan::Reject(reason)=>{
            RESOLVER_STATS[2].fetch_add(1,Relaxed);
            tracing::error!(request=format_args!("{a:#x}"),request_bytes=b-a,root,nominal=format_args!("{start:#x}"),nominal_bytes=len,reason,"stage66 unresolved WC access");
            stop(reason,a,if root{start.saturating_add(len).saturating_sub(a)}else{b-a});
        }
    }
}
// Probe under a loose-table reader. Only an already-published disjoint
// owner may be returned; new allocation always re-plans under the writer.
pub(crate) fn probe_window(a:u64,b:u64,start:u64,len:u64,root:bool)->Option<(u64,u64)>{
    if !resolver_on() || !HAS_CUTS.load(Acquire) || !crate::lifecycle64::wc_intersects(start as usize,len as usize){return None;}
    match window_plan(&state(),a,b,start,len,root){WindowPlan::Clip(lo,n)=>Some((lo,n)),_=>None}
}
pub(crate) fn window_hit(){RESOLVER_STATS[4].fetch_add(1,Relaxed);}
pub(crate) fn padded_view(){RESOLVER_STATS[3].fetch_add(1,Relaxed);}
fn class(bind:u16,flags:u16,allocates:bool,initial:bool,ring:bool)->bool{
    // Smaller than Larp's class: no special rings, initial data, or copy-only binds.
    allocates && !initial && !ring && matches!(bind,0x80|0x88) && flags&3<=1 && (flags>>3)&2==0 && flags&0x1f80!=0x980
}
pub fn in_ring()->bool{RINGS.with(Cell::get)!=0}
pub fn ring(enter:bool){RINGS.with(|d|d.set(if enter{d.get().saturating_add(1)}else{d.get().saturating_sub(1)}));}
pub fn begin(bind:u16,flags:u16,allocates:bool,initial:bool){
    if crate::final68::enabled(){return;}
    let eligible=class(bind,flags,allocates,initial,RINGS.with(Cell::get)!=0);
    CLASSIFY[0].fetch_add(1,Relaxed);if eligible{CLASSIFY[1].fetch_add(1,Relaxed);}
    CREATIONS.with_borrow_mut(|stack|stack.push(Creation{eligible,..Default::default()}));
}
pub(crate) fn registered(resource:usize,start:u64,len:u64){
    if crate::final68::enabled() || !ARMED.load(Acquire){return;}
    CREATIONS.with_borrow_mut(|stack|if let Some(c)=stack.last_mut(){
        if c.first.is_some(){c.multiple=true;}else{c.first=Some((resource,start,len));}
    });
}
pub fn finish(ok:bool,start:usize,len:usize){
    if crate::final68::enabled(){return;}
    let Some(c)=CREATIONS.with_borrow_mut(|stack|stack.pop()) else{return;};
    if !ok || !c.eligible || c.multiple || !ARMED.load(Acquire){return;}
    let Some((resource,a,n))=c.first else{CLASSIFY[2].fetch_add(1,Relaxed);return;};
    if a!=start as u64 || n!=len as u64 || n==0 || n>MAX_OBJECT{CLASSIFY[3].fetch_add(1,Relaxed);return;}
    let Some(generation)=crate::lifecycle64::wc_generation(start,len) else{CLASSIFY[4].fetch_add(1,Relaxed);return;};
    // The allocator generation covers this exact registration's full
    // extent. Reject any partial page before a native resource is made;
    // small or unaligned objects continue using the legacy renderer.
    if page_policy(){
        match page_class(a,n){
            PageClass::Small=>{PAGE_STATS[0].fetch_add(1,Relaxed);return;}
            PageClass::Partial=>{PAGE_STATS[1].fetch_add(1,Relaxed);return;}
            PageClass::Exclusive=>{PAGE_STATS[2].fetch_add(1,Relaxed);PAGE_STATS[3].fetch_add(n,Relaxed);}
        }
    }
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
    if crate::final68::enabled(){crate::final68::invalidate(a,n);return;}
    if !ARMED.load(Acquire)||n==0{return;}
    // Most CPU activity is outside the WC reservation; reject before locking.
    if !crate::lifecycle64::wc_intersects(a,n){return;}
    let mut s=state();let conflict=meets(&s.native,a as u64,n as u64);
    revoke(&mut s,a as u64,n as u64);drop(s);
    if conflict{stop("CPU access to native buffer",a as u64,n as u64);}
}
pub(crate) fn unregister(resource:usize,a:u64){
    if crate::final68::enabled() || !ARMED.load(Acquire){return;}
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
    if page_policy() && page_class(a,n)!=PageClass::Exclusive{return false;}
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
        || s.pending_bytes+n>MAX_PENDING||LIVE.load(Relaxed)+n>MAX_NATIVE||meets(&s.native,a,n){return false;}
    if resolver_on(){
        let Some((lo,hi))=cut_bounds(a,n) else{return false;};
        // Unlike Stage 66, no exclusion bytes outside the owner itself.
        if page_policy() && (lo!=a || hi!=a+n){return false;}
        if s.cuts.len()+2>MAX_CUTS{return false;}
        s.cuts.insert(lo);s.cuts.insert(hi);HAS_CUTS.store(true,Release);
    }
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
    if crate::final68::enabled(){return;}
    if !ARMED.load(Acquire){return;}
    let s=state();let [candidates,candidate_bytes,revoked,admitted,admitted_bytes,released,initial_upload_bytes,refused]=STATS.each_ref().map(|x|x.load(Relaxed));
    let [creations,class_eligible,no_registration,shape_refused,generation_refused]=CLASSIFY.each_ref().map(|x|x.load(Relaxed));
    tracing::info!(creations,class_eligible,no_registration,shape_refused,generation_refused,candidates,candidate_bytes,revoked,admitted,admitted_bytes,released,initial_upload_bytes,refused,live_bytes=LIVE.load(Relaxed),pending_bytes=s.pending_bytes,eligible_now=s.candidates.len(),native_now=s.native.len(),"stage65 WC ownership census");
    if page_policy(){
        let [small_legacy,partial_page_legacy,exclusive_candidates,exclusive_candidate_bytes]=PAGE_STATS.each_ref().map(|x|x.load(Relaxed));
        let [initial_batches,initial_objects,initial_bytes]=crate::heapfeed::native_batch_stats();
        tracing::info!(small_legacy,partial_page_legacy,exclusive_candidates,exclusive_candidate_bytes,owner_page_bytes=OWNER_PAGE,batch=batch_on(),initial_batches,initial_objects,initial_bytes,"stage67 page-exclusive WC ownership census");
    }
    if resolver_on(){
        let [segmented_asks,logical_padding_avoided,rejected,padded_views,segmented_hits]=RESOLVER_STATS.each_ref().map(|x|x.load(Relaxed));
        tracing::info!(segmented_asks,logical_padding_avoided,rejected,padded_views,segmented_hits,stable_cuts=s.cuts.len(),"stage66 WC backing resolver census");
    }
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

#[test] fn stage66_window_reach_and_stable_cuts(){
    let mut s=State::default();
    let start=0x759c00000;let a=0x759de0000;let n=154892;
    s.native.insert(a,Candidate{resource:1,start:a,len:n,generation:46});
    let (lo,hi)=cut_bounds(a,n).unwrap();s.cuts.extend([lo,hi]);
    let end=start+0x400000;
    assert_eq!(window_plan(&s,start+256,start+512,start,0x400000,false),WindowPlan::Clip(start,lo-start));
    assert_eq!(window_plan(&s,hi+256,hi+512,start,0x400000,true),WindowPlan::Clip(hi,end-hi));
    assert!(matches!(window_plan(&s,a-256,a-128,start,0x400000,true),WindowPlan::Reject(_)));
    assert!(matches!(window_plan(&s,a-16,a+16,start,0x400000,false),WindowPlan::Reject(_)));
    assert!(matches!(window_plan(&s,a+n,a+n+1,start,0x400000,false),WindowPlan::Reject(_)));
    s.native.clear();
    assert_eq!(window_plan(&s,hi+256,hi+512,start,0x400000,true),WindowPlan::Clip(hi,end-hi));
    assert_eq!(window_plan(&s,start+256,start+512,start,0x400000,false),WindowPlan::Clip(start,lo-start));
}

#[test] fn stage67_page_policy_replays_loading_failure(){
    // Exact Stage 66 failure: the four-byte counter precedes a distinct
    // 124-byte ask. It never enters the native map with page ownership.
    let a=0xd67300f70;let request=0xd67300f80;let start=0xd67000000;
    assert_eq!(page_class(a,4),PageClass::Small);
    assert_eq!(window_plan(&State::default(),request,request+124,start,0x400000,false),WindowPlan::Keep);
    assert_eq!(page_class(0xd5c980000,0x200000),PageClass::Exclusive);
    assert_eq!(page_class(0xda1566500,1573888),PageClass::Partial);
    assert_eq!(page_class(0xd908c4400,65544),PageClass::Partial);
}
#[test] fn stage67_page_cuts_keep_tiled_window_geometry(){
    let mut s=State::default();let start=0xd5c800000;let a=0xd5c980000;let n=0x200000;
    assert_eq!(page_class(a,n),PageClass::Exclusive);
    s.native.insert(a,Candidate{resource:1,start:a,len:n,generation:105});
    s.cuts.extend([a,a+n]);
    assert_eq!(window_plan(&s,start+0x30000,start+0x7b000,start,0x400000,false),WindowPlan::Clip(start,0x180000));
    assert_eq!(window_plan(&s,a+n,a+n+124,start,0x400000,true),WindowPlan::Clip(a+n,0x80000));
    assert!(matches!(window_plan(&s,a-4,a+4,start,0x400000,false),WindowPlan::Reject(_)));
    assert!(matches!(window_plan(&s,a-4,a,start,0x400000,true),WindowPlan::Reject(_)));
}
#[test] fn stage67_page_policy_no_overflow_or_padding(){
    assert_eq!(page_class(0,0),PageClass::Small);
    assert_eq!(page_class(u64::MAX & !(OWNER_PAGE-1),OWNER_PAGE),PageClass::Partial);
    for a in [OWNER_PAGE,OWNER_PAGE+256,2*OWNER_PAGE] {
        for n in [4,OWNER_PAGE,OWNER_PAGE+4,2*OWNER_PAGE] {
            if page_class(a,n)==PageClass::Exclusive{assert_eq!(cut_bounds(a,n),Some((a,a+n)));}
        }
    }
}
