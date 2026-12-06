//! Stage 55: opt-in device-local graphics heap feed. The exact-image hook
//! front end supplies producer snapshots; no persistent host mirror is
//! made for admitted bindings. This is intentionally a restricted trial:
//! no unproved mixed writable owners (except the explicit diagnostic trial),
//! live remapping, or unproved typed-grid aliases.
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::{Acquire, Release, Relaxed}};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};
use windows::Win32::Foundation::CloseHandle;
use windows::core::Interface;
use crate::shadow::Shadow;

pub(crate) const SIZE: u64 = 174 << 20;
const CHUNK: usize = 64 << 10;
const IN_FLIGHT: u64 = 256 << 20;
static START: AtomicU64 = AtomicU64::new(0);
static END: AtomicU64 = AtomicU64::new(0);
static OWNER: OnceLock<Arc<Shadow>> = OnceLock::new();
// The trial is monotonic: either the first eligible owner is admitted or
// ordinary backing wins for this process. Never switch a live mirror by
// merely changing the registry entry: already-recorded descriptors/lists
// and pending GPU writes may still reference it.
static REFUSED_FINAL: AtomicBool = AtomicBool::new(false);
type OwnershipProbe = fn(u64,u64)->Option<Vec<(usize,usize)>>;
static OWNERSHIP_PROBE: OnceLock<OwnershipProbe> = OnceLock::new();
static STARTUP: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
fn early_feed()->bool {
    static ON:OnceLock<bool>=OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE56_EARLY_FEED"))
}
fn bootstrap()->bool {
    static ON:OnceLock<bool>=OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE56_BOOTSTRAP"))
}
pub(crate) fn set_ownership_probe(probe:OwnershipProbe) { let _=OWNERSHIP_PROBE.set(probe); }
// Before the admission decision, keep the old trial restrictions: a
// descriptor recorded during submission preparation can activate the feed.
// Once admission is refused there is no possible future activation, so the
// ordinary asynchronous sender and card transformations can resume safely.
fn trial_restricts(on:bool,early:bool,hooked:bool,refused:bool)->bool {
    on && (!early || (hooked && !refused))
}
pub(crate) fn restrict_submission()->bool {
    trial_restricts(enabled(),early_feed(),crate::heapfeed_audit::on(),REFUSED_FINAL.load(Acquire))
}
fn valid_card_map(ranges:&[(usize,usize)],at:u64,n:u64)->bool {
    let Some(end)=at.checked_add(n) else {return false;};
    !ranges.is_empty() && ranges.iter().all(|&(a,b)| a<b && a as u64>=at && b as u64<=end)
}
fn probe_cards(at:u64,n:u64)->Option<Vec<(usize,usize)>> {
    STARTUP[0].fetch_add(1,Relaxed);
    let map=OWNERSHIP_PROBE.get().and_then(|probe| probe(at,n));
    let Some(map)=map.filter(|v|valid_card_map(v,at,n)) else {
        STARTUP[1].fetch_add(1,Relaxed);return None;
    };
    STARTUP[2].fetch_add(1,Relaxed);
    Some(normalize(&map))
}
fn establish_cards(f:&mut Feed,at:u64,n:u64)->bool {
    if f.cards_seen && valid_card_map(&f.cards,at,n) {return true;}
    if let Some(map)=probe_cards(at,n) {
        f.cards=map; f.cards_seen=true;
        tracing::info!(start=format_args!("{at:#x}"),bytes=n,ranges=?f.cards,"stage56 early GPU ownership established");
        true
    } else {false}
}
static STATS: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
fn add(i: usize,n: u64) { STATS[i].fetch_add(n,Relaxed); }
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE55_HEAP_FEED"))
}
fn checking() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE55_FEED_CHECK"))
}
pub(crate) fn active() -> bool { END.load(Acquire) != 0 }
fn clipped(start:u64,end:u64,at:u64,n:u64)->Option<(usize,usize)> {
    let a=start.max(at); let b=end.min(at.checked_add(n)?);
    (a<b).then_some((a as usize,b as usize))
}
pub(crate) fn overlaps(at:u64,n:u64)->bool {
    let end=END.load(Acquire);
    end!=0 && clipped(START.load(Relaxed),end,at,n).is_some()
}
pub(crate) fn holding(at:u64,n:u64)->Option<&'static Arc<Shadow>> {
    let end=END.load(Acquire);
    if end==0 || at<START.load(Relaxed) || at.checked_add(n.max(1))?>end { return None; }
    OWNER.get()
}
pub(crate) fn candidate(at:u64,n:u64)->bool {
    enabled() && (!early_feed() || !REFUSED_FINAL.load(Acquire)) && crate::heapfeed_audit::on() && n==SIZE && at!=0 && at.is_multiple_of(CHUNK as u64)
        && at.checked_add(n).is_some_and(|end|end<=1u64<<32)
}
pub(crate) fn refuse(why:&str) {
    if early_feed() { REFUSED_FINAL.store(true,Release); }
    if STATS[0].fetch_add(1,Relaxed)==0 { tracing::warn!(why,ordinary_submission_restored=early_feed(),"stage55 graphics heap feed admission refused; ordinary mirrors retained"); }
}
pub(crate) fn stop(why:&str,at:u64,n:u64)->! {
    // Never try to reconstruct a CPU mirror after GPU-only writes have
    // escaped. The experiment is recoverable by restarting with it off.
    crate::host::fail(format_args!("stage55 heap feed: {why} at {at:#x}+{n:#x}; disable VICTORY_STAGE55_HEAP_FEED"))
}

/// Exact, sorted union. Adjacent intervals merge; holes are never uploaded.
fn insert(ranges:&mut Vec<(usize,usize)>,a:usize,b:usize) {
    if a>=b {return;}
    let first=ranges.partition_point(|&(_,hi)|hi<a);
    let mut lo=a; let mut hi=b; let mut last=first;
    while last<ranges.len() && ranges[last].0<=hi {
        lo=lo.min(ranges[last].0); hi=hi.max(ranges[last].1); last+=1;
    }
    ranges.splice(first..last,[(lo,hi)]);
}
fn normalize(ranges:&[(usize,usize)]) -> Vec<(usize,usize)> {
    let mut v=Vec::new(); for &(a,b) in ranges {insert(&mut v,a,b);} v
}
fn outside(a:usize,b:usize,skip:&[(usize,usize)])->Vec<(usize,usize)> {
    let mut out=Vec::new(); let mut at=a;
    for &(lo,hi) in skip {
        if hi<=at {continue;} if lo>=b {break;}
        if lo>at {out.push((at,lo.min(b)));}
        at=at.max(hi).min(b); if at==b {break;}
    }
    if at<b {out.push((at,b));} out
}
struct Page { data:Box<[u8]>, ranges:Vec<(usize,usize)> }
impl Page {
    fn new()->Self {Self{data:vec![0;CHUNK].into_boxed_slice(),ranges:Vec::new()}}
}
// Bounded CPU snapshot recycling. A page is returned only after its exact
// valid ranges have been copied into independent upload memory. The GPU
// never sees the CPU page, so reuse requires no GPU fence. Unwritten holes
// remain inaccessible: only ranges inserted by written() are published.
const RECYCLE_LIMIT:usize=128;
static RECYCLE_STATS:[AtomicU64;3]=[const{AtomicU64::new(0)};3];
fn recycle_on()->bool {
    static ON:OnceLock<bool>=OnceLock::new();
    *ON.get_or_init(||crate::switch::on("VICTORY_STAGE60_PAGE_REUSE"))
}
struct Feed {
    initial:Option<ID3D12Resource>,
    pages:BTreeMap<usize,Page>,
    recycled:Vec<Page>,
    cards:Vec<(usize,usize)>,
    cards_seen:bool,
    regions:Vec<(usize,usize)>,
    transient:Option<(usize,usize)>,
    model:Option<Vec<u8>>,
    check_cursor:usize,
    range_count:usize,
}
static FEED:Mutex<Feed>=Mutex::new(Feed{initial:None,pages:BTreeMap::new(),recycled:Vec::new(),cards:Vec::new(),cards_seen:false,
    regions:Vec::new(),transient:None,model:None,check_cursor:0,range_count:0});
