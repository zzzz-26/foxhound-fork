//! Pipeline states. Both descriptions start as on PC: the root signature,
//! then the shader stages (five for graphics, one for compute); streams
//! carry the rest of the graphics state as subobjects of the standard
//! types.
//!
//! Host pipelines are made on a pipeline's first draw, not at creation:
//! The title creates some 60,000 pipelines in its first 20
//! seconds and draws with a few dozen (decision 0007, step 3). Shader
//! containers are shared by content hash and translated once, on first
//! use (decision 0003).
//!
//! shortcut: only vertex plus pixel pipelines from streams and compute
//! pipelines get host pipelines; mesh, tessellation and geometry stages,
//! and the plain graphics description, keep their containers only. The 32-byte
//! packet after the header stays zero: titles only copy it inline, which
//! our null command-list limits keep from running.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::mem::offset_of;
use std::sync::{Arc, Mutex, OnceLock};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, PIPELINE, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const PIPELINE_IIDS: [Iid; 4] = [
    guid(
        0x765a30f3,
        0xf624,
        0x4c6f,
        [0xa8, 0x28, 0xac, 0xe9, 0x48, 0x62, 0x24, 0x45],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
pub(crate) struct Bytecode {
    code: *const u8,
    size: usize,
}

#[repr(C)]
pub(crate) struct GraphicsHead {
    root: This,
    /// Vertex, pixel, domain, hull, geometry.
    stages: [Bytecode; 5],
}

#[repr(C)]
pub(crate) struct ComputeHead {
    root: This,
    stage: Bytecode,
}

/// A shader container a title passed, shared by every pipeline with the
/// same bytes.
pub(crate) struct Shader {
    pub(crate) stage: &'static str,
    /// The first 8 bytes of its BLAKE3, as logged.
    pub(crate) hash: String,
    container: Vec<u8>,
    /// Its part in the stand-in for the indirect light.
    #[cfg(windows)]
    pub(crate) ambient: Option<crate::ambient::Role>,
    #[cfg(windows)]
    translated: OnceLock<Option<Translated>>,
    /// Whether it is a compute program that walks ray-tracing structures
    /// ([`Shader::walks_structures`]), once asked.
    #[cfg(windows)]
    walks: OnceLock<bool>,
    /// A pixel program a draw of a bake's shape has used
    /// ([`Shader::mark_bake`]): its later pipelines start at creation and its
    /// binds are translated in order, as the profile's `bake` role has them.
    #[cfg(windows)]
    shape_bake: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for Shader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.stage, self.hash)
    }
}

/// Every container seen, by full content hash.
static SHADERS: Mutex<Option<HashMap<[u8; 32], Arc<Shader>>>> = Mutex::new(None);

/// For the memory lines: containers kept and their bytes, translations
/// kept and the bytes of their host code. None of them is ever let go.
static KEPT: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// What the shader table and the pipeline library keep in memory:
/// containers and their bytes, translations and their bytes, the bytes of
/// the library's file (kept whole while the library lives) and what its
/// last save wrote.
#[cfg(windows)]
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn kept() -> [u64; 7] {
    use std::sync::atomic::Ordering::Relaxed;
    [
        KEPT[0].load(Relaxed),
        KEPT[1].load(Relaxed),
        KEPT[2].load(Relaxed),
        KEPT[3].load(Relaxed),
        library::BLOB.load(Relaxed),
        library::SAVED.load(Relaxed),
        library::TRIMMED_BYTES.load(Relaxed),
    ]
}

