//! Stage 61: direct byte-offset typed SRVs on the canonical heap.
//!
//! Adapted from Larp's `crates/larp-gpu/src/byteviews.rs` (GPL-3.0-or-later).
//! ABI checked against Microsoft's DirectX-Headers v1.620.2 d3d12.idl.
//! Unlike Larp's placed-resource element grids, this path uses one resource
//! and requires no aliasing barriers or independent memory copies.

use std::ffi::c_void;
use std::sync::OnceLock;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

const DEVICE15: GUID = GUID::from_u128(0x76cff76f_1e9b_4450_8cdc_34f1af788e5b);
const OPTIONS22: D3D12_FEATURE = D3D12_FEATURE(65);
const BYTE_OFFSET: D3D12_SRV_DIMENSION = D3D12_SRV_DIMENSION(12);

#[repr(C)]
struct Desc {
    format: DXGI_FORMAT,
    dimension: D3D12_SRV_DIMENSION,
    mapping: u32,
    offset: u64,
    size: u64,
    stride: u32,
    flags: D3D12_BUFFER_SRV_FLAGS,
}
const _: () = assert!(size_of::<Desc>() == size_of::<D3D12_SHADER_RESOURCE_VIEW_DESC>());
const _: () = assert!(std::mem::offset_of!(Desc, offset) == 16);
const _: () = assert!(std::mem::offset_of!(Desc, size) == 24);

type TryCreate = unsafe extern "system" fn(*mut c_void, *mut c_void, *const Desc, D3D12_CPU_DESCRIPTOR_HANDLE) -> HRESULT;
struct ByOffset {
    device: IUnknown,
    create: TryCreate,
}
// SAFETY: D3D12 devices are free-threaded and the COM reference is retained.
unsafe impl Send for ByOffset {}
unsafe impl Sync for ByOffset {}

fn by_offset(device: &ID3D12Device) -> Option<&'static ByOffset> {
    static API: OnceLock<Option<ByOffset>> = OnceLock::new();
    API.get_or_init(|| {
        if !crate::switch::on("VICTORY_STAGE61_BYTE_VIEWS") { return None; }
        // OPTIONS22: two BOOLs followed by two UINTs (16 bytes).
        let mut options = [0i32; 4];
        let result = unsafe { device.CheckFeatureSupport(OPTIONS22, options.as_mut_ptr().cast(), size_of_val(&options) as u32) };
        if result.is_err() || options[1] == 0 {
            tracing::warn!(error=?result.err(), supported=options[1], "stage61 byte-offset views unavailable; install Agility SDK 1.620.2 and check driver support");
            return None;
        }
        let mut raw: *mut c_void = std::ptr::null_mut();
        if unsafe { device.query(&DEVICE15, &mut raw) }.is_err() || raw.is_null() {
            tracing::warn!("stage61 ID3D12Device15 unavailable");
            return None;
        }
        let device = unsafe { IUnknown::from_raw(raw) };
        // The 1.620.2 interface appends two trim methods before TryCreateSRV.
        let index = size_of::<ID3D12Device14_Vtbl>() / size_of::<usize>() + 2;
        let create = unsafe { *(*device.as_raw().cast::<*const TryCreate>()).add(index) };
        tracing::info!("stage61 byte-offset views supported (OPTIONS22 / ID3D12Device15)");
        Some(ByOffset { device, create })
    }).as_ref()
}

pub(crate) fn supported(device: &ID3D12Device) -> bool { by_offset(device).is_some() }

/// Called only for a fully contained, aligned, nonempty 12-byte typed SRV.
/// On HRESULT failure the caller stops the experimental feed, never uses an
/// uninitialized descriptor or falls back to an incoherent mirror.
pub(crate) fn srv(device: &ID3D12Device, buffer: &ID3D12Resource, format: DXGI_FORMAT, mapping: u32,
    offset: u64, size: u64, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> bool
{
    let Some(api) = by_offset(device) else { return false; };
    let desc = Desc { format, dimension: BYTE_OFFSET, mapping, offset, size, stride: 0, flags: D3D12_BUFFER_SRV_FLAG_NONE };
    let result = unsafe { (api.create)(api.device.as_raw(), buffer.as_raw(), &desc, at) };
    if result.is_err() {
        tracing::error!(error=%windows::core::Error::from(result), format=format.0, offset, size, "stage61 byte-offset SRV rejected by runtime");
        return false;
    }
    true
}