fn state()->std::sync::MutexGuard<'static,Feed>{ FEED.lock().unwrap_or_else(|e|e.into_inner()) }

/// Called while the registered/loose/exact tables exclude overlapping
/// published owners. The initial snapshot is captured before publication;
/// a producer racing it takes the same mutex and queues its newer bytes.
pub(crate) fn activate(shadow:Arc<Shadow>)->bool {
    let (at,len)=shadow.span();
    if !candidate(at,len) || active() {return false;}
    if crate::inplace::shown_bytes(at as usize,len as usize)!=Some(len) {
        refuse("graphics allocation not fully shown");return false;
    }
    let Some(host)=crate::host::host() else {refuse("host unavailable");return false;};
    let Some((upload,data))=host.upload_buffer(len) else {refuse("initial upload allocation");return false;};
    let mut f=state();
    if active() {return false;}
    if early_feed() {
        // A pre-admission flip could have observed a partially initialized
        // array. The exact-image probe must certify the initial map anew.
        f.cards_seen=false; f.cards.clear();
        if !establish_cards(&mut f,at,len) {
            // Before the first ownership map there can be no GPU writes.
            // This is a read-only startup phase, not a guessed ownership map.
            // gpu_write must establish a real map or stop before recording.
            if !bootstrap() {refuse("GPU ownership unavailable at first binding");return false;}
            f.cards.clear(); f.cards_seen=false;
            STARTUP[3].fetch_add(1,Relaxed);
            tracing::info!(start=format_args!("{at:#x}"),bytes=len,"stage56 read-only feed bootstrap; ownership required before first GPU write");
        }
    } else if !f.cards_seen {refuse("GPU ownership not announced before admission");return false;}
    // The only read into the initial upload; no WC reads. With verification
    // enabled keep a separate CPU model (diagnostic only).
    let bytes=unsafe {std::slice::from_raw_parts_mut(data,len as usize)};
    // Read each byte of the initial image once; never read back WC upload
    // memory to build the diagnostic model.
    let mut initial_audit=None;
    if checking() || audit_on() {
        // A complete model permits verification of the actual complement of
        // the producer-announced GPU map, including late bootstrap maps.
        // Snapshot guest bytes once, before publication. Never read WC memory.
        let mut model=vec![0;len as usize];
        if !crate::host::read_into(at as *const u8,&mut model) {refuse("initial title bytes unavailable");return false;}
        bytes.copy_from_slice(&model);
        if checking() && audit_on(){
            initial_audit=Some(Audit{expected:model.clone(),readback:None});
            f.model=Some(model);
        } else if checking(){f.model=Some(model);}
        else{initial_audit=Some(Audit{expected:model,readback:None});}
    } else if !crate::host::read_into(at as *const u8,bytes) {
        refuse("initial title bytes unavailable");return false;
    }
    if ADMIT_INVALID.load(Acquire){refuse("memory remapped during initial snapshot");f.model=None;return false;}
    if let Some(audit)=initial_audit {*audit_lock()=Some(audit);}
    f.initial=Some(upload);
    if OWNER.set(shadow).is_err() {stop("second canonical owner",at,len);}
    START.store(at,Relaxed);END.store(at+len,Release);
    add(1,len);
    tracing::info!(start=format_args!("{at:#x}"),bytes=len,check=checking(),"stage55 canonical device-local graphics heap admitted; no persistent CPU twin");
    true
}

/// Called after the title has produced the bytes, with exact-range hooks.
/// One chunk allocated per touched 64 KiB, at most SIZE live pending bytes.
/// Later overlapping announcements overwrite the same bytes in order.
pub(crate) fn written(at:usize,n:usize) {
    if !restrict_submission() || n==0 {return;}
    // Take the lock even during initial admission if the announcement
    // overlaps the candidate being filled. Otherwise hot reject by bounds.
    let end=END.load(Acquire);
    if end==0 {
        let admitting=ADMIT_END.load(Acquire);
        if clipped(ADMIT_START.load(Relaxed),admitting,at as u64,n as u64).is_none() && !overlaps(at as u64,n as u64){return;}
    } else if !overlaps(at as u64,n as u64) {return;}
    let mut f=state();
    let base=START.load(Relaxed) as usize;
    let Some((a,b))=clipped(base as u64,END.load(Acquire),at as u64,n as u64) else {return;};
    let runs=outside(a,b,&f.cards);
    add(2,1);add(3,(b-a) as u64);
    let mut copied=0;
    for (lo,hi) in runs {
        let mut pos=lo;
        while pos<hi {
            let page=(pos-base)/CHUNK;let offset=(pos-base)%CHUNK;
            let count=(CHUNK-offset).min(hi-pos);
            let Feed{pages,recycled,..}=&mut *f;
            let p=pages.entry(page).or_insert_with(|| {
                if let Some(p)=recycled.pop(){
                    RECYCLE_STATS[0].fetch_add(1,Relaxed);
                    p
                } else {
                    if recycle_on(){RECYCLE_STATS[1].fetch_add(1,Relaxed);}
                    Page::new()
                }
            });
            if !crate::host::read_into(pos as *const u8,&mut p.data[offset..offset+count]) {
                stop("announced bytes unavailable",pos as u64,count as u64);
            }
            let previous=p.ranges.len();
            insert(&mut p.ranges,offset,offset+count);
            let current=p.ranges.len();
            f.range_count=f.range_count-previous+current;
            if f.range_count>131072 {stop("pending exact-range metadata limit",pos as u64,count as u64);}
            if checking() {
                // Split the field borrows explicitly; model is the last
                // announced value, not a copy of actual GPU writes.
                let Feed{pages,model,..}=&mut *f;
                if let Some(model)=model {model[pos-base..pos-base+count].copy_from_slice(&pages[&page].data[offset..offset+count]);}
            }
            copied+=count;pos+=count;
        }
    }
    add(4,copied as u64);add(5,(b-a-copied) as u64);
    STATS[6].fetch_max((f.pages.len()*CHUNK) as u64,Relaxed);
}
// A producer which arrives during the initial snapshot must wait for the
// mutex instead of incorrectly skipping it because END isn't published.
static ADMIT_INVALID:AtomicBool=AtomicBool::new(false);
static ADMIT_START:AtomicU64=AtomicU64::new(0);
static ADMIT_END:AtomicU64=AtomicU64::new(0);
pub(crate) struct Admitting;
impl Admitting {
    pub(crate) fn begin(at:u64,n:u64)->Self {ADMIT_INVALID.store(false,Release);ADMIT_START.store(at,Relaxed);ADMIT_END.store(at+n,Release);Self}
}
impl Drop for Admitting {fn drop(&mut self){ADMIT_END.store(0,Release);}}

