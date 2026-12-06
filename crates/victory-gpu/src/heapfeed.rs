//! Stage 55: opt-in device-local graphics heap feed. The exact-image hook
//! front end supplies producer snapshots; no persistent host mirror is
//! made for admitted bindings. This is intentionally a restricted trial:
//! no mixed writable owners, live remapping, or unproved typed-grid aliases.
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
    enabled() && crate::heapfeed_audit::on() && n==SIZE && at!=0 && at.is_multiple_of(CHUNK as u64)
        && at.checked_add(n).is_some_and(|end|end<=1u64<<32)
}
pub(crate) fn refuse(why:&str) {
    if STATS[0].fetch_add(1,Relaxed)==0 { tracing::warn!(why,"stage55 graphics heap feed admission refused; ordinary mirrors retained"); }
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
struct Feed {
    initial:Option<ID3D12Resource>,
    pages:BTreeMap<usize,Page>,
    cards:Vec<(usize,usize)>,
    cards_seen:bool,
    regions:Vec<(usize,usize)>,
    transient:Option<(usize,usize)>,
    model:Option<Vec<u8>>,
    check_cursor:usize,
    range_count:usize,
}
static FEED:Mutex<Feed>=Mutex::new(Feed{initial:None,pages:BTreeMap::new(),cards:Vec::new(),cards_seen:false,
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
    let Some(host)=crate::host::host() else {return false;};
    let Some((upload,data))=host.upload_buffer(len) else {refuse("initial upload allocation");return false;};
    let mut f=state();
    if active() {return false;}
    if !f.cards_seen {refuse("GPU ownership not announced before admission");return false;}
    // The only read into the initial upload; no WC reads. With verification
    // enabled keep a separate CPU model (diagnostic only).
    let bytes=unsafe {std::slice::from_raw_parts_mut(data,len as usize)};
    if checking() {
        let mut model=vec![0;len as usize];
        if !crate::host::read_into(at as *const u8,&mut model) {refuse("initial title bytes unavailable");return false;}
        bytes.copy_from_slice(&model); f.model=Some(model);
    } else if !crate::host::read_into(at as *const u8,bytes) {
        refuse("initial title bytes unavailable");return false;
    }
    if ADMIT_INVALID.load(Acquire){refuse("memory remapped during initial snapshot");f.model=None;return false;}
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
    if !enabled() || n==0 {return;}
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
            let p=f.pages.entry(page).or_insert_with(Page::new);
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
    if !enabled(){return;}
    let mut f=state();let next=normalize(ranges);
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
pub(crate) fn gpu_write(at:u64,n:u64) {
    if n==0{return;}
    let f=state();
    if !f.cards_seen || !outside(at as usize,at.saturating_add(n) as usize,&f.cards).is_empty(){
        stop("write outside the announced GPU-owned regions",at,n);
    }
    add(7,n);
}
pub(crate) fn cpu_read(at:u64,n:u64) {
    if !overlaps(at,n){return;}
    let f=state();let end=at.saturating_add(n);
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
    let (initial,pages)={let mut f=state();if checking(){verify(&mut f,base as usize,(base+len) as usize);}f.range_count=0;(f.initial.take(),std::mem::take(&mut f.pages))};
    let mut sender=SEND.lock().unwrap_or_else(|e|e.into_inner());
    if let Some(s)=sender.as_mut(){s.poll();}
    if initial.is_none() && pages.is_empty(){return;}
    let sender=sender.get_or_insert_with(||Sends{fence:unsafe{host.device.CreateFence(0,D3D12_FENCE_FLAG_NONE)}.unwrap_or_else(|_|stop("create upload fence",0,0)),next:0,bytes:0,batches:VecDeque::new(),reusable:Vec::new()});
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
    for (page,p) in pages {
        for (a,b) in p.ranges {
            let dst=(page*CHUNK+a) as u64;let count=(b-a) as u64;
            unsafe{std::ptr::copy_nonoverlapping(p.data.as_ptr().add(a),data.add(offset as usize),count as usize);}
            if let Some((d,s,n))=copies.last_mut() && *d+*n==dst && *s+*n==offset{*n+=count;}
            else{copies.push((dst,offset,count));}
            offset+=count;
        }
    }
    issue(host,&owner.buffer,sender,upload,bytes,copies);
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
}

#[cfg(test)]
mod tests {
    use super::*;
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