/// The shared container for `bytes`.
fn shader(stage: &'static str, bytes: &[u8]) -> Arc<Shader> {
    let full = blake3::hash(bytes);
    let mut shaders = SHADERS.lock().unwrap_or_else(|e| e.into_inner());
    shaders
        .get_or_insert_with(HashMap::new)
        .entry(*full.as_bytes())
        .or_insert_with(|| {
            KEPT[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            KEPT[1].fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
            Arc::new(Shader {
                stage,
                hash: full.to_hex()[..16].to_owned(),
                container: bytes.to_vec(),
                #[cfg(windows)]
                ambient: (stage == "compute").then(|| crate::ambient::role(bytes)).flatten(),
                #[cfg(windows)]
                translated: OnceLock::new(),
                #[cfg(windows)]
                walks: OnceLock::new(),
                #[cfg(windows)]
                shape_bake: std::sync::atomic::AtomicBool::new(false),
            })
        })
        .clone()
}

#[cfg(windows)]
impl Shader {
    /// Marks a pixel program a draw of a bake's shape used (depth-less, four or more
    /// targets, the first square and at least 512 wide: `crate::draw` `is_bake_draw`), which
    /// the profile's `bake` role does not name: without a profile, every bake. Its pipelines
    /// made from now on start at creation, and binds of them are translated in order under
    /// `VICTORY_THIN` (`crate::list::thin`), as for the bakes the profile names; the early
    /// list keeps them for the next start once used. Said for the first few.
    pub(crate) fn mark_bake(&self) {
        use std::sync::atomic::{AtomicU64, Ordering};
        if self.stage != "pixel" || self.shape_bake.swap(true, Ordering::Relaxed) {
            return;
        }
        static MARKED: AtomicU64 = AtomicU64::new(0);
        let n = MARKED.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 8 || n.is_power_of_two() {
            tracing::info!(
                hash = %self.hash,
                marked = n,
                profile_names_it = crate::title::plays(&self.hash, "bake"),
                "a pixel program drew a bake's shape: its pipelines start early and are translated in order from now on"
            );
        }
    }

    /// Whether [`Shader::mark_bake`] marked it.
    pub(crate) fn shape_bake(&self) -> bool {
        self.shape_bake.load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[cfg(windows)]
impl Shader {
    /// Whether this is a compute program that tests ray-tracing structure
    /// nodes ([`victory_shader::bvh::walks_structures`]): its code decoded
    /// once, at its first pipeline, without translating it.
    pub(crate) fn walks_structures(&self) -> bool {
        *self.walks.get_or_init(|| {
            use victory_shader::{Container, FourCC};
            self.stage == "compute"
                && Container::parse(&self.container)
                    .ok()
                    .and_then(|c| c.part(FourCC::DXIL).and_then(|part| victory_shader::native_programs(part.data).ok()))
                    .is_some_and(|programs| programs.iter().any(victory_shader::bvh::walks_structures))
        })
    }
}

/// A translated shader and the console resources its code reads.
#[cfg(windows)]
pub(crate) struct Translated {
    pub(crate) host: victory_shader::emit::HostShader,
    /// A compute program's threads in a group.
    pub(crate) threads: Option<[u32; 3]>,
    pub(crate) used: Vec<victory_shader::UsedResource>,
    pub(crate) tables: crate::draw::TablePlan,
    /// Whether the shader's code can store to buffer memory ([`stores`]);
    /// true when its code is not known.
    pub(crate) stores: bool,
    /// Whether it can store through raw addresses ([`stores_by_address`]).
    pub(crate) stores_by_address: bool,
    pub(crate) dirty_root_proof: bool,
    /// Whether it stores through a view it picks from the heap by an index,
    /// once asked (`crate::picked`).
    pub(crate) picks: std::sync::atomic::AtomicU8,
    /// Its host code, taken out of `host` ([`Shader::dxil`]): let go once a
    /// pipeline of it is made, with `VICTORY_DROP_DXIL=1`, and read again
    /// from the shader cache when one is made next ([`Shader::let_dxil_go`]).
    dxil: Mutex<Option<Arc<Vec<u8>>>>,
}

#[cfg(windows)]
impl Translated {
    /// `host` with its code taken out into [`Translated::dxil`].
    fn of(mut host: victory_shader::emit::HostShader, threads: Option<[u32; 3]>, used: Vec<victory_shader::UsedResource>, tables: crate::draw::TablePlan, stores: bool, stores_by_address: bool) -> Translated {
        let dxil = Mutex::new(Some(Arc::new(std::mem::take(&mut host.dxil))));
        Translated { host, threads, used, tables, stores, stores_by_address, dirty_root_proof: false, picks: Default::default(), dxil }
    }
}

/// Whether a translated shader's host code is let go once a pipeline of it
/// is made and read again from the shader cache when needed
/// (`VICTORY_DROP_DXIL=1`; off by default). Upstream measured some 585 MB
/// of host code kept for shaders that were translated ahead and whose
/// pipelines were made long before. After El1xr f7ec2efbf (Kyle Pelham,
/// `VICTORY_DROP_DXIL_AHEAD`), GPL-3.0.
#[cfg(windows)]
fn drop_dxil() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DROP_DXIL").is_some_and(|v| v == "1"))
}

/// Since the start: host code let go ([`Shader::let_dxil_go`]) and read
/// again ([`Shader::dxil`]), bytes each.
#[cfg(windows)]
pub(crate) static DXIL_DROPPED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[cfg(windows)]
impl Shader {
    /// The translation, made on first use; a shader that does not
    /// translate is logged once.
    pub(crate) fn translated(&self) -> Option<&Translated> {
        self.translated
            .get_or_init(|| {
                let done = translate(&self.container);
                // `VICTORY_SHADER_SAVE=<dir>`: each shader as the title gave it (`.cdxil`) and as
                // translated (`.dxil`), by the hash crash reports name it with
                if let Some(dir) = std::env::var_os("VICTORY_SHADER_SAVE") {
                    let dir = std::path::PathBuf::from(dir);
                    let _ = std::fs::create_dir_all(&dir);
                    let stem = format!("{}.{}", self.hash, self.stage);
                    let _ = std::fs::write(dir.join(format!("{stem}.cdxil")), &self.container);
                    if let Ok(t) = &done
                        && let Some(code) = t.dxil.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                    {
                        let _ = std::fs::write(dir.join(format!("{stem}.dxil")), code.as_slice());
                    }
                }
                if let Ok(t) = &done {
                    let len = t.dxil.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |c| c.len());
                    KEPT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    KEPT[3].fetch_add(len as u64, std::sync::atomic::Ordering::Relaxed);
                }
                match &done {
                    Ok(t) => tracing::info!(
                        stage = self.stage,
                        hash = %self.hash,
                        user_data = t.host.user_data.len(),
                        samplers = t.host.samplers.len(),
                        "shader translated"
                    ),
                    Err(e) => {
                        tracing::warn!(
                            stage = self.stage,
                            hash = %self.hash,
                            error = %e,
                            "shader does not translate; its pipelines' draws are dropped"
                        );
                        wave64_refused(e);
                    }
                }
                done.ok()
            })
            .as_ref()
    }
}

#[cfg(windows)]
impl Shader {
    /// Its translation's host code: kept, or read again from the shader
    /// cache (translated again if the cache has lost it) when it was let
    /// go ([`Shader::let_dxil_go`]).
    pub(crate) fn dxil(&self) -> Option<Arc<Vec<u8>>> {
        let t = self.translated()?;
        let mut held = t.dxil.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(code) = held.as_ref() {
            return Some(code.clone());
        }
        if self.container.is_empty() {
            return None;
        }
        let code = Arc::new(crate::shader_cache::host_shader(&self.container).ok()?.dxil);
        DXIL_DROPPED[1].fetch_add(code.len() as u64, std::sync::atomic::Ordering::Relaxed);
        KEPT[3].fetch_add(code.len() as u64, std::sync::atomic::Ordering::Relaxed);
        *held = Some(code.clone());
        Some(code)
    }

    /// With `VICTORY_DROP_DXIL=1` and the shader cache open: lets the host
    /// code go once a pipeline of it is made (a pipeline being made holds
    /// its own reference to it). Not for shaders made by linking, which
    /// have no container to read it again from.
    pub(crate) fn let_dxil_go(&self) {
        if !drop_dxil() || self.container.is_empty() || !crate::shader_cache::open() {
            return;
        }
        let Some(t) = self.translated.get().and_then(Option::as_ref) else { return };
        if let Some(code) = t.dxil.lock().unwrap_or_else(|e| e.into_inner()).take() {
            DXIL_DROPPED[0].fetch_add(code.len() as u64, std::sync::atomic::Ordering::Relaxed);
            KEPT[3].fetch_sub((code.len() as u64).min(KEPT[3].load(std::sync::atomic::Ordering::Relaxed)), std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// The console programs of the container; `None` if they are not known.
    pub(crate) fn programs(&self) -> Option<Vec<victory_shader::NativeProgram>> {
        use victory_shader::{Container, FourCC};
        let c = Container::parse(&self.container).ok()?;
        let part = c.part(FourCC::DXIL).or(c.part(FourCC::ACCC))?;
        victory_shader::native_programs(part.data).ok()
    }
}

/// A wave64 program refused on a host of 32-lane waves. Without a title
/// profile the translator's roles that give such programs a wave-wide form
/// play no part, so programs the profile would have had translated are
/// refused (their dispatches dropped every frame): one line says so, with
/// the count at 1, 2, 4, 8 and so on.
#[cfg(windows)]
fn wave64_refused(error: &str) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static REFUSED: AtomicU64 = AtomicU64::new(0);
    if !error.contains("no wave32 lowering for this wave64 program") {
        return;
    }
    let n = REFUSED.fetch_add(1, Ordering::Relaxed) + 1;
    if !n.is_power_of_two() {
        return;
    }
    if victory_profile::get().is_none() {
        tracing::warn!(
            refused = n,
            generic = victory_shader::emit::wave_wide_generic(),
            "wave64 programs refused on this card's 32-lane waves: no title profile is loaded, so the roles that \
             give them a wave-wide form (scene_kernel_64, wave_wide, wave_wide_refused, meet_lowering) are off \
             (VICTORY_WAVE_WIDE_GENERIC=1 tries that form on every such program; untested, off by default)"
        );
    } else {
        tracing::info!(refused = n, "wave64 programs refused on this card's 32-lane waves (a title profile is loaded)");
    }
}

#[cfg(windows)]
fn translate(container: &[u8]) -> Result<Translated, String> {
    use victory_shader::{Container, FourCC, HwStage};
    // The translation depends on it (a view index past a capped heap).
    crate::descriptor::host::probe_view_limit();
    let c = Container::parse(container).map_err(|e| e.to_string())?;
    let programs = match c.part(FourCC::DXIL).or(c.part(FourCC::ACCC)) {
        Some(part) => victory_shader::native_programs(part.data).map_err(|e| e.to_string())?,
        None => Vec::new(),
    };
    let host = crate::shader_cache::host_shader(container)?;
    let stores = programs.is_empty() || programs.iter().any(stores);
    let threads = programs.iter().find_map(|p| match &p.io {
        victory_shader::native::StageIo::Cs(cs) if cs.threads.iter().all(|&n| n > 0) => Some(cs.threads),
        _ => None,
    });
    let stores_by_address = programs.is_empty() || programs.iter().any(stores_by_address);
    let dirty_root_proof = if victory_shader::emit::dirty_descriptor_audit() && programs.len()==1 {
        use victory_shader::gfx10::{Encoding,decode};
        decode(&programs[0].code).ok().is_some_and(|code| {
            let mut writes=false;
            for i in code {
                let Some(n)=i.name() else {return false;};
                if matches!(n,"s_setpc_b64"|"s_swappc_b64") {return false;}
                if (n.contains("store") || n.contains("atomic")) && !n.contains("scratch") {
                    // Local LDS writes are harmless, but unknown kinds must
                    // not certify a skip. The audit still measures them.
                    if !matches!(i.encoding,Encoding::Mubuf|Encoding::Mtbuf) {return false;}
                    writes=true;
                }
            }
            !writes || (host.root_uavs.contains(&victory_shader::emit::SLOT_DIRTY)
                && !host.user_data.iter().any(|u|u.root==victory_shader::RootType::Other(victory_shader::emit::USER_DIRTY_UNPROVEN)))
        })
    } else {false};
    let used = programs
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Ms | HwStage::Cs
            )
        })
        .map(|p| p.used)
        .unwrap_or_default();
    let tables = crate::draw::TablePlan::new(&used, &host.root_indexed_views);
    let mut translated = Translated::of(host, threads, used, tables, stores, stores_by_address);
    translated.dirty_root_proof = dirty_root_proof;
    Ok(translated)
}