pub(crate) fn memory_changed(at:u64,n:u64){
    if !enabled(){return;}
    if overlaps(at,n){stop("live canonical memory remapped or freed",at,n);}
    let end=ADMIT_END.load(Acquire);
    if clipped(ADMIT_START.load(Relaxed),end,at,n).is_some(){
        ADMIT_INVALID.store(true,Release);
        // Wait out initial publication; if it already succeeded, fail closed.
        let _f=state();
        if overlaps(at,n){stop("canonical memory changed during admission",at,n);}
    } else if overlaps(at,n){stop("live canonical memory remapped or freed",at,n);}
}
pub(crate) fn cards_own(ranges:&[(usize,usize)]) {
    if !restrict_submission(){return;}
    let mut f=state();let next=normalize(ranges);
    if early_feed() {
        if !active() {
            // A flip before initialization can name no buffers. Such a flip
            // is not proof that the heap has no GPU-owned memory.
            f.cards_seen=!next.is_empty(); f.cards=next; return;
        }
        let a=START.load(Relaxed); let b=END.load(Acquire);
        if !valid_card_map(&next,a,b-a) {
            if f.cards_seen {stop("incomplete ownership map after admission",a,b-a);}
            return;
        }
        if !f.cards_seen {
            // A flip's filtered array alone could omit a not-yet-initialized
            // slot. Require the complete probe to agree before publishing.
            if probe_cards(a,b-a).as_ref()!=Some(&next){return;}
            // Bootstrap permitted no GPU writes. Pending CPU snapshots may
            // initialize these bytes; keep them ordered ahead of the first
            // consuming submission. Later announcements exclude this map.
            f.cards=next; f.cards_seen=true;
            STARTUP[4].fetch_add(1,Relaxed);
            tracing::info!(start=format_args!("{a:#x}"),ranges=?f.cards,"stage56 first flip established GPU ownership");
            return;
        }
    }
    if active() {
        // Do not let pending CPU bytes overwrite a newly GPU-owned range,
        // nor read stale title bytes after a GPU-owned range changes class.
        let (a,b)=(START.load(Relaxed),END.load(Acquire));
        let clip=|v:&[(usize,usize)]| v.iter().filter_map(|&(lo,hi)|clipped(a,b,lo as u64,(hi-lo) as u64)).collect::<Vec<_>>();
        if !f.cards_seen {
            if !f.pages.is_empty(){stop("first GPU ownership map arrived after pending writes",a,b-a);}
        } else if clip(&next)!=clip(&f.cards) {stop("GPU ownership changed",a,b-a);}
    }
    f.cards=next;f.cards_seen=true;
}
pub(crate) fn regions(named:&[crate::heapfeed_audit::Region]) {
    if enabled() && checking(){state().regions=normalize(&named.iter().map(|r|(r.from,r.to)).collect::<Vec<_>>());}
}
pub(crate) fn transient(range:(usize,usize)) {if enabled() && checking(){state().transient=Some(range);}}
// Root UAVs have no title-supplied length. Their conventional backing-tail
// extent is not a proof of writable ownership. For the experimental feed,
// use a physically bounded raw UAV, not just a shorter readback declaration.
static ROOT_BOUNDS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
pub(crate) fn root_bounds_on()->bool {
    static ON:OnceLock<bool>=OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE57_ROOT_UAV_BOUNDS"))
}
fn owned_root_len(cards:&[(usize,usize)],at:u64,n:u64,bias:u64)->Option<u64> {
    let end=at.checked_add(n)?;
    // The actual raw view includes the aligned prefix and at least one
    // dword. Never expose a prefix or rounded-up tail outside ownership.
    if n==0 || bias>=16 {return None;}
    let aligned=at.checked_sub(bias)?;
    let &(lo,hi)=cards.iter().find(|&&(lo,hi)|lo as u64<=at && at<(hi as u64))?;
    if aligned<(lo as u64){return None;}
    let last=end.min(hi as u64);
    let bytes=last.checked_sub(aligned)?;
    let complete=bytes & !3;
    if complete<=bias {return None;}
    Some(complete-bias)
}
/// Only called for writable, unsized ROOT views of an admitted feed.
/// Sized descriptors, address-table writes and explicit copies still use
/// gpu_write's strict range validation without clipping.
pub(crate) fn bound_root_uav(at:u64,n:u64,bias:u64,pipeline:usize)->u64 {
    let mut f=state();
    if !f.cards_seen {
        let base=START.load(Relaxed);let end=END.load(Acquire);
        if !establish_cards(&mut f,base,end-base) {
            STARTUP[5].fetch_add(1,Relaxed);
            stop("root UAV before ownership map is available",at,n);
        }
    }
    let Some(len)=owned_root_len(&f.cards,at,n,bias) else {
        tracing::error!(address=format_args!("{at:#x}"),requested=n,bias,pipeline=format_args!("{pipeline:#x}"),cards=?f.cards,"stage57 root UAV outside GPU ownership");
        stop("root UAV has no safe GPU-owned extent",at,n);
    };
    ROOT_BOUNDS[0].fetch_add(1,Relaxed);
    if len<n {
        let count=ROOT_BOUNDS[1].fetch_add(1,Relaxed)+1;
        ROOT_BOUNDS[2].fetch_add(n-len,Relaxed);
        if count<=8 || count.is_power_of_two(){
            tracing::info!(address=format_args!("{at:#x}"),requested=n,bounded=len,pipeline=format_args!("{pipeline:#x}"),count,"stage57 bounded writable root UAV");
        }
    }
    len
}
// Stage 59: classify the original sized UAV before the GPU-read-only
// subtraction in Shadow::shader_writes_kind. The full heap and the tail
// are two views of the same known layout, not evidence of actual stores.
const TAIL_START:u64=27<<20;
const TAIL_GPU:u64=16<<20;
const TAIL_CPU:u64=TAIL_START+TAIL_GPU;
static MIXED_USED:AtomicBool=AtomicBool::new(false);
static MIXED_STATS:[AtomicU64;7]=[const{AtomicU64::new(0)};7];
fn mixed_on()->bool {
    static ON:OnceLock<bool>=OnceLock::new();
    *ON.get_or_init(||crate::switch::on("VICTORY_STAGE58_MIXED_UAV"))
}
fn audit_on()->bool {
    static ON:OnceLock<bool>=OnceLock::new();
    mixed_on() && *ON.get_or_init(||crate::switch::on("VICTORY_STAGE58_GPU_AUDIT"))
}
// This is a diagnostic experiment, not a production ownership exception.
// It deliberately does not admit explicit copies, raw-address writes, or
// root UAVs. A changed byte outside the announced map remains a fatal error.
fn generalized_on()->bool {
    static ON:OnceLock<bool>=OnceLock::new();
    cfg!(feature="diagnostics") && audit_on() && *ON.get_or_init(||crate::switch::on("VICTORY_STAGE60_UAV_AUDIT"))
}
static GENERALIZED_STATS:[AtomicU64;2]=[const{AtomicU64::new(0)};2];
// Return heap-relative CPU-owned intervals for any valid map, not just the
// original frame-heaps layout. Normalize the producer ranges before subtraction.
fn audit_ranges(base:u64,extent:u64,cards:&[(usize,usize)])->Option<Vec<(usize,usize)>> {
    if extent==0 || !valid_card_map(cards,base,extent){return None;}
    let end=base.checked_add(extent)?;
    let (base,end)=(usize::try_from(base).ok()?,usize::try_from(end).ok()?);
    Some(outside(base,end,&normalize(cards)).into_iter().map(|(a,b)|(a-base,b-base)).collect())
}
fn declared_cpu_bytes(base:u64,extent:u64,cards:&[(usize,usize)],at:u64,n:u64)->Option<u64> {
    let last=at.checked_add(n)?;
    if n==0 || at<base || last>base.checked_add(extent)? {return None;}
    let a=usize::try_from(at-base).ok()?;
    let b=usize::try_from(last-base).ok()?;
    let ranges=audit_ranges(base,extent,cards)?;
    Some(ranges.iter().map(|&(lo,hi)|hi.min(b).saturating_sub(lo.max(a)) as u64).sum())
}
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
enum MixedView { Full, Tail }
fn known_mixed(base:u64,extent:u64,cards:&[(usize,usize)],at:u64,n:u64)->Option<MixedView> {
    if extent!=SIZE || base.checked_add(extent).is_none() {return None;}
    if cards.len()!=1 || cards[0]!=((base+TAIL_START) as usize,(base+TAIL_CPU) as usize) {return None;}
    if at==base && n==SIZE {Some(MixedView::Full)}
    else if at==base+TAIL_START && n==SIZE-TAIL_START {Some(MixedView::Tail)}
    else {None}
}
/// Called only by the centralized sized-shader-write entry in Shadow.
/// Explicit copies, addressed writes and root UAVs never call this.
pub(crate) fn mixed_uav(at:u64,n:u64)->bool {
    let end=END.load(Acquire);
    if !mixed_on() || end==0 {return false;}
    let base=START.load(Relaxed);let extent=end-base;
    let mut f=state();
    if !f.cards_seen && early_feed() {let _=establish_cards(&mut f,base,extent);}
    if !f.cards_seen {return false;}
    let view=known_mixed(base,extent,&f.cards,at,n);
    let cpu_bytes=if view.is_some(){n-TAIL_GPU}
        else if generalized_on(){
            let Some(bytes)=declared_cpu_bytes(base,extent,&f.cards,at,n) else{return false;};
            // Let the ordinary strict path handle entirely GPU-owned views.
            if bytes==0{return false;}
            let count=GENERALIZED_STATS[0].fetch_add(1,Relaxed)+1;
            GENERALIZED_STATS[1].fetch_add(bytes,Relaxed);
            if count<=16 || count.is_power_of_two(){
                tracing::info!(address=format_args!("{at:#x}"),declared=n,cpu_declared=bytes,cards=?f.cards,count,
                    "stage60 sized UAV admitted for diagnostic verification; not an ownership proof");
            }
            bytes
        } else{return false;};
    let count=MIXED_STATS[0].fetch_add(1,Relaxed)+1;
    MIXED_STATS[1].fetch_add(cpu_bytes,Relaxed);
    if let Some(view)=view{
        MIXED_STATS[match view {MixedView::Full=>5,MixedView::Tail=>6}].fetch_add(1,Relaxed);
    }
    MIXED_USED.store(true,Release);
    add(7,n);
    if count<=4 || count.is_power_of_two(){
        tracing::info!(address=format_args!("{at:#x}"),declared=n,?view,gpu_owned=n-cpu_bytes,cpu_declared=cpu_bytes,audit=audit_on(),count,"stage59 centralized mixed UAV retained at original extent (ownership assumption)");
    }
    true
}
// Independent submitted-byte model, NOT the producer-side announcement
// model: newer pending snapshots have not yet gone up to the GPU. An audit
// compares the old contents before publishing any of those snapshots.
struct Audit {
    expected:Vec<u8>,
    readback:Option<AuditReadback>,
}
struct AuditReadback {
    buffer:ID3D12Resource,
    allocator:ID3D12CommandAllocator,
    list:ID3D12GraphicsCommandList,
    fence:ID3D12Fence,
    next:u64,
}
static AUDIT:Mutex<Option<Audit>>=Mutex::new(None);
fn audit_lock()->std::sync::MutexGuard<'static,Option<Audit>> {
    AUDIT.lock().unwrap_or_else(|e|e.into_inner())
}
fn audit_update(expected:&mut [u8],tail:u64,dst:u64,bytes:&[u8]) {
    let Some(end)=dst.checked_add(bytes.len() as u64) else{return;};
    let lo=dst.max(tail);let hi=end.min(tail+expected.len() as u64);
    if lo<hi {expected[(lo-tail) as usize..(hi-tail) as usize]
        .copy_from_slice(&bytes[(lo-dst) as usize..(hi-dst) as usize]);}
}
impl AuditReadback {
    fn new(host:&crate::host::Host,n:u64)->Option<Self>{
        let buffer=host.read_back_buffer(n)?;
        unsafe {
            let allocator:ID3D12CommandAllocator=host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).ok()?;
            let list:ID3D12GraphicsCommandList=host.device.CreateCommandList(0,D3D12_COMMAND_LIST_TYPE_DIRECT,&allocator,None).ok()?;
            list.Close().ok()?;
            let fence=host.device.CreateFence(0,D3D12_FENCE_FLAG_NONE).ok()?;
            Some(Self{buffer,allocator,list,fence,next:0})
        }
    }
    // Only called on the ordered submit path, with no other feed upload
    // between this comparison and publication. Buffers decay to COMMON
    // after the preceding ExecuteCommandLists, as for normal feed uploads.
    fn compare_ranges(&mut self,host:&crate::host::Host,owner:&ID3D12Resource,ranges:&[(u64,&[u8])])->Option<u64>{
        // Pack disjoint source ranges contiguously into one readback buffer.
        // The caller supplies a buffer large enough for their total size.
        let n=ranges.iter().map(|(_,b)|b.len() as u64).sum::<u64>();
        let offset=ranges.first().map_or(0,|(a,_)|*a);
        if n==0 {return None;}
        let source_width=unsafe{owner.GetDesc()}.Width;
        let readback_width=unsafe{self.buffer.GetDesc()}.Width;
        if n>readback_width || ranges.iter().any(|(src,b)|src.checked_add(b.len() as u64).is_none_or(|end|end>source_width)) {
            stop("audit range outside resource",offset,n);
        }
        unsafe {
            self.allocator.Reset().unwrap_or_else(|_|stop("audit allocator reset",offset,n));
            self.list.Reset(&self.allocator,None).unwrap_or_else(|_|stop("audit list reset",offset,n));
            let mut dst=0u64;
            for &(src,expected) in ranges {
                let bytes=expected.len() as u64;
                if bytes!=0 {self.list.CopyBufferRegion(&self.buffer,dst,owner,src,bytes);}
                dst+=bytes;
            }
            self.list.Close().unwrap_or_else(|_|stop("audit list close",offset,n));
            let command:ID3D12CommandList=self.list.cast().unwrap_or_else(|_|stop("audit list cast",offset,n));
            let event=CreateEventW(None,false,false,None).unwrap_or_else(|_|stop("audit event",offset,n));
            host.queue().ExecuteCommandLists(&[Some(command)]);
            self.next+=1;
            let result=host.queue().Signal(&self.fence,self.next).and_then(|()|self.fence.SetEventOnCompletion(self.next,event));
            if result.is_err(){let _=CloseHandle(event);stop("audit fence signal",offset,n);}
            let waited=WaitForSingleObject(event,INFINITE);let _=CloseHandle(event);
            if waited.0!=0 || self.fence.GetCompletedValue()==u64::MAX || self.fence.GetCompletedValue()<self.next {
                stop("audit fence wait",offset,n);
            }
            let mut ptr=std::ptr::null_mut();
            self.buffer.Map(0,Some(&D3D12_RANGE{Begin:0,End:n as usize}),Some(&mut ptr)).unwrap_or_else(|_|stop("audit readback map",offset,n));
            if ptr.is_null(){stop("audit readback null map",offset,n);}
            let actual=std::slice::from_raw_parts(ptr.cast::<u8>(),n as usize);
            let mut cursor=0usize;
            let mut mismatch=None;
            for &(src,expected) in ranges {
                let part=&actual[cursor..cursor+expected.len()];
                if part!=expected {
                    mismatch=part.iter().zip(expected).position(|(a,b)|a!=b).map(|i|src+i as u64);
                    break;
                }
                cursor+=expected.len();
            }
            self.buffer.Unmap(0,Some(&D3D12_RANGE{Begin:0,End:0}));
            mismatch
        }
    }
}
fn audit_previous(host:&crate::host::Host,owner:&Shadow,audit:&mut Audit,base:u64,cards:&[(usize,usize)]){
    let _span=crate::timeline::span("stage60: verify GPU contents outside announced ownership");
    let extent=audit.expected.len() as u64;
    let offsets=audit_ranges(base,extent,cards).unwrap_or_else(||stop("missing valid audit ownership map",base,extent));
    let n=offsets.iter().map(|&(a,b)|(b-a) as u64).sum::<u64>();
    // With no CPU-owned bytes there is nothing to compare.
    if n==0{return;}
    let began=std::time::Instant::now();
    // The producer map is fixed once established, so the complement
    // size is fixed from the first check onward.
    let back=audit.readback.get_or_insert_with(||AuditReadback::new(host,n)
        .unwrap_or_else(||stop("audit readback allocation",base,n)));
    let ranges:Vec<(u64,&[u8])>=offsets.iter().map(|&(a,b)|(a as u64,&audit.expected[a..b])).collect();
    let mismatch=back.compare_ranges(host,&owner.buffer,&ranges);
    let checks=MIXED_STATS[2].fetch_add(1,Relaxed)+1;
    MIXED_STATS[4].fetch_add(began.elapsed().as_micros() as u64,Relaxed);
    if let Some(offset)=mismatch {
        tracing::error!(checks,offset,address=format_args!("{:#x}",base+offset),cards=?cards,"stage60 GPU bytes differ outside announced ownership");
        stop("unexpected GPU change outside announced ownership",base+offset,1);
    }
    MIXED_STATS[3].fetch_add(n,Relaxed);
    if checks<=4 || checks.is_power_of_two(){tracing::info!(checks,bytes=n,spans=ranges.len(),"stage60 GPU complement verified before upload");}
}
pub(crate) fn gpu_write(at:u64,n:u64,source:&'static str) {
    if n==0{return;}
    let mut f=state();
    if early_feed() && !f.cards_seen {
        let base=START.load(Relaxed); let end=END.load(Acquire);
        if !establish_cards(&mut f,base,end-base) {
            STARTUP[5].fetch_add(1,Relaxed);
            stop("GPU write before ownership map is available",at,n);
        }
    }
    let end=END.load(Acquire);
    if !f.cards_seen || end==0 || at<START.load(Relaxed)
        || at.checked_add(n).is_none_or(|last|last>end)
        || !outside(at as usize,(at+n) as usize,&f.cards).is_empty(){
        tracing::error!(source,address=format_args!("{at:#x}"),bytes=n,cards=?f.cards,"stage57 strict feed write rejected");
        stop("write outside the announced GPU-owned regions",at,n);
    }
    add(7,n);
}
pub(crate) fn cpu_read(at:u64,n:u64) {
    if !overlaps(at,n){return;}
    let f=state();let end=at.saturating_add(n);
    // Until the ownership map is established gpu_write refuses all writes,
    // so CPU reads during the read-only startup phase are not stale GPU data.
    if early_feed() && !f.cards_seen {return;}
    if !f.cards_seen || f.cards.iter().any(|&(a,b)|(a as u64)<end && at<(b as u64)) {
        stop("CPU read of GPU-owned or unclassified feed bytes",at,n);
    }
}
pub(crate) fn cpu_write(at:u64,n:u64){cpu_read(at,n);}

