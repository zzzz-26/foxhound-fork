//! Synthetic console compute container for the page-directory tests.

/// Packages GFX10 instructions and one four-DWORD root-constants parameter
/// (input and output guest addresses) using the layouts in `native.rs`.
pub(crate) fn boundary_container(
    code: &[u32],
    vgprs: u16,
    rsrc2: u32,
    threads: [u32; 3],
) -> Vec<u8> {
    fn write_word(bytes: &mut [u8], at: usize, value: u32) {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    fn write_qword(bytes: &mut [u8], at: usize, value: u64) {
        bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    const COMPUTE_RECORD: usize = 0x68;
    const STAGE_DATA: usize = COMPUTE_RECORD + 0x54;
    const ROOT_LAYOUT: usize = STAGE_DATA + 0x34;
    const CODE: usize = ROOT_LAYOUT + 20;

    let mut payload = vec![0; CODE];
    write_qword(&mut payload, 0, 6);
    for slot in [0x08, 0x10, 0x18, 0x20, 0x28, 0x30, 0x48] {
        write_qword(&mut payload, slot, 0xDEAD_BEEF_DEAD_BEEF);
    }
    write_qword(&mut payload, 0x60, COMPUTE_RECORD as u64);
    write_qword(&mut payload, COMPUTE_RECORD, CODE as u64);
    write_qword(&mut payload, COMPUTE_RECORD + 8, (code.len() * 4) as u64);
    write_word(&mut payload, COMPUTE_RECORD + 0x14, 1 << 5); // Wave32.
    write_qword(&mut payload, COMPUTE_RECORD + 0x28, ROOT_LAYOUT as u64);
    write_word(&mut payload, COMPUTE_RECORD + 0x38, 1);
    write_word(&mut payload, COMPUTE_RECORD + 0x50, u32::from(vgprs));
    write_word(&mut payload, STAGE_DATA + 0x24, rsrc2);
    for (axis, size) in threads.into_iter().enumerate() {
        write_word(&mut payload, STAGE_DATA + 0x28 + 4 * axis, size);
    }
    write_word(&mut payload, ROOT_LAYOUT + 8, 4); // s[0:3].
    payload.extend(code.iter().flat_map(|word| word.to_le_bytes()));

    let mut fssm = b"FSSM".to_vec();
    fssm.extend(0x101_u32.to_le_bytes());
    fssm.extend((payload.len() as u64).to_le_bytes());
    fssm.extend(payload);
    let mut compressed = vec![0; zlib_rs::compress_bound(fssm.len())];
    let (packed, status) = zlib_rs::compress_slice(&mut compressed, &fssm, Default::default());
    assert_eq!(status, zlib_rs::ReturnCode::Ok);

    const DXIL_PART: usize = 36;
    const PART_DATA: usize = DXIL_PART + 8;
    const XDAT: usize = PART_DATA + 24;
    const NATIVE_BLOB: usize = XDAT + 24;

    let mut container = vec![0; NATIVE_BLOB];
    container[..4].copy_from_slice(b"DXBC");
    write_word(&mut container, 20, 1); // Container version.
    write_word(&mut container, 28, 1);
    write_word(&mut container, 32, DXIL_PART as u32);
    container[DXIL_PART..DXIL_PART + 4].copy_from_slice(b"DXIL");
    write_word(&mut container, PART_DATA, 0x50066); // Compute SM 6.6.
    container[PART_DATA + 8..PART_DATA + 12].copy_from_slice(b"DXIL");
    write_word(&mut container, PART_DATA + 12, 0x106);
    container[XDAT..XDAT + 4].copy_from_slice(b"XDAT");
    write_word(&mut container, XDAT + 4, 1);
    write_word(&mut container, XDAT + 8, 0x24);
    write_word(&mut container, XDAT + 12, 0x0d); // Native code.
    write_word(&mut container, XDAT + 16, (NATIVE_BLOB - PART_DATA) as u32);
    write_word(&mut container, XDAT + 20, (24 + packed.len()) as u32);
    container.extend(b"XBCH");
    container.extend(3_u32.to_le_bytes());
    container.extend((packed.len() as u64).to_le_bytes());
    container.extend((fssm.len() as u64).to_le_bytes());
    container.extend_from_slice(packed);

    let size = container.len().next_multiple_of(4);
    container.resize(size, 0);
    write_word(&mut container, 24, size as u32);
    write_word(&mut container, DXIL_PART + 4, (size - PART_DATA) as u32);
    write_word(
        &mut container,
        PART_DATA + 4,
        ((size - PART_DATA) / 4) as u32,
    );
    container
}