/// The compute pipelines of the console's ray-tracing structure builder
/// (`XboxBvhBuilder.dll`; its programs are the ones with a spilled
/// user-data table) run **all or none**. Its stages feed each other
/// through memory: a stage that runs on what a dropped stage never wrote
/// computes its store offsets from garbage. The structures lie in plain
/// title memory, between the title's own objects, and a root view has no
/// size, so those stores land on the neighbours (run 98, with 14 of 35
/// stages translated: the title died within a second of the first builder
/// submission, on pointers that had become bounding-box bit patterns).
///
/// So a builder dispatch runs only while every builder pipeline the title
/// has created has a host pipeline; the first builder dispatch makes them
/// all on the spot instead of over the next frames (a stage "still being
/// made" would be a dropped stage). While one cannot be made the builder
/// is off; it is looked at again when the title creates another. A stage
/// that could not be bound stops the stages after it for the rest of that
/// frame and the next ([`builder_rests`]); it turned the builder off for the
/// rest of the run at first.
///
/// shortcut: and only with `VICTORY_BVH_BUILDER=1`, until a run has shown
/// the whole builder and the host side of title memory by address
/// (`memory.rs`) working on a card; nothing reads the structures before
/// the programs that walk them translate.
#[cfg(windows)]
struct Builder {
    pipelines: Vec<Arc<make::Pending>>,
    /// Every one of `pipelines` has a host pipeline.
    whole: bool,
    /// One could not be made, of so many (0: none).
    off: usize,
    /// No stage runs before this frame.
    rests: u64,
}

#[cfg(windows)]
static BUILDER: Mutex<Builder> = Mutex::new(Builder {
    pipelines: Vec::new(),
    whole: false,
    off: 0,
    rests: 0,
});

/// Whether `shaders` are a pipeline of the structure builder.
#[cfg(windows)]
fn of_builder(shaders: &[Arc<Shader>]) -> bool {
    use victory_shader::{Container, FourCC};
    let [shader] = shaders else { return false };
    if shader.stage != "compute" {
        return false;
    }
    let Ok(c) = Container::parse(&shader.container) else {
        return false;
    };
    c.part(FourCC::DXIL)
        .and_then(|part| victory_shader::native_programs(part.data).ok())
        .is_some_and(|programs| programs.iter().any(victory_shader::spill::is_spilled))
}