struct Batch {number:u64,bytes:u64,_upload:Vec<ID3D12Resource>,_list:ID3D12GraphicsCommandList,_allocator:ID3D12CommandAllocator}
struct Sends {fence:ID3D12Fence,next:u64,bytes:u64,batches:VecDeque<Batch>, reusable:Vec<(ID3D12CommandAllocator,ID3D12GraphicsCommandList)>}
static SEND:Mutex<Option<Sends>>=Mutex::new(None);
impl Sends {
    fn poll(&mut self){
        let done=unsafe{self.fence.GetCompletedValue()};
        if done==u64::MAX{stop("upload retirement device removed",0,0);}
        while self.batches.front().is_some_and(|b|b.number<=done){
            let batch=self.batches.pop_front().unwrap();self.bytes-=batch.bytes;
            self.reusable.push((batch._allocator,batch._list));
        }
    }
    fn room(&mut self,n:u64){
        self.poll();
        while self.bytes+n>IN_FLIGHT || self.batches.len()>=4 {
            let target=self.batches.front().unwrap().number;
            let event=unsafe{CreateEventW(None,false,false,None)}.unwrap_or_else(|_|stop("upload retirement event",0,0));
            let result=unsafe{self.fence.SetEventOnCompletion(target,event)};
            if result.is_err(){let _=unsafe{CloseHandle(event)};stop("upload retirement wait",0,0);}
            let waited=unsafe{WaitForSingleObject(event,INFINITE)};
            let _=unsafe{CloseHandle(event)};
            if waited.0!=0 {stop("upload retirement wait failed",0,0);}
            add(8,1);self.poll();
        }
    }
}

