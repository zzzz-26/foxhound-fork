//! Larp's streamed placement/release and WC allocator hooks, GPL-3.0-or-later.
//! Exact-image only, original functions retained. No pager replacement.
use std::sync::atomic::{AtomicUsize, Ordering::{Acquire, Release}};
use victory_hle::lifecycle64 as life;
use victory_hle::wc65;
use victory_hle::final68;
use super::heap_event_table::{Function, IMAGE_HASH};

static ORIGINALS: [AtomicUsize;9]=[const {AtomicUsize::new(0)};9];
static IMAGE: AtomicUsize=AtomicUsize::new(0);
const FNS:[Function;9]=[
    Function {rva:0x4F8_EB60,entry:&[0x48,0x81,0xEC,0x98,0,0,0],rip_relative:&[]},
    Function {rva:0x4F8_EA40,entry:&[0x41,0x57,0x41,0x56,0x56,0x57,0x53],rip_relative:&[]},
    Function {rva:0x50F_75C0,entry:&[0x48,0x8B,0x05,0xF9,0x64,0xD2,0x04],rip_relative:&[3]},
    Function {rva:0x221_A620,entry:&[0x41,0x56,0x56,0x57,0x53,0x48,0x83,0xEC,0x28],rip_relative:&[]},
    Function {rva:0x53E_A000,entry:&[0x56,0x57,0x53,0x48,0x83,0xEC,0x20],rip_relative:&[]},
    // Larp Pieces::create/lock and WcHeapWrites::ring_fill. Preserve the original title implementations.
    Function {rva:0x006_DC20,entry:&[0x41,0x57,0x41,0x56,0x56],rip_relative:&[]},
    Function {rva:0x512_1690,entry:&[0x41,0x57,0x41,0x56,0x41,0x55],rip_relative:&[]},
    Function {rva:0x249_59D0,entry:&[0x41,0x57,0x41,0x56,0x41,0x54],rip_relative:&[]},
    // Larp tex_unlock, exact-image signature.
    Function {rva:0x4E8_ABE0,entry:&[0x49,0x89,0xC8,0x48,0x8B,0x49,0x10],rip_relative:&[]},
];
fn windows()->life::Windows {
    let base=IMAGE.load(Acquire);
    let read=|off:usize| unsafe {(base.wrapping_add(off) as *const usize).read_volatile()};
    life::Windows {cpu:read(0x9E1_DAC0),size:read(0x9E1_DAC8),gpu:read(0x9E1_DAD0)}
}
unsafe fn physical_chunks(map:*const u8)->Vec<(usize,usize)> {
    if map.is_null(){return Vec::new();}
    // The title's map is alive for the detoured call; counts are bytes.
    unsafe {
        let first=usize::from(map.read());
        let count=usize::from(map.add(1).read());
        (first..first+count).map(|i|{
            let p=map.add(16+24*i).cast::<u64>();
            (p.add(1).read_unaligned() as usize,p.add(2).read_unaligned() as usize)
        }).collect()
    }
}
extern "system" fn chunk_release(a:u64,n:u64,physical:u64)->u64 {
    let original:extern "system" fn(u64,u64,u64)->u64=unsafe {std::mem::transmute(ORIGINALS[0].load(Acquire))};
    if life::streamed_active() && physical&0xff!=0 {life::released(windows(),a as usize,n as usize);}
    original(a,n,physical)
}
extern "system" fn map_release(manager:usize,map:*const u8)->u64 {
    let original:extern "system" fn(usize,*const u8)->u64=unsafe {std::mem::transmute(ORIGINALS[1].load(Acquire))};
    if life::streamed_active() && !map.is_null() {
        let w=windows();
        let whole=unsafe {map.add(2).cast::<u16>().read_unaligned()!=0};
        for (a,n) in unsafe {physical_chunks(map)} {
            if whole || n<0x801 {life::released(w,a,n);}
        }
    }
    original(manager,map)
}
extern "system" fn place(map:*const u8) {
    let original:extern "system" fn(*const u8)=unsafe {std::mem::transmute(ORIGINALS[2].load(Acquire))};
    // Preserve the title's writeback behavior rather than replace it.
    original(map);
    if life::streamed_active() {life::placed(windows(),&unsafe {physical_chunks(map)});}
}
extern "system" fn alloc(allocator:u64,n:u64,align:u64)->u64 {
    let original:extern "system" fn(u64,u64,u64)->u64=unsafe {std::mem::transmute(ORIGINALS[3].load(Acquire))};
    let a=original(allocator,n,align);
    life::allocated(allocator as usize,a as usize,n as usize);
    a
}
extern "system" fn free(allocator:u64,a:u64)->u64 {
    let original:extern "system" fn(u64,u64)->u64=unsafe {std::mem::transmute(ORIGINALS[4].load(Acquire))};
    life::freeing(allocator as usize,a as usize);
    original(allocator,a)
}
// Exact build's buffer header and lock ABI, as documented by Larp.
unsafe fn buffer_info(p:usize)->(u16,u16,usize,usize){
    if p==0{return (0,0,0,0);}
    let p=p as *const u8;
    unsafe{
        let count=p.add(8).cast::<u32>().read_unaligned() as usize;
        let stride=(p.add(12).cast::<u16>().read_unaligned()&0xfff) as usize;
        (p.add(14).cast::<u16>().read_unaligned(),p.add(16).cast::<u16>().read_unaligned(),
         p.add(24).cast::<usize>().read_unaligned(),count.saturating_mul(stride))
    }
}
extern "system" fn create65(buf:usize,init:usize)->u64{
    let original:extern "system" fn(usize,usize)->u64=unsafe{std::mem::transmute(ORIGINALS[5].load(Acquire))};
    let (bind,flags,_,_)=unsafe{buffer_info(buf)};
    let (allocates,initial)=if init==0{(true,false)}else{unsafe{(((init+16) as *const usize).read_unaligned()==0,(init as *const usize).read_unaligned()!=0)}};
    wc65::begin(bind,flags,allocates,initial);
    let result=original(buf,init);
    let (bind,flags,a,n)=if result&0xff!=0{unsafe{buffer_info(buf)}}else{(0,0,0,0)};
    wc65::finish(result&0xff!=0,a,n);
    if result&0xff!=0{final68::created(final68::Resource{start:a,len:n,bind,flags},initial,allocates,wc65::in_ring());}
    result
}
unsafe fn lock68_info(lock:usize)->final68::Lock{
    let resource=unsafe{((lock+0x30) as *const usize).read_unaligned()};
    let (bind,flags,a,n)=unsafe{buffer_info(resource)};
    final68::Lock{resource:final68::Resource{start:a,len:n,bind,flags},
        ptr:unsafe{(lock as *const usize).read_unaligned()},
        len:unsafe{((lock+0x18) as *const u32).read_unaligned()} as usize,
        mode:unsafe{((lock+0x3c) as *const u8).read()}}
}
extern "system" fn lock65(lock:usize)->u64{
    let original:extern "system" fn(usize)->u64=unsafe{std::mem::transmute(ORIGINALS[6].load(Acquire))};
    let before=if lock!=0{
        let resource=unsafe{((lock+0x30) as *const usize).read_unaligned()};
        let (bind,flags,a,n)=unsafe{buffer_info(resource)};
        let r=final68::Resource{start:a,len:n,bind,flags};
        if final68::wc_active(){final68::lock_begin(lock,r);}
        else{wc65::cpu_access(a,n);}
        Some(r)
    }else{None};
    let result=original(lock);
    if lock!=0&&result&0xff!=0{
        if final68::wc_active(){let l=unsafe{lock68_info(lock)};final68::lock_end(lock,true,l);}
        else{
            let a=unsafe{(lock as *const usize).read_unaligned()};
            let n=unsafe{((lock+0x18) as *const u32).read_unaligned()} as usize;
            wc65::cpu_access(a,n);
        }
    }else if let Some(resource)=before {
        final68::lock_end(lock,false,final68::Lock{resource,ptr:0,len:0,mode:0});
    }
    result
}
extern "system" fn unlock68(lock:usize)->u64{
    let original:extern "system" fn(usize)->u64=unsafe{std::mem::transmute(ORIGINALS[8].load(Acquire))};
    let saved=(lock!=0 && final68::wc_active()).then(||unsafe{lock68_info(lock)});
    let result=original(lock);
    if let Some(l)=saved{final68::unlocked(lock,l);}
    result
}
extern "system" fn ring65(ring:usize,flags:u32,factory:usize)->u64{
    let original:extern "system" fn(usize,u32,usize)->u64=unsafe{std::mem::transmute(ORIGINALS[7].load(Acquire))};
    wc65::ring(true);let result=original(ring,flags,factory);wc65::ring(false);result
}
fn install(base:usize,size:usize,rows:&[(usize,usize)])->bool {
    // Validate every entry in a group before changing any.
    for &(i,_) in rows {
        let f=&FNS[i];
        if f.rva.checked_add(f.entry.len()).is_none_or(|e|e>size)
            || unsafe {std::slice::from_raw_parts((base+f.rva) as *const u8,f.entry.len())}!=f.entry {
            tracing::warn!(row=i,"stage64 lifecycle signature mismatch; group disabled");return false;
        }
    }
    for &(i,hook) in rows {
        let f=&FNS[i];
        if let Err(e)=unsafe {victory_loader::detour::detour(base+f.rva,f.entry,f.rip_relative,hook,&ORIGINALS[i])} {
            tracing::warn!(row=i,error=%e,"stage64 lifecycle detour failed; group disabled");return false;
        }
    }
    true
}
pub fn install_lifecycle(hash:&str,base:usize,size:usize) {
    let observe=std::env::var_os("VICTORY_STAGE64_LIFECYCLE").is_some_and(|v|v=="1");
    let demand=std::env::var_os("VICTORY_STAGE64_WC_DEMAND").is_some_and(|v|v=="1");
    if !observe && !demand {return;}
    if !hash.eq_ignore_ascii_case(IMAGE_HASH) || size<0x9E1_DAD8 {
        tracing::warn!("stage64 lifecycle: unsupported image");return;
    }
    IMAGE.store(base,Release);
    if observe && install(base,size,&[
        (0,chunk_release as *const () as usize),(1,map_release as *const () as usize),(2,place as *const () as usize)
    ]) {
        life::arm_streamed();
        tracing::info!("stage64 streamed placement and release hooks installed");
    }
    if install(base,size,&[(3,alloc as *const () as usize),(4,free as *const () as usize)]) {
        life::arm_wc(base+0x71C_2808);
        tracing::info!("stage64 WC allocation and free hooks installed");
        if demand {life::enable_demand();}
        if demand && std::env::var_os("VICTORY_STAGE65_WC_OBJECTS").is_some_and(|v|v=="1") && install(base,size,&[
            (5,create65 as *const () as usize),(6,lock65 as *const () as usize),(7,ring65 as *const () as usize)
        ]){
            wc65::arm();tracing::info!("stage65 WC creation, lock and ring hooks installed");
            if final68::enabled() && install(base,size,&[(8,unlock68 as *const () as usize)]){
                final68::arm_wc();tracing::info!("stage68 WC producer unlock hook installed");
            }
        }
    }
}