/// `VICTORY_BVH_QUARANTINE=1`: what the structure builder's stages store
/// stays in the host's copies and is not copied back into title memory. A
/// check for a first run of the whole builder: a stage that stores where
/// it should not can then not reach the title's own objects (run 98), and
/// the programs that walk the structures read the host's copies anyway.
/// shortcut: not a way to run: the title also reads results back (sizes,
/// counters) and gets none, and a copy's pages are overwritten from title
/// memory when the title writes them.
#[cfg(windows)]
pub(crate) fn builder_quarantined(this: This) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    is_builder(this) && *ON.get_or_init(|| std::env::var_os("VICTORY_BVH_QUARANTINE").is_some_and(|v| v == "1"))
}

/// Whether the title's pipeline `this` is one of the structure builder's.
#[cfg(windows)]
pub(crate) fn is_builder(this: This) -> bool {
    !this.is_null() && pipeline(this).builder
}

/// `VICTORY_BVH_BARRIER=1`: a UAV barrier before each dispatch of the structure builder and before
/// the first dispatch after them in the same list. A stage of the builder reads what the stage
/// before it stored (offsets in a header, counters in scratch memory), and the console's own code
/// between them is no call the host sees: without a barrier the card may run two stages at once.
/// Off unless set. After El1xr d12657b20 (Kyle Pelham), from Zmeurica af0b2a50, from Whiplash AMD
/// #66 (GPL-3.0); there, with two companions not ported here, a lit interior with ray tracing went
/// from 87-100 ms a frame to 64 ms and its dark speckled walls went.
#[cfg(windows)]
pub(crate) fn builder_barrier(this: This, list: &crate::host::HostList) {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_UAV,
        D3D12_RESOURCE_UAV_BARRIER,
    };
    static ON: OnceLock<bool> = OnceLock::new();
    static AFTER_BUILDER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_BVH_BARRIER").is_some_and(|v| v == "1")) {
        return;
    }
    let builder = is_builder(this);
    let key = std::ptr::from_ref(list) as usize;
    if !builder && AFTER_BUILDER.load(std::sync::atomic::Ordering::Relaxed) != key {
        return;
    }
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
        },
    };
    // SAFETY: an open list; a barrier that names no resource.
    unsafe { list.list.ResourceBarrier(&[barrier]) };
    AFTER_BUILDER.store(if builder { key } else { 0 }, std::sync::atomic::Ordering::Relaxed);
}

/// A stage of the builder was dropped after all: none runs for the rest of
/// this frame and the next (what it fed is not there).
#[cfg(windows)]
pub(crate) fn builder_rests(why: &'static str) {
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    b.rests = crate::frame::current() + 2;
    static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 20 {
        tracing::warn!(why, "the ray-tracing structure builder rests for this frame and the next: its stages run all or none");
    }
}

/// At a dispatch of a builder pipeline: whether the builder runs (see
/// [`Builder`]).
#[cfg(windows)]
pub(crate) fn builder_runs() -> bool {
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    if !*ALLOWED.get_or_init(|| std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1")) {
        return false;
    }
    let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
    if b.off == b.pipelines.len() || crate::frame::current() < b.rests {
        return false;
    }
    if b.whole {
        return true;
    }
    let missing: Vec<String> = b.pipelines.iter().filter(|p| !make::now(p)).map(|p| make::hashes(p)).collect();
    if !missing.is_empty() {
        b.off = b.pipelines.len();
        tracing::warn!(
            missing = missing.len(),
            of = b.pipelines.len(),
            which = ?missing,
            "the ray-tracing structure builder stays off: not all of its programs have a host pipeline, and its stages run all or none"
        );
        return false;
    }
    b.off = 0;
    tracing::info!(
        pipelines = b.pipelines.len(),
        "the ray-tracing structure builder runs: all of its programs have host pipelines"
    );
    b.whole = true;
    true
}

/// Whether a console program can store to buffer memory: it has a buffer,
/// typed-buffer, scalar-memory, flat or global store or atomic, or code
/// that is not all known (an instruction of those kinds outside our table,
/// an indirect jump, code that does not decode). Stores to textures
/// (image instructions) and to the program's own scratch memory do not
/// count: neither reaches a buffer's host copy. After upstream #413,
/// which leaves scalar-memory stores out and counts image stores.
#[cfg(windows)]
fn stores(program: &victory_shader::NativeProgram) -> bool {
    use victory_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        let name = i.name();
        match i.encoding {
            Encoding::Mubuf
            | Encoding::Mtbuf
            | Encoding::Smem
            | Encoding::Flat
            | Encoding::Global => name.is_none_or(|n| {
                (n.contains("store") || n.contains("atomic")) && !n.contains("scratch")
            }),
            Encoding::Sop1 => name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")),
            _ => false,
        }
    })
}

/// Whether a console program can store to memory through raw addresses
/// (`crate::memory`): a flat or global store or atomic, or code that does
/// not decode. The programs that only walk ray-tracing structures do not,
/// whatever they store through views.
#[cfg(windows)]
fn stores_by_address(program: &victory_shader::NativeProgram) -> bool {
    use victory_shader::gfx10::{Encoding, decode};
    let Ok(code) = decode(&program.code) else {
        return true;
    };
    code.iter().any(|i| {
        matches!(i.encoding, Encoding::Flat | Encoding::Global)
            && i.name()
                .is_none_or(|n| (n.contains("store") || n.contains("atomic")) && !n.contains("scratch"))
    })
}

#[cfg(windows)]
struct LinkedPair {
    mesh: Arc<Shader>,
    pixel: Option<Arc<Shader>>,
}

#[cfg(windows)]
type LinkedKey = ([u8; 32], Option<[u8; 32]>);

#[cfg(windows)]
impl Shader {
    fn from_translated(stage: &'static str, hash: String, translated: Translated) -> Arc<Shader> {
        let cell = OnceLock::new();
        let _ = cell.set(Some(translated));
        Arc::new(Shader {
            stage,
            hash,
            container: Vec::new(),
            ambient: None,
            translated: cell,
            walks: OnceLock::new(),
            shape_bake: std::sync::atomic::AtomicBool::new(false),
        })
    }
}