/// Compare one rotating 64 KiB CPU-owned sample against the last announced
/// CPU model. This is a bounded diagnostic (not a GPU readback or proof that
/// unsampled bytes are correct). Transient pages are deliberately excluded.
fn verify(f:&mut Feed,base:usize,end:usize){
    let Some(model)=&f.model else{return;};
    let mut skip=f.cards.clone(); if let Some((a,b))=f.transient{insert(&mut skip,a,b);}
    let n=(end-base)/CHUNK;
    for _ in 0..n {
        let page=f.check_cursor%n;f.check_cursor=(page+1)%n;let at=base+page*CHUNK;
        if !f.regions.iter().any(|&(a,b)|a<=at && at+CHUNK<=b) || !outside(at,at+CHUNK,&skip).iter().any(|&(a,b)|a==at && b==at+CHUNK){continue;}
        let mut bytes=vec![0;CHUNK];
        if crate::host::read_into(at as *const u8,&mut bytes){
            add(9,CHUNK as u64);let mismatches=bytes.iter().zip(&model[page*CHUNK..(page+1)*CHUNK]).filter(|(a,b)|a!=b).count();
            if mismatches!=0{add(10,mismatches as u64);let count=STATS[11].fetch_add(1,Relaxed)+1;
                if count<=16 || count.is_power_of_two(){tracing::warn!(at=format_args!("{at:#x}"),mismatches,count,"stage55 feed check: CPU bytes differ from last announced model (may be in-progress writes)");}}
        } else {add(12,1);}
        break;
    }
}

