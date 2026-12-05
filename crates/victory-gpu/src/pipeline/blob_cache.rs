//! Experimental per-PSO cache, inspired by the Larp community fork's
//! pipeline/blobs.rs (GPL-3.0-or-later). Keep the established library path
//! as the default and preserve the NVIDIA static-sampler bypass.
use std::cell::Cell;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::*;

const MAGIC: &[u8; 8] = b"FHPso001";
const HEADER: usize = 48;
const MAX_ENTRY: usize = 64 << 20;
// A conservative per-process write allowance, including replacements. No
// unbounded in-memory writer queue. An entry already on disk costs nothing.
const WRITE_LIMIT: u64 = 2 << 30;
static WRITTEN: AtomicU64 = AtomicU64::new(0);
static HITS: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static SAVED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static NEXT: AtomicU64 = AtomicU64::new(0);
thread_local! { static DURABLE: Cell<bool> = const { Cell::new(false) }; }

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_STAGE46_PSO_BLOBS").is_some_and(|v| v == "1"))
}

pub(super) fn begin() { DURABLE.set(false); }
pub(super) fn durable() -> bool { DURABLE.get() }

fn header(bytes: &[u8]) -> [u8; HEADER] {
    let mut h = [0; HEADER];
    h[..8].copy_from_slice(MAGIC);
    h[8..16].copy_from_slice(&(bytes.len() as u64).to_le_bytes());
    h[16..].copy_from_slice(blake3::hash(bytes).as_bytes());
    h
}

fn read(path: &Path) -> Option<Vec<u8>> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut h = [0; HEADER];
    f.read_exact(&mut h).ok()?;
    let len = usize::try_from(u64::from_le_bytes(h[8..16].try_into().ok()?)).ok()?;
    if &h[..8] != MAGIC || len == 0 || len > MAX_ENTRY || f.metadata().ok()?.len() != (HEADER + len) as u64 {
        return None;
    }
    let mut bytes = Vec::new();
    f.take(len as u64 + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() == len && header(&bytes) == h).then_some(bytes)
}

fn store(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().ok_or_else(|| std::io::Error::other("no cache parent"))?;
    std::fs::create_dir_all(parent)?;
    let temp = path.with_extension(format!("tmp-{}-{}", std::process::id(), NEXT.fetch_add(1, Relaxed)));
    let result = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&temp)?;
        f.write_all(&header(bytes))?;
        f.write_all(bytes)?;
        drop(f);
        std::fs::rename(&temp, path)
    })();
    if result.is_err() { let _ = std::fs::remove_file(&temp); }
    result
}

fn count(counter: &AtomicU64) {
    let n = counter.fetch_add(1, Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::info!(hits = HITS.load(Relaxed), refused = REFUSED.load(Relaxed),
            saved = SAVED.load(Relaxed), failed = FAILED.load(Relaxed),
            write_bytes = WRITTEN.load(Relaxed), "stage46 per-PSO cache (cumulative)");
    }
}

// The closure must construct the SAME full descriptor with or without the
// cached-state field. D3D12 validates adapter, driver and description. A
// failed cached creation always gets one ordinary creation attempt.
pub(super) fn create_at(path: &Path, create: impl Fn(Option<&[u8]>) -> windows::core::Result<ID3D12PipelineState>) -> windows::core::Result<ID3D12PipelineState> {
    begin();
    if let Some(bytes) = read(path) {
        match create(Some(&bytes)) {
            Ok(pso) => {
                count(&HITS);
                super::library::LOADED.fetch_add(1, Relaxed);
                DURABLE.set(true);
                return Ok(pso);
            }
            Err(_) => count(&REFUSED),
        }
    }
    let pso = create(None)?;
    super::library::MADE.fetch_add(1, Relaxed);
    // SAFETY: the live blob owns these bytes until the write finishes. No
    // copy into an unbounded pending queue or pointer beyond the call.
    let saved = unsafe { pso.GetCachedBlob() }.ok().is_some_and(|blob| {
        let len = unsafe { blob.GetBufferSize() };
        if len == 0 || len > MAX_ENTRY || crate::residency::critical_commit() { return false; }
        if WRITTEN.fetch_update(Relaxed, Relaxed, |old| old.checked_add((HEADER + len) as u64).filter(|&new| new <= WRITE_LIMIT)).is_err() { return false; }
        let ptr = unsafe { blob.GetBufferPointer() };
        if ptr.is_null() { return false; }
        let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) };
        store(path, bytes).is_ok()
    });
    if saved { count(&SAVED); } else { count(&FAILED); }
    DURABLE.set(saved);
    Ok(pso)
}

pub(super) fn cached(bytes: Option<&[u8]>) -> D3D12_CACHED_PIPELINE_STATE {
    bytes.map_or_else(D3D12_CACHED_PIPELINE_STATE::default, |b| D3D12_CACHED_PIPELINE_STATE {
        pCachedBlob: b.as_ptr().cast(), CachedBlobSizeInBytes: b.len(),
    })
}

pub(super) fn create(name: &str, make: impl Fn(Option<&[u8]>) -> windows::core::Result<ID3D12PipelineState>) -> Option<windows::core::Result<ID3D12PipelineState>> {
    begin();
    if !enabled() || !super::library::blob_allowed() { return None; }
    let folder = super::library::folder()?;
    if name.len() != 32 || !name.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
    Some(create_at(&folder.join("stage46-pso-blobs").join(&name[..2]).join(&name[2..]), make))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stage46_blob_rejects_corruption_and_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        store(&path, b"data").unwrap();
        assert_eq!(read(&path).as_deref(), Some(&b"data"[..]));
        let mut bad = std::fs::read(&path).unwrap();
        bad[HEADER] ^= 1;
        std::fs::write(&path, &bad).unwrap();
        assert!(read(&path).is_none());
        std::fs::write(&path, &bad[..HEADER + 1]).unwrap();
        assert!(read(&path).is_none());
        store(&path, b"replacement").unwrap();
        assert_eq!(read(&path).as_deref(), Some(&b"replacement"[..]));
        std::fs::write(&path, [0; HEADER]).unwrap();
        assert!(read(&path).is_none());
    }
}