/// Re-translates a mesh shader together with its paired pixel shader (if any)
/// so arbitrary mesh outputs unread by the pixel shader are pruned under
/// D3D12's 32 KiB mesh output limit (`victory_shader::emit::MESH_OUTPUT_LIMIT`).
#[cfg(windows)]
pub(crate) fn translate_linked(
    ms: &Shader,
    ps: Option<&Shader>,
) -> Option<(Arc<Shader>, Option<Arc<Shader>>)> {
    static LINKED: Mutex<Option<HashMap<LinkedKey, Option<LinkedPair>>>> = Mutex::new(None);
    let key: LinkedKey = (
        *blake3::hash(&ms.container).as_bytes(),
        ps.map(|p| *blake3::hash(&p.container).as_bytes()),
    );
    if let Some(hit) = LINKED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(&key))
    {
        return hit
            .as_ref()
            .map(|pair| (pair.mesh.clone(), pair.pixel.clone()));
    }
    crate::descriptor::host::probe_view_limit();
    let result = match victory_shader::emit::translate_linked(
        &ms.container,
        ps.map(|p| p.container.as_slice()),
    ) {
        Ok((ms_host, ps_host)) => {
            let ms_bytes = victory_shader::emit::mesh_output_bytes(&ms_host.dxil);
            let ms_orig = ms.translated()?;
            let ms_used = ms_orig.used.clone();
            let ms_tables = crate::draw::TablePlan::new(&ms_used, &ms_host.root_indexed_views);
            let mesh = Shader::from_translated(
                ms.stage,
                ms.hash.clone(),
                Translated::of(ms_host, ms_orig.threads, ms_used, ms_tables, ms_orig.stores, ms_orig.stores_by_address),
            );
            let pixel = match (ps, ps_host) {
                (Some(p), Some(host)) => {
                    let ps_orig = p.translated()?;
                    let ps_used = ps_orig.used.clone();
                    let ps_tables = crate::draw::TablePlan::new(&ps_used, &host.root_indexed_views);
                    Some(Shader::from_translated(
                        p.stage,
                        p.hash.clone(),
                        Translated::of(host, ps_orig.threads, ps_used, ps_tables, ps_orig.stores, ps_orig.stores_by_address),
                    ))
                }
                _ => None,
            };
            tracing::info!(
                mesh = %ms.hash,
                pixel = ps.map_or("none", |p| p.hash.as_str()),
                bytes = ms_bytes,
                "mesh and pixel linked under 32 KiB output budget"
            );
            Some(LinkedPair { mesh, pixel })
        }
        Err(e) => {
            tracing::warn!(
                mesh = %ms.hash,
                pixel = ps.map_or("none", |p| p.hash.as_str()),
                error = %e,
                "linked mesh/pixel translation failed"
            );
            None
        }
    };
    let out = result
        .as_ref()
        .map(|pair| (pair.mesh.clone(), pair.pixel.clone()));
    LINKED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(key, result);
    out
}

#[repr(C)]
struct Pipeline {
    object: Object,
    packet: [u32; 8],
    /// Each used stage's container.
    shaders: Vec<Arc<Shader>>,
    /// Whether a list has bound it yet (its shaders are logged then).
    bound: std::sync::atomic::AtomicBool,
    /// What its host pipeline is made from, and the host pipeline once made
    /// (by a worker: the title may release the pipeline meanwhile).
    #[cfg(windows)]
    host: Arc<make::Pending>,
    /// One of the ray-tracing structure builder's ([`Builder`]).
    #[cfg(windows)]
    builder: bool,
}
const _: () = assert!(offset_of!(Pipeline, packet) == 0x10);

/// Stage names, in description order.
const GRAPHICS_STAGES: [&str; 5] = ["vertex", "pixel", "domain", "hull", "geometry"];

fn pipeline<'a>(this: This) -> &'a Pipeline {
    // SAFETY: the title passes one of our pipelines.
    unsafe { &*this.cast::<Pipeline>() }
}

/// List method: logs each pipeline's shaders the first time a list binds
/// it, so a run lists the shaders its frames need first.
pub(crate) fn bound(this: This) {
    bound_inner(this);
}

/// Whether flags that every draw or bind set are read before they are written, so a flag
/// already set is not written again (on by default; `VICTORY_THIN_QUIET_WRITES=0`: written every
/// time, as before). An unconditional atomic write takes the cache line from every other list
/// translator that reads it.
pub(crate) fn quiet_writes() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THIN_QUIET_WRITES").is_none_or(|v| v != "0"))
}

fn bound_inner(this: This) {
    if this.is_null() {
        return;
    }
    let p = pipeline(this);
    // (A load first: a pipeline bound before is not written again by every list that binds it.)
    if quiet_writes() && p.bound.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    if p.bound.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let frame = crate::frame::current();
    for shader in &p.shaders {
        tracing::info!(pipeline = ?this, frame, stage = shader.stage, size = shader.container.len(), hash = %shader.hash, "first bind");
    }
}

/// The host pipeline of a title pipeline; `None` if one of its shaders does
/// not translate, the host refuses it, or it is still being made (its first
/// use starts that, see [`make`]).
#[cfg(windows)]
pub(crate) fn host_pipeline<'a>(this: This) -> Option<&'a host::HostPipeline> {
    if this.is_null() {
        return None;
    }
    make::ready(&pipeline(this).host)
}

/// Whether one of the containers of the title pipeline `this` is one `f`
/// picks (false for none bound). Known at the call, before any host
/// pipeline is made.
#[cfg(windows)]
pub(crate) fn shaders_any(this: This, f: impl Fn(&Shader) -> bool) -> bool {
    !this.is_null() && pipeline(this).shaders.iter().any(|s| f(s))
}

/// Host pipelines queued and not made yet.
#[cfg(windows)]
pub(crate) fn making() -> u64 {
    make::waiting()
}

/// Host pipelines created since the start.
pub(crate) fn made() -> u64 {
    library::MADE.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether the frame about to be shown is not, and the picture on the screen
/// stays as it was (`VICTORY_FIRST_HOLD`, on unless `0`): on a first start
/// ([`library::cold_start`]) while at least 64 host pipelines are being made,
/// for at most 120 s of a run from the first frame held.
///
/// On a first start nothing is listed to be made early, and the first scene
/// asks for some 1,200 pipelines at once: its frames dropped 340 to 2,800
/// draws each for want of them, a black picture at 3-5 fps for half a minute
/// (foxhound #19, RTX 5060 8 GB). Shown instead is the last whole picture,
/// the loading screen. Later starts make the scene's pipelines while the
/// title loads.
#[cfg(windows)]
pub(crate) fn hold_present() -> bool {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
    const MANY: u64 = 64;
    const MOST: std::time::Duration = std::time::Duration::from_secs(120);
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static SINCE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    static HELD: AtomicU64 = AtomicU64::new(0);
    static HOLDING: AtomicBool = AtomicBool::new(false);
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_FIRST_HOLD").is_none_or(|v| v != "0")) || !library::cold_start() {
        return false;
    }
    let waiting = make::waiting();
    let hold = waiting >= MANY && SINCE.get().is_none_or(|since| since.elapsed() < MOST);
    if hold {
        let _ = SINCE.get_or_init(std::time::Instant::now);
        HELD.fetch_add(1, Relaxed);
        if !HOLDING.swap(true, Relaxed) {
            tracing::info!(
                waiting,
                "first start: the picture stays as it was while the pipelines this place draws with are made (VICTORY_FIRST_HOLD)"
            );
        }
    } else if HOLDING.swap(false, Relaxed) {
        tracing::info!(held = HELD.load(Relaxed), waiting, "first start: frames are shown again");
    }
    hold
}