/// Drain at the submission boundary, on the SAME direct queue, after CPU
/// preparation and before dependent lists. A separate ExecuteCommandLists
/// call gives buffer COMMON decay between the upload and the render lists.
/// Never publish this work to an independently scheduled sender.
pub(crate) fn flush(host:&crate::host::Host){
    let Some(owner)=OWNER.get() else{return;};
    let _span=crate::timeline::span("stage55: send canonical graphics heap");
    let (base,len)=owner.span();
    let (initial,pages,cards)={let mut f=state();if checking(){verify(&mut f,base as usize,(base+len) as usize);}f.range_count=0;
        let cards=if audit_on(){f.cards.clone()}else{Vec::new()};
        (f.initial.take(),std::mem::take(&mut f.pages),cards)};
    let mut send_guard=SEND.lock().unwrap_or_else(|e|e.into_inner());
    if let Some(s)=send_guard.as_mut(){s.poll();}
    let mut audit=if audit_on(){Some(audit_lock())}else{None};
    // Sticky after the first mixed declaration: lists can be recorded
    // before submission or reused. Do not clear a per-recording bit and
    // accidentally miss a later execution. Even a no-upload boundary checks.
    if initial.is_none() && MIXED_USED.load(Acquire) && audit_on(){
        let model=audit.as_deref_mut().and_then(Option::as_mut).unwrap_or_else(||stop("missing submitted audit model",base,len));
        audit_previous(host,owner,model,base,&cards);
    }
    if initial.is_none() && pages.is_empty(){return;}
    let sender=send_guard.get_or_insert_with(||Sends{fence:unsafe{host.device.CreateFence(0,D3D12_FENCE_FLAG_NONE)}.unwrap_or_else(|_|stop("create upload fence",0,0)),next:0,bytes:0,batches:VecDeque::new(),reusable:Vec::new()});
    // Initial and updated copies are separate queue executions, so an
    // overlapping announcement can never race the initial fill on GPU.
    if let Some(upload)=initial{issue(host,&owner.buffer,sender,upload,len,vec![(0,0,len)]);}
    let bytes=pages.values().flat_map(|p|p.ranges.iter()).map(|&(a,b)|(b-a) as u64).sum::<u64>();
    if bytes==0{return;}
    // Reserve before allocating another upload; the initial fill can be
    // large, so wait only when the bounded retirement budget demands it.
    // `issue` also checks the same budget before publication.
    sender.room(bytes);
    let Some((upload,data))=host.upload_buffer(bytes) else{stop("no upload storage",base,bytes);};
    let mut copies:Vec<(u64,u64,u64)>=Vec::new();let mut offset=0u64;
    let mut recycle=Vec::new();
    for (page,mut p) in pages {
        for &(a,b) in &p.ranges {
            let dst=(page*CHUNK+a) as u64;let count=(b-a) as u64;
            unsafe{std::ptr::copy_nonoverlapping(p.data.as_ptr().add(a),data.add(offset as usize),count as usize);}
            if let Some(model)=audit.as_deref_mut().and_then(Option::as_mut) {
                audit_update(&mut model.expected,0,dst,&p.data[a..b]);
            }
            if let Some((d,s,n))=copies.last_mut() && *d+*n==dst && *s+*n==offset{*n+=count;}
            else{copies.push((dst,offset,count));}
            offset+=count;
        }
        if recycle_on() && recycle.len()<RECYCLE_LIMIT {
            // A pathological sparse page must not retain unbounded metadata.
            if p.ranges.capacity()>256 {p.ranges=Vec::new();}else{p.ranges.clear();}
            recycle.push(p);
        }
    }
    issue(host,&owner.buffer,sender,upload,bytes,copies);
    // Do not acquire FEED while holding SEND or AUDIT. Admission and
    // producer operations use FEED and can themselves need AUDIT.
    drop(audit);
    drop(send_guard);
    if !recycle.is_empty(){
        let mut f=state();
        let keep=recycle.len().min(RECYCLE_LIMIT-f.recycled.len());
        RECYCLE_STATS[2].fetch_add(keep as u64,Relaxed);
        f.recycled.extend(recycle.drain(..keep));
    }
}
fn issue(host:&crate::host::Host,buffer:&ID3D12Resource,sender:&mut Sends,upload:ID3D12Resource,bytes:u64,copies:Vec<(u64,u64,u64)>){
        sender.room(bytes);
        let (allocator,list)=if let Some((allocator,list))=sender.reusable.pop(){
            unsafe{allocator.Reset()}.unwrap_or_else(|_|stop("reset upload allocator",0,0));
            unsafe{list.Reset(&allocator,None)}.unwrap_or_else(|_|stop("reset upload list",0,0));
            (allocator,list)
        } else {
            let allocator:ID3D12CommandAllocator=unsafe{host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)}.unwrap_or_else(|_|stop("create upload allocator",0,0));
            let list:ID3D12GraphicsCommandList=unsafe{host.device.CreateCommandList(0,D3D12_COMMAND_LIST_TYPE_DIRECT,&allocator,None)}.unwrap_or_else(|_|stop("create upload list",0,0));
            (allocator,list)
        };
        unsafe{
            for &(dst,src,n) in &copies {list.CopyBufferRegion(buffer,dst,&upload,src,n);}
            list.Close().unwrap_or_else(|_|stop("close upload list",0,0));
            let command:ID3D12CommandList=list.cast().unwrap_or_else(|_|stop("cast upload list",0,0));
            host.queue().ExecuteCommandLists(&[Some(command)]);
        }
        sender.next+=1;let number=sender.next;sender.bytes+=bytes;
        sender.batches.push_back(Batch{number,bytes,_upload:vec![upload],_list:list,_allocator:allocator});
        unsafe{host.queue().Signal(&sender.fence,number)}.unwrap_or_else(|_|stop("signal upload fence",0,0));
        add(13,bytes);add(14,copies.len() as u64);add(15,1);
}

pub(crate) fn log(){if !enabled(){return;}
    let [refused,owner_bytes,events,announced,snapshotted,excluded,peak_pending,gpu_declared,waits,checked,mismatched,mismatch_samples,failed_checks,uploaded,runs,sends]=STATS.each_ref().map(|v|v.load(Relaxed));
    tracing::info!(active=active(),refused,owner_bytes,events,announced,snapshotted,excluded,peak_pending,gpu_declared,waits,checked,mismatched,mismatch_samples,failed_checks,uploaded,runs,sends,"stage55 heap feed (cumulative; sampled CPU check, not GPU verification)");
    if mixed_on(){
        let [declarations,cpu_declared,checks,verified_bytes,verify_us,full,tail]=MIXED_STATS.each_ref().map(|v|v.load(Relaxed));
        tracing::info!(declarations,full,tail,cpu_declared,checks,verified_bytes,verify_us,audit=audit_on(),"stage59 mixed UAV and dual-span GPU verification (cumulative)");
    }
    if generalized_on(){
        let [declarations,cpu_declared]=GENERALIZED_STATS.each_ref().map(|v|v.load(Relaxed));
        tracing::info!(declarations,cpu_declared,"stage60 generalized sized UAV diagnostics (cumulative; not proven ownership)");
    }
    if recycle_on(){
        let [reused,fresh,retained]=RECYCLE_STATS.each_ref().map(|v|v.load(Relaxed));
        tracing::info!(reused,fresh,retained,cached=state().recycled.len(),"stage60 snapshot page recycling (cumulative)");
    }
    if root_bounds_on() {
        let [checked,clipped,bytes_excluded]=ROOT_BOUNDS.each_ref().map(|v|v.load(Relaxed));
        tracing::info!(checked,clipped,bytes_excluded,"stage57 writable root UAV bounds (cumulative declared coverage, not bytes actually written)");
    }
    if early_feed() {
        let [probes,probe_misses,probe_hits,bootstraps,flip_maps,blocked_writes]=STARTUP.each_ref().map(|v|v.load(Relaxed));
        let known=state().cards_seen;
        tracing::info!(probes,probe_misses,probe_hits,bootstraps,flip_maps,blocked_writes,ownership_known=known,final_refusal=REFUSED_FINAL.load(Acquire),restricted=restrict_submission(),"stage56 feed startup (cumulative)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn stage60_dynamic_audit_ranges(){
        let base=0x100000u64;
        let cards=[(base as usize+48,base as usize+64),(base as usize+16,base as usize+32),(base as usize+24,base as usize+40)];
        assert_eq!(audit_ranges(base,80,&cards),Some(vec![(0,16),(40,48),(64,80)]));
        assert_eq!(declared_cpu_bytes(base,80,&cards,base+12,60),Some(20));
        assert_eq!(declared_cpu_bytes(base,80,&cards,base+16,24),Some(0));
        assert_eq!(declared_cpu_bytes(base,80,&cards,base+64,16),Some(16));
        assert_eq!(declared_cpu_bytes(base,80,&cards,base+79,2),None);
        assert_eq!(declared_cpu_bytes(base,80,&cards,base-1,2),None);
        assert_eq!(declared_cpu_bytes(base,80,&cards,base,0),None);
        assert_eq!(audit_ranges(base,80,&[]),None);
        assert_eq!(audit_ranges(base,80,&[(base as usize+79,base as usize+81)]),None);
        assert_eq!(audit_ranges(u64::MAX,1,&cards),None);
    }
    #[test] fn stage60_reported_partial_uav(){
        let base=0x3df60000u64;
        let cards=[((base+TAIL_START) as usize,(base+TAIL_CPU) as usize)];
        assert_eq!(declared_cpu_bytes(base,SIZE,&cards,0x43a01e00,179424),Some(179424));
        assert_eq!(declared_cpu_bytes(base,SIZE,&cards,base,SIZE),Some(SIZE-TAIL_GPU));
        assert_eq!(declared_cpu_bytes(base,SIZE,&cards,base+TAIL_START,TAIL_GPU),Some(0));
    }
    #[test] fn stage60_recycled_page_only_exposes_new_ranges(){
        let mut p=Page::new();
        p.data.fill(0xf1);
        insert(&mut p.ranges,0,CHUNK);
        p.ranges.clear();
        p.data[9..14].fill(0x27);
        insert(&mut p.ranges,9,14);
        let uploaded:Vec<_>=p.ranges.iter().flat_map(|&(a,b)|p.data[a..b].iter().copied()).collect();
        assert_eq!(p.ranges,vec![(9,14)]);
        assert_eq!(uploaded,vec![0x27;5]);
    }
    #[test] fn stage59_exact_mixed_full_and_tail(){
        for base in [0x1170000u64,0xef80000,0x1aed0000,0x71000000] {
            let at=base+TAIL_START;let cards=[(at as usize,(at+TAIL_GPU) as usize)];
            assert_eq!(known_mixed(base,SIZE,&cards,base,SIZE),Some(MixedView::Full));
            assert_eq!(known_mixed(base,SIZE,&cards,at,SIZE-TAIL_START),Some(MixedView::Tail));
            assert_eq!(known_mixed(base,SIZE,&cards,at+4,SIZE-TAIL_START-4),None);
            assert_eq!(known_mixed(base,SIZE,&cards,at,SIZE-TAIL_START-4),None);
            assert_eq!(known_mixed(base,SIZE,&cards,base,SIZE+4),None);
            assert_eq!(known_mixed(base,SIZE,&[],base,SIZE),None);
            assert_eq!(known_mixed(base,SIZE,&[(at as usize,(at+TAIL_GPU+4) as usize)],base,SIZE),None);
            assert_eq!(known_mixed(base,SIZE+4,&cards,base,SIZE),None);
        }
        assert_eq!(known_mixed(u64::MAX,SIZE,&[],u64::MAX,SIZE),None);
    }
    #[test] fn stage59_submitted_model_updates_both_spans(){
        let mut prefix=vec![1;8];let mut tail=vec![2;8];
        let bytes=[3;12];
        audit_update(&mut prefix,0,4,&bytes);
        audit_update(&mut tail,12,4,&bytes);
        assert_eq!(prefix,[1,1,1,1,3,3,3,3]);
        assert_eq!(tail,[3,3,3,3,2,2,2,2]);
        audit_update(&mut prefix,0,8,&[4;4]);
        audit_update(&mut tail,12,8,&[4;4]);
        assert_eq!(prefix,[1,1,1,1,3,3,3,3]);
        assert_eq!(tail,[3,3,3,3,2,2,2,2]);
    }
    #[test] fn stage58_submitted_model_intersects_without_touching_holes(){
        let mut model=vec![0;16];
        audit_update(&mut model,100,96,&[1;8]);
        audit_update(&mut model,100,108,&[2;16]);
        audit_update(&mut model,100,103,&[3;2]);
        audit_update(&mut model,100,120,&[4;4]);
        assert_eq!(model,vec![1,1,1,3,3,0,0,0,2,2,2,2,2,2,2,2]);
    }
    #[test]
    #[ignore="requires native D3D12 GPU"]
    fn stage58_gpu_audit_detects_unexpected_change(){
        let host=crate::host::host().expect("D3D12 host");
        let n=CHUNK as u64*2;
        let owner=host.uav_buffer(n).expect("owner");
        let (upload,p)=host.upload_buffer(n).expect("initial upload");
        unsafe{std::ptr::write_bytes(p,7,n as usize);}
        crate::host::upcheck::run(host,|list|unsafe{list.CopyBufferRegion(&owner,0,&upload,0,n)}).unwrap();
        let mut audit=AuditReadback::new(host,CHUNK as u64).unwrap();
        let expected=vec![7;CHUNK];
        assert_eq!(audit.compare_ranges(host,&owner,&[(CHUNK as u64,&expected)]),None);
        let (update,p)=host.upload_buffer(4).unwrap();
        unsafe{std::ptr::write_bytes(p,9,4);}
        crate::host::upcheck::run(host,|list|unsafe{list.CopyBufferRegion(&owner,CHUNK as u64+32,&update,0,4)}).unwrap();
        assert_eq!(audit.compare_ranges(host,&owner,&[(CHUNK as u64,&expected)]),Some(CHUNK as u64+32));
    }
    #[test]
    #[ignore="requires native D3D12 GPU"]
    fn stage59_gpu_audit_two_spans(){
        let host=crate::host::host().expect("D3D12 host");
        let n=CHUNK as u64;
        let owner=host.uav_buffer(3*n).expect("owner");
        let (upload,p)=host.upload_buffer(3*n).unwrap();
        unsafe{std::ptr::write_bytes(p,7,3*n as usize);}
        crate::host::upcheck::run(host,|list|unsafe{list.CopyBufferRegion(&owner,0,&upload,0,3*n)}).unwrap();
        let expected=vec![7;CHUNK];
        let ranges=[(0,expected.as_slice()),(2*n,expected.as_slice())];
        let mut audit=AuditReadback::new(host,2*n).unwrap();
        assert_eq!(audit.compare_ranges(host,&owner,&ranges),None);
        let (update,p)=host.upload_buffer(4).unwrap();
        unsafe{std::ptr::write_bytes(p,9,4);}
        // GPU-owned gap must not trigger either comparison.
        crate::host::upcheck::run(host,|list|unsafe{list.CopyBufferRegion(&owner,n+32,&update,0,4)}).unwrap();
        assert_eq!(audit.compare_ranges(host,&owner,&ranges),None);
        crate::host::upcheck::run(host,|list|unsafe{list.CopyBufferRegion(&owner,2*n+48,&update,0,4)}).unwrap();
        assert_eq!(audit.compare_ranges(host,&owner,&ranges),Some(2*n+48));
        crate::host::upcheck::run(host,|list|unsafe{list.CopyBufferRegion(&owner,2*n+48,&upload,0,4);list.CopyBufferRegion(&owner,16,&update,0,4);}).unwrap();
        assert_eq!(audit.compare_ranges(host,&owner,&ranges),Some(16));
    }
    #[test] fn stage57_root_uav_ownership_bounds(){
        let a=0x2c70000usize;
        let map=[(a,a+(16<<20))];
        assert_eq!(owned_root_len(&map,a as u64,147<<20,0),Some(16<<20));
        assert_eq!(owned_root_len(&map,a as u64+16,32,0),Some(32));
        assert_eq!(owned_root_len(&map,a as u64+1,147<<20,1),Some((16<<20)-1));
        assert_eq!(owned_root_len(&map,a as u64-1,147<<20,15),None);
        assert_eq!(owned_root_len(&map,(a+(16<<20)) as u64,4,0),None);
        assert_eq!(owned_root_len(&map,a as u64,0,0),None);
        assert_eq!(owned_root_len(&map,a as u64,3,0),None);
        assert_eq!(owned_root_len(&map,a as u64,u64::MAX,0),None);
    }
    #[test] fn stage57_root_uav_does_not_cross_gaps_or_alignment(){
        let map=[(100usize,132usize),(144,160)];
        assert_eq!(owned_root_len(&map,112,100,0),Some(20));
        assert_eq!(owned_root_len(&map,104,16,8),None); // aligned prefix <100
        assert_eq!(owned_root_len(&map,132,32,4),None); // gap
        assert_eq!(owned_root_len(&map,144,32,0),Some(16));
        assert_eq!(owned_root_len(&map,112,7,0),Some(4));
    }
    #[test] fn stage56_terminal_refusal_restores_ordinary_submission(){
        assert!(!trial_restricts(false,true,true,false));
        assert!(!trial_restricts(true,true,false,false));
        assert!(trial_restricts(true,true,true,false));
        assert!(!trial_restricts(true,true,true,true));
        assert!(trial_restricts(true,false,true,true)); // legacy trial
    }
    #[test] fn stage56_ownership_requires_nonempty_contained_ranges(){
        assert!(!valid_card_map(&[],100,100));
        assert!(!valid_card_map(&[(90,110)],100,100));
        assert!(!valid_card_map(&[(150,201)],100,100));
        assert!(!valid_card_map(&[(120,120)],100,100));
        assert!(!valid_card_map(&[(120,130)],u64::MAX,100));
        assert!(valid_card_map(&[(100,120),(150,200)],100,100));
        let map=normalize(&[(150,200),(100,120),(120,130)]);
        assert_eq!(map,vec![(100,130),(150,200)]);
        assert!(outside(110,120,&map).is_empty());
        assert_eq!(outside(120,160,&map),vec![(130,150)]);
    }
    #[test] fn stage55_snapshot_ranges_preserve_holes(){
        let mut v=vec![(0,4),(8,12)];insert(&mut v,2,6);assert_eq!(v,vec![(0,6),(8,12)]);insert(&mut v,6,8);assert_eq!(v,vec![(0,12)]);
        assert_eq!(outside(0,32,&[(4,8),(12,20)]),vec![(0,4),(8,12),(20,32)]);
        assert_eq!(clipped(100,200,90,20),Some((100,110)));assert_eq!(clipped(100,200,u64::MAX,2),None);
    }
    #[test] fn stage55_exact_snapshot_overwrite_model(){
        let mut p=Page::new();let mut expected=vec![None;CHUNK];let mut r=7usize;
        for i in 0..1024 {r=r.wrapping_mul(1664525).wrapping_add(1013904223);let a=r%CHUNK;let b=(a+1+(r>>8)%300).min(CHUNK);
            p.data[a..b].fill(i as u8);expected[a..b].fill(Some(i as u8));insert(&mut p.ranges,a,b);}
        let mut actual=vec![None;CHUNK];for (a,b) in p.ranges {for j in a..b{actual[j]=Some(p.data[j]);}}
        assert_eq!(actual,expected);
    }
    #[test]
    #[ignore = "requires native D3D12 GPU"]
    fn stage55_gpu_feed_ordered_uploads(){
        let host=crate::host::host().expect("D3D12 host");
        let n=CHUNK as u64*4;
        let buffer=host.uav_buffer(n).expect("device-local backing");
        let back=host.read_back_buffer(n).expect("readback");
        let mut sender=Sends{fence:unsafe{host.device.CreateFence(0,D3D12_FENCE_FLAG_NONE)}.unwrap(),next:0,bytes:0,batches:VecDeque::new(),reusable:Vec::new()};
        let (initial,ptr)=host.upload_buffer(n).unwrap();
        unsafe{std::ptr::write_bytes(ptr,0x31,n as usize);}
        issue(host,&buffer,&mut sender,initial,n,vec![(0,0,n)]);
        let (update,ptr)=host.upload_buffer(32).unwrap();
        unsafe{std::ptr::write_bytes(ptr,0x7e,32);}
        issue(host,&buffer,&mut sender,update,32,vec![(3,0,16),(CHUNK as u64+7,16,16)]);
        crate::host::upcheck::run(host,|list|unsafe{list.CopyBufferRegion(&back,0,&buffer,0,n);}).expect("ordered readback");
        sender.poll();assert!(sender.batches.is_empty());assert_eq!(sender.bytes,0);
        let mut ptr=std::ptr::null_mut();
        unsafe {
            back.Map(0,Some(&D3D12_RANGE{Begin:0,End:n as usize}),Some(&mut ptr)).unwrap();
            let actual=std::slice::from_raw_parts(ptr.cast::<u8>(),n as usize);
            for (i,&v) in actual.iter().enumerate(){assert_eq!(v,if (3..19).contains(&i)||(CHUNK+7..CHUNK+23).contains(&i){0x7e}else{0x31});}
            back.Unmap(0,Some(&D3D12_RANGE{Begin:0,End:0}));
        }
        println!("STAGE55_GPU_FEED ordered updates and untouched holes verified; retired {} recorders",sender.reusable.len());
    }

}