/// Draws and dispatches asked of pipelines left out on purpose since the last
/// call (ray-tracing passes without the structure builder), and the builder's
/// own stages dropped while it is off ([`note_builder_off`]; the frame line
/// counted those as dropped alone).
#[cfg(windows)]
pub(crate) fn take_left_out() -> u64 {
    make::take_left_out() + BUILDER_OFF_LINE.swap(0, std::sync::atomic::Ordering::Relaxed)
}

/// Draws and dispatches dropped since the last [`take_drops`], by reason
/// (every build: release logs name the top reasons every five seconds).
#[cfg(windows)]
static DROPS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

/// Shader hashes as printed in the pipeline diagnostics.
#[cfg(all(windows, feature = "diagnostics"))]
fn parse_skip_hashes(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|hash| !hash.is_empty())
        .filter_map(|hash| {
            if hash.len() == 16 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                Some(hash.to_ascii_lowercase())
            } else {
                tracing::warn!(
                    hash,
                    "VICTORY_SKIP_PIPELINES expects 16-digit shader hashes"
                );
                None
            }
        })
        .collect()
}

#[cfg(all(windows, feature = "diagnostics"))]
fn skipped_shader(p: &Pipeline) -> Option<&str> {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    let hashes = HASHES.get_or_init(|| {
        let value = std::env::var("VICTORY_SKIP_PIPELINES").unwrap_or_default();
        parse_skip_hashes(&value)
    });
    if hashes.is_empty() {
        return None;
    }
    p.shaders
        .iter()
        .find(|shader| hashes.contains(&shader.hash))
        .map(|shader| shader.hash.as_str())
}

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn is_skipped(this: This) -> bool {
    !this.is_null() && skipped_shader(pipeline(this)).is_some()
}

/// Counts a draw or dispatch of `this` intentionally skipped or dropped
/// for want of a host pipeline, or dropped with one (its binding or its
/// buffers failed).
#[cfg(windows)]
pub(crate) fn note_drop(this: This) {
    // Release builds: a thread counts the drops of each pipeline by itself
    // and adds them to [`DROPS`] once 256 have come or a frame has passed,
    // the reason made once per pipeline and frame. A string and the global
    // lock for every dropped draw cost up to 2,900 of each a frame on a cold
    // shader cache (review finding N5). `VICTORY_DROPS_EACH=1`: as before.
    #[cfg(not(feature = "diagnostics"))]
    if !drops_each() {
        let frame = crate::frame::current();
        // `Some(true)`: a new frame, this drop not counted yet; `Some(false)`:
        // 256 counted, this one among them; `None`: counted, no flush.
        let flush = LOCAL_DROPS.with(|local| {
            let mut local = local.borrow_mut();
            if local.frame != frame {
                local.frame = frame;
                return Some(true);
            }
            match local.counts.iter_mut().find(|(p, _, _)| *p == this as usize) {
                Some((_, _, n)) => *n += 1,
                None => {
                    let why = drop_reason(this);
                    local.counts.push((this as usize, why, 1));
                }
            }
            local.calls += 1;
            (local.calls >= 256).then_some(false)
        });
        if let Some(new_frame) = flush {
            flush_local_drops();
            if new_frame {
                // The first drop of a new frame, counted after the flush
                // (a flush at 256 has counted this one already).
                let why = drop_reason(this);
                LOCAL_DROPS.with(|local| {
                    let mut local = local.borrow_mut();
                    local.counts.push((this as usize, why, 1));
                    local.calls += 1;
                });
            }
        }
        return;
    }
    note_why(drop_reason(this));
}

/// [`note_drop`]'s counts on this thread: pipeline, its reason, drops.
#[cfg(all(windows, not(feature = "diagnostics")))]
#[derive(Default)]
struct LocalDrops {
    frame: u64,
    calls: u32,
    counts: Vec<(usize, String, u64)>,
}

#[cfg(all(windows, not(feature = "diagnostics")))]
thread_local! {
    static LOCAL_DROPS: std::cell::RefCell<LocalDrops> = std::cell::RefCell::new(LocalDrops::default());
}

/// This thread's counts into [`DROPS`], under one taking of its lock.
#[cfg(all(windows, not(feature = "diagnostics")))]
fn flush_local_drops() {
    let counts = LOCAL_DROPS.with(|local| {
        let mut local = local.borrow_mut();
        local.calls = 0;
        std::mem::take(&mut local.counts)
    });
    if counts.is_empty() {
        return;
    }
    let mut drops = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    let drops = drops.get_or_insert_with(HashMap::new);
    for (_, why, n) in counts {
        *drops.entry(why).or_default() += n;
    }
}

/// `VICTORY_DROPS_EACH=1`: every dropped draw is counted under the lock at
/// once, as before.
#[cfg(all(windows, not(feature = "diagnostics")))]
fn drops_each() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DROPS_EACH").is_some_and(|v| v == "1"))
}

/// Why a draw or dispatch of `this` is dropped (see [`note_drop`]).
#[cfg(windows)]
fn drop_reason(this: This) -> String {
    if this.is_null() {
        "no pipeline set".to_owned()
    } else {
        let p = pipeline(this);
        #[cfg(feature = "diagnostics")]
        if let Some(hash) = skipped_shader(p) {
            return format!("skipped shader {hash}");
        }
        make::missing(&p.host).unwrap_or_else(|| format!("has a host pipeline, its binding or buffers failed: {}", make::hashes(&p.host)))
    }
}

/// Counts a draw or dispatch dropped for `why`.
#[cfg(windows)]
pub(crate) fn note_why(why: String) {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(0, || format!("DROPPED {why}"));
    let mut drops = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    *drops.get_or_insert_with(HashMap::new).entry(why).or_default() += 1;
}

/// Dispatches dropped as stages of the ray-tracing structure builder while it is off, since the last
/// [`take_drops`]. With the builder off these are hundreds a frame (260 to 1,060 in a loaded scene,
/// 2026-12-01), on the threads that translate lists: counted here, without [`DROPS`]'s lock or a string
/// made for each.
#[cfg(windows)]
static BUILDER_OFF: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// [`BUILDER_OFF`] since the frame line's last [`take_left_out`].
#[cfg(windows)]
static BUILDER_OFF_LINE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Why [`BUILDER_OFF`]'s dispatches were dropped, as the log says it.
#[cfg(windows)]
const BUILDER_OFF_WHY: &str = "a stage of the ray-tracing structure builder, which is off";

/// Counts a dispatch dropped as a stage of the ray-tracing structure builder, which is off.
#[cfg(windows)]
pub(crate) fn note_builder_off() {
    #[cfg(feature = "diagnostics")]
    crate::capture::op(0, || format!("DROPPED {BUILDER_OFF_WHY}"));
    BUILDER_OFF.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    BUILDER_OFF_LINE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// The drops counted since the last call, most first.
#[cfg(windows)]
pub(crate) fn take_drops() -> Vec<(String, u64)> {
    let drops = DROPS.lock().unwrap_or_else(|e| e.into_inner()).take();
    let mut drops: Vec<(String, u64)> = drops.into_iter().flatten().collect();
    let builder_off = BUILDER_OFF.swap(0, std::sync::atomic::Ordering::Relaxed);
    if builder_off > 0 {
        drops.push((BUILDER_OFF_WHY.to_owned(), builder_off));
    }
    // Frame reports only show the first 40 reasons. Keep ties ordered so
    // a HashMap iteration order change cannot change which reasons appear.
    drops.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    drops
}

/// The stage's container, if it has one.
fn copy(stage: &'static str, code: &Bytecode) -> Option<Arc<Shader>> {
    if code.code.is_null() || code.size == 0 {
        return None;
    }
    // SAFETY: the title passes `size` bytes of shader code.
    Some(shader(stage, unsafe {
        std::slice::from_raw_parts(code.code, code.size)
    }))
}

fn hand_out(
    shaders: Vec<Arc<Shader>>,
    #[cfg(windows)] graphics: Option<Box<host::GraphicsState>>,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::trace!(?shaders, "pipeline state");
    crate::device::created_the_usual_way();
    #[cfg(windows)]
    let host = Arc::new(make::Pending::new(shaders.clone(), graphics));
    #[cfg(windows)]
    known::note(host.key(), &shaders, host.graphics.as_deref());
    #[cfg(windows)]
    make::early(&host);
    #[cfg(windows)]
    let builder = of_builder(&shaders);
    #[cfg(windows)]
    if builder {
        // Another stage: the group is looked at again at its next dispatch.
        let mut b = BUILDER.lock().unwrap_or_else(|e| e.into_inner());
        b.pipelines.push(host.clone());
        b.whole = false;
    }
    let pipeline = Box::new(Pipeline {
        object: Object::new(&FUNCTIONS),
        packet: [0; 8],
        #[cfg(windows)]
        host,
        #[cfg(windows)]
        builder,
        shaders,
        bound: std::sync::atomic::AtomicBool::new(false),
    });
    object::hand_out(PIPELINE, pipeline, iid, &PIPELINE_IIDS, out)
}

/// Device method.
pub(crate) extern "system" fn create_graphics(
    _: This,
    desc: *const GraphicsHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let stages = GRAPHICS_STAGES.iter().zip(&desc.stages);
    let shaders = stages.filter_map(|(s, c)| copy(s, c)).collect();
    hand_out(
        shaders,
        #[cfg(windows)]
        None,
        iid,
        out,
    )
}

/// Device method.
pub(crate) extern "system" fn create_compute(
    _: This,
    desc: *const ComputeHead,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    hand_out(
        copy("compute", &desc.stage).into_iter().collect(),
        #[cfg(windows)]
        None,
        iid,
        out,
    )
}

/// Device method 0x1f0: the plain compute description plus console
/// extensions `(desc, extension count, extensions, iid, out)`.
/// shortcut: the extensions (console shader settings) are ignored, as is
/// the rest of the description.
pub(crate) extern "system" fn create_compute_x(
    this: This,
    desc: *const ComputeHead,
    _extensions: u32,
    _extended: *const u8,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    create_compute(this, desc, iid, out)
}

/// A pipeline described as a stream: its size and the subobjects, each a
/// type then its data, padded to 8 bytes.
#[repr(C)]
pub(crate) struct StreamDesc {
    size: usize,
    stream: *const u8,
}

/// A subobject type's size (type included), and the stage it is if it is a
/// shader. The console numbers amplification and mesh shaders 23 and 24
/// (PC: 24 and 25); its own types from 25 on are not sized yet.
fn subobject(kind: u32) -> Option<(usize, Option<&'static str>)> {
    let stage = |name| Some((24, Some(name)));
    match kind {
        1 => stage("vertex"),
        2 => stage("pixel"),
        3 => stage("domain"),
        4 => stage("hull"),
        5 => stage("geometry"),
        6 => stage("compute"),
        23 => stage("amplification"),
        24 => stage("mesh"),
        0 => Some((16, None)),
        12 | 19 => Some((24, None)),
        7 | 15 => Some((40, None)),
        8 => Some((336, None)),
        10 => Some((48, None)),
        11 => Some((56, None)),
        17 => Some((16, None)),
        21 => Some((64, None)),
        22 => Some((32, None)),
        9 | 13 | 14 | 16 | 18 | 20 => Some((8, None)),
        _ => None,
    }
}

/// Device method: a pipeline from a stream; the shaders are kept, and the
/// graphics state for the host pipeline.
pub(crate) extern "system" fn create_stream(
    _: This,
    desc: *const StreamDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.stream.is_null() {
        return E_INVALIDARG;
    }
    let mut shaders = Vec::new();
    #[cfg(windows)]
    let mut graphics = host::GraphicsState::default();
    let mut at = 0;
    while at + 8 <= desc.size {
        // SAFETY: inside the stream the title passes.
        let kind = unsafe { desc.stream.add(at).cast::<u32>().read_unaligned() };
        let Some((size, stage)) = subobject(kind) else {
            tracing::warn!(
                kind,
                at,
                "pipeline subobject of unknown size; the rest is ignored"
            );
            break;
        };
        if let Some(stage) = stage {
            // SAFETY: a shader subobject has its bytecode at +8.
            let code = unsafe { &*desc.stream.add(at + 8).cast::<Bytecode>() };
            shaders.extend(copy(stage, code));
        }
        #[cfg(windows)]
        // SAFETY: a whole subobject of this kind lies at `at`.
        unsafe {
            graphics.read(kind, desc.stream.add(at))
        };
        at += size;
    }
    hand_out(
        shaders,
        #[cfg(windows)]
        Some(Box::new(graphics)),
        iid,
        out,
    )
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &PIPELINE_IIDS).then_some(this);
    object::answer(PIPELINE, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Pipeline>(this)
}

/// IUnknown 3, object 4, device child 1, pipeline 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<PIPELINE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

#[cfg(windows)]
pub(crate) mod host;
#[cfg(windows)]
pub mod known;
#[cfg(windows)]
mod blob_cache;
#[cfg(windows)]
mod library;
#[cfg(windows)]
mod make;
#[cfg(windows)]
pub(crate) mod samplers;

/// Lets the pipeline library's mapped file go from memory when no pipeline
/// has loaded for a while (`library::trim`); called by the host's sweep.
#[cfg(windows)]
pub(crate) fn trim_library() {
    make::trim_stock_fallback();
    library::trim();
}

/// The pipeline library's part of the report when the host device is
/// removed (`library::removal_note`).
#[cfg(windows)]
pub(crate) fn library_removal_note() -> String {
    library::removal_note()
}

/// Keeps compiled host pipelines, and the list of title pipelines to start
/// early, in `dir` (a folder of the cache) across runs.
#[cfg(windows)]
pub fn use_pipeline_cache(dir: std::path::PathBuf) {
    journal::use_dir(dir.with_file_name("pipeline-journal"));
    library::use_pipeline_cache(dir);
}

#[cfg(windows)]
mod journal;

/// Saves the pipeline cache now if anything was added (at the end of a run), and tells the
/// pipeline journal the run ends on purpose.
#[cfg(windows)]
pub fn save_pipeline_cache() {
    journal::ending();
    library::save(true);
}

#[cfg(test)]
mod tests {
    #[cfg(all(windows, feature = "diagnostics"))]
    #[test]
    fn skip_hashes_accepts_full_hashes_only() {
        assert!(super::parse_skip_hashes(" , ").is_empty());
        assert_eq!(
            super::parse_skip_hashes(" 0123456789ABCDEF, 0123456789abcde, xyz, 0011223344556677,"),
            ["0123456789abcdef", "0011223344556677"]
        );
    }

    use super::*;
    use crate::object::{S_OK, slot};

    fn shaders(p: This) -> Vec<(&'static str, Vec<u8>)> {
        pipeline(p)
            .shaders
            .iter()
            .map(|s| (s.stage, s.container.clone()))
            .collect()
    }

    #[test]
    fn pipelines_keep_their_shaders() {
        let (vs, ps) = ([1u8, 2, 3], [4u8; 5]);
        let none = || Bytecode {
            code: std::ptr::null(),
            size: 0,
        };
        let desc = GraphicsHead {
            root: std::ptr::null(),
            stages: [
                Bytecode {
                    code: vs.as_ptr(),
                    size: vs.len(),
                },
                Bytecode {
                    code: ps.as_ptr(),
                    size: ps.len(),
                },
                none(),
                none(),
                none(),
            ],
        };
        let mut p = std::ptr::null();
        assert_eq!(
            create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p),
            S_OK
        );
        assert_eq!(
            shaders(p),
            [("vertex", vs.to_vec()), ("pixel", ps.to_vec())]
        );
        // A second pipeline with the same pixel shader shares its container.
        let mut q = std::ptr::null();
        create_graphics(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut q);
        assert!(Arc::ptr_eq(
            &pipeline(p).shaders[1],
            &pipeline(q).shaders[1]
        ));
        assert_eq!(slot::<extern "system" fn(This) -> u32>(p, 0x10)(p), 0);
    }

    /// The stream layout seen in titles' calls: root
    /// signature, five shader slots (the first a mesh shader), blend, sample
    /// mask, rasterizer, depth-stencil 1, sample description, input layout,
    /// topology, render target and depth formats: 0x2b0 bytes.
    #[test]
    fn streams_yield_their_shaders() {
        let (ms, ps) = ([9u8; 7], [4u8; 5]);
        let mut stream = vec![0u8; 0x2b0];
        let mut put = |at: usize, v: u64| stream[at..at + 8].copy_from_slice(&v.to_le_bytes());
        for (at, kind) in [
            (0x10, 24),
            (0x28, 2),
            (0x40, 3),
            (0x58, 4),
            (0x70, 5),
            (0x88, 8),
            (0x1d8, 9),
            (0x1e0, 10),
            (0x210, 21),
            (0x250, 17),
            (0x260, 12),
            (0x278, 14),
            (0x280, 15),
            (0x2a8, 16),
        ] {
            put(at, kind);
        }
        put(0x18, ms.as_ptr() as u64);
        put(0x20, ms.len() as u64);
        put(0x30, ps.as_ptr() as u64);
        put(0x38, ps.len() as u64);
        // Topology type 3 (triangles), one render target of format 28.
        put(0x278, 14 | 3 << 32);
        put(0x280, 15 | 28 << 32);
        put(0x2a0, 1 << 32);
        let desc = StreamDesc {
            size: stream.len(),
            stream: stream.as_ptr(),
        };
        let mut p = std::ptr::null();
        let hr = create_stream(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p);
        assert_eq!(hr, S_OK);
        assert_eq!(shaders(p), [("mesh", ms.to_vec()), ("pixel", ps.to_vec())]);
        #[cfg(windows)]
        {
            let g = pipeline(p).host.graphics.as_deref().unwrap();
            assert_eq!(g.topology.0, 3);
            assert_eq!(
                (g.targets.NumRenderTargets, g.targets.RTFormats[0].0),
                (1, 28)
            );
        }
    }
}
