// Written by a script from its scan of the build; the types and what each field
// means are in `subrender.rs`.
pub(crate) const TABLES: &[Table] = &[
    Table { rva: 0x75E75A0, len: 0x30, stride: 8, rows: &[0x0], by: By::Slot, fill: Fill::Zero, sites: 7, extra: &[], fields: &[], fix: &[] }, // slot_staging_srvs
    Table { rva: 0x78A9C00, len: 0x1E00, stride: 1280, rows: &[0x0], by: By::Slot, fill: Fill::Copy, sites: 81, extra: &[], fields: &[], fix: &[0x8, 0x190] }, // slot_state_1280b
    Table { rva: 0x84A3600, len: 0x23F0, stride: 1840, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 11, extra: &[], fields: &[], fix: &[] }, // worker_viewports_1484a3600
    Table { rva: 0x87669C0, len: 0x38, stride: 8, rows: &[0x0], by: By::Slot, fill: Fill::Zero, sites: 53, extra: &[], fields: &[], fix: &[] }, // slot_viewport_ptrs
    Table { rva: 0x8767770, len: 0x23F0, stride: 1840, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 17, extra: &[], fields: &[], fix: &[] }, // worker_viewports_148767770
    Table { rva: 0x87703E0, len: 0xDA70, stride: 3728, rows: &[0x0, 0x48D0, 0x91A0], by: By::Worker, fill: Fill::Copy, sites: 79, extra: &[], fields: &[], fix: &[] }, // worker_objs_e90
    Table { rva: 0x8FEF390, len: 0x14040, stride: 13664, rows: &[0x0], by: By::Slot, fill: Fill::Copy, sites: 13, extra: &[], fields: &[], fix: &[] }, // slot_state_13664b
    Table { rva: 0x6891A10, len: 0x14, stride: 4, rows: &[0x0], by: By::Worker, fill: Fill::Ones, sites: 4, extra: &[], fields: &[], fix: &[] }, // pass_vbuf_buffer_index
    Table { rva: 0x75EAC00, len: 0x58, stride: 4, rows: &[0x0, 0x1C, 0x38], by: By::Slot, fill: Fill::Copy, sites: 17, extra: &[], fields: &[], fix: &[] }, // slot_mask_records
    Table { rva: 0x84DCBA8, len: 0x14, stride: 4, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 5, extra: &[], fields: &[(0x53755E, 0x1E8), (0x4EA6662, 0x1E8), (0x55BC90D, 0x1E8)], fix: &[] }, // embedded_u32_1484dcba8
    Table { rva: 0x9DD8F38, len: 0x28, stride: 8, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 0, extra: &[0x5338D1A], fields: &[], fix: &[] }, // embedded_qwords_149dd8f38
    Table { rva: 0x68B6EA0, len: 0x18, stride: 4, rows: &[0x0], by: By::Slot, fill: Fill::Copy, sites: 3, extra: &[], fields: &[], fix: &[] }, // slot_u32_1468b6ea0
    Table { rva: 0x6B4D702, len: 0x5, stride: 1, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 3, extra: &[], fields: &[], fix: &[] }, // worker_bytes_146b4d702
    Table { rva: 0x75DEFC0, len: 0x28, stride: 8, rows: &[0x0], by: By::Thread, fill: Fill::Zero, sites: 12, extra: &[], fields: &[], fix: &[] }, // worker_wait_sems
    Table { rva: 0x75EACC0, len: 0x14, stride: 4, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 5, extra: &[], fields: &[], fix: &[] }, // pass_vbuf_record_counter
    Table { rva: 0x75EACE0, len: 0x14, stride: 4, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 8, extra: &[], fields: &[], fix: &[] }, // pass_vbuf_mode
    Table { rva: 0x7658960, len: 0x6, stride: 1, rows: &[0x0], by: By::Slot, fill: Fill::Copy, sites: 3, extra: &[], fields: &[], fix: &[] }, // slot_bytes_147658960
    Table { rva: 0x77AEBE8, len: 0x12, stride: 1, rows: &[0x0, 0xC], by: By::Slot, fill: Fill::Copy, sites: 11, extra: &[], fields: &[], fix: &[] }, // slot_flags_a_b
    Table { rva: 0x84A1030, len: 0x23F0, stride: 1840, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 8, extra: &[], fields: &[], fix: &[] }, // worker_1840_1484a1030
    Table { rva: 0x84A3420, len: 0x28, stride: 8, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 3, extra: &[], fields: &[], fix: &[] }, // worker_qwords_1484a3420
    Table { rva: 0x85283E0, len: 0x14, stride: 4, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 2, extra: &[], fields: &[], fix: &[] }, // worker_u32_1485283e0
    Table { rva: 0x8528400, len: 0x28, stride: 8, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 1, extra: &[], fields: &[], fix: &[] }, // worker_qwords_148528400
    Table { rva: 0x8528430, len: 0x28, stride: 8, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 2, extra: &[], fields: &[], fix: &[] }, // worker_qwords_148528430
    Table { rva: 0x8528460, len: 0x50, stride: 16, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 2, extra: &[], fields: &[], fix: &[] }, // worker_16b_148528460
    Table { rva: 0x855A520, len: 0x23F0, stride: 1840, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 6, extra: &[], fields: &[], fix: &[] }, // worker_1840_14855a520
    Table { rva: 0x855D060, len: 0x23F0, stride: 1840, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 6, extra: &[], fields: &[], fix: &[] }, // worker_1840_14855d060
    Table { rva: 0x8767740, len: 0x5, stride: 1, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 3, extra: &[], fields: &[], fix: &[] }, // worker_bytes_148767740
    Table { rva: 0x8767745, len: 0x5, stride: 1, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 3, extra: &[], fields: &[], fix: &[] }, // worker_bytes_148767745
    Table { rva: 0x876FEB0, len: 0x140, stride: 64, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 3, extra: &[], fields: &[], fix: &[] }, // worker_64b_14876feb0
    Table { rva: 0x876FFF0, len: 0x50, stride: 16, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 3, extra: &[], fields: &[], fix: &[] }, // worker_16b_14876fff0
    Table { rva: 0x8770040, len: 0x50, stride: 16, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 25, extra: &[], fields: &[], fix: &[] }, // worker_16b_148770040
    Table { rva: 0x87BAA00, len: 0x168, stride: 72, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 19, extra: &[], fields: &[], fix: &[] }, // worker_72b_1487baa00
    Table { rva: 0x8FCA220, len: 0x300, stride: 128, rows: &[0x0], by: By::Slot, fill: Fill::Copy, sites: 96, extra: &[], fields: &[], fix: &[] }, // skel_draw_constants
    Table { rva: 0x8FCA520, len: 0x198, stride: 68, rows: &[0x0], by: By::Slot, fill: Fill::Copy, sites: 30, extra: &[], fields: &[], fix: &[] }, // slot_state_68b
    Table { rva: 0x8FCA6C0, len: 0x7F8, stride: 340, rows: &[0x0], by: By::Slot, fill: Fill::Copy, sites: 28, extra: &[], fields: &[], fix: &[] }, // slot_state_340b
    Table { rva: 0x8FCAEC0, len: 0x2FE8, stride: 2044, rows: &[0x0], by: By::Slot, fill: Fill::Copy, sites: 132, extra: &[], fields: &[], fix: &[] }, // slot_state_2044b
    Table { rva: 0x8FCDEB0, len: 0xF60, stride: 656, rows: &[0x0], by: By::Slot, fill: Fill::Copy, sites: 83, extra: &[], fields: &[], fix: &[] }, // slot_state_656b
    Table { rva: 0x8FCEE10, len: 0x48, stride: 12, rows: &[0x0], by: By::Slot, fill: Fill::Copy, sites: 8, extra: &[], fields: &[], fix: &[] }, // slot_state_12b
    Table { rva: 0x8FCEE60, len: 0x6C0, stride: 288, rows: &[0x0], by: By::Slot, fill: Fill::Copy, sites: 78, extra: &[], fields: &[], fix: &[] }, // slot_state_288b
    Table { rva: 0x8FCF520, len: 0x198, stride: 68, rows: &[0x0], by: By::Slot, fill: Fill::Copy, sites: 16, extra: &[], fields: &[], fix: &[] }, // slot_state_68b_b
    Table { rva: 0x8FCF880, len: 0x48, stride: 4, rows: &[0x0, 0x18, 0x30], by: By::Slot, fill: Fill::Copy, sites: 3251, extra: &[], fields: &[], fix: &[] }, // slot_dirty
    Table { rva: 0x8FCF8D4, len: 0x6, stride: 1, rows: &[0x0], by: By::Slot, fill: Fill::Copy, sites: 6, extra: &[], fields: &[], fix: &[] }, // slot_bytes_148fcf8d4
    Table { rva: 0x8FCF8E0, len: 0x18, stride: 4, rows: &[0x0], by: By::Slot, fill: Fill::Copy, sites: 12, extra: &[], fields: &[], fix: &[] }, // slot_u32_148fcf8e0
    Table { rva: 0x8FCF900, len: 0x18, stride: 4, rows: &[0x0], by: By::Slot, fill: Fill::Copy, sites: 4, extra: &[], fields: &[], fix: &[] }, // slot_u32_148fcf900
    Table { rva: 0x908F660, len: 0x30, stride: 8, rows: &[0x0], by: By::Slot, fill: Fill::Copy, sites: 6, extra: &[], fields: &[], fix: &[] }, // slot_qwords_14908f660
    Table { rva: 0x908F690, len: 0x30, stride: 8, rows: &[0x0], by: By::Slot, fill: Fill::Copy, sites: 6, extra: &[], fields: &[], fix: &[] }, // slot_qwords_14908f690
    Table { rva: 0x9C3B750, len: 0x14, stride: 4, rows: &[0x0], by: By::Worker, fill: Fill::Ones, sites: 4, extra: &[], fields: &[], fix: &[] }, // worker_u32_149c3b750
    Table { rva: 0x9C3B770, len: 0x14, stride: 4, rows: &[0x0], by: By::Worker, fill: Fill::Ones, sites: 9, extra: &[], fields: &[], fix: &[] }, // worker_u32_149c3b770
    Table { rva: 0xA942F20, len: 0x5, stride: 1, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 17, extra: &[], fields: &[], fix: &[] }, // worker_bytes_14a942f20
    Table { rva: 0xA942F30, len: 0x50, stride: 16, rows: &[0x0], by: By::Worker, fill: Fill::Zero, sites: 7, extra: &[], fields: &[], fix: &[] }, // worker_16b_14a942f30
    Table { rva: 0x9C3D670, len: 0x140, stride: 64, rows: &[0x0], by: By::Thread, fill: Fill::Zero, sites: 5, extra: &[], fields: &[], fix: &[] }, // subrender_workers
    Table { rva: 0x9C3D7F0, len: 0x14, stride: 4, rows: &[0x0], by: By::Rank, fill: Fill::Zero, sites: 8, extra: &[], fields: &[], fix: &[] }, // subrender_rank_budget
];

pub(crate) const RESET_TABLE: usize = 47;

pub(crate) const DIRTY_TABLE: usize = 40;

pub(crate) const SEMAPHORE_TABLE: usize = 13;

pub(crate) const STAGING_TABLE: usize = 0;

pub(crate) const VIEWPORT_POINTERS_TABLE: usize = 3;

pub(crate) const REPLAY: &[(usize, u32)] = &[
    (0x206EA0, 0x0), (0x209050, 0x800), (0x8CBED0, 0x0), (0x8CC5D0, 0x0), (0x978E60, 0x0), (0xA689C0, 0x0),
    (0xFF0120, 0x410), (0x1034A30, 0x0), (0x1181470, 0x0), (0x11818D0, 0x0), (0x15BFC30, 0x0), (0x175E380, 0x0),
    (0x204FEC0, 0x0), (0x2050590, 0x0), (0x2053340, 0x0), (0x2053670, 0x0), (0x2053D20, 0x0), (0x20543E0, 0x0),
    (0x2054740, 0x0), (0x37510C0, 0x0), (0x37517B0, 0x0), (0x37521B0, 0x0), (0x4E35520, 0x0), (0x4E55390, 0x0),
    (0x4E55600, 0x0), (0x4E55D80, 0x0), (0x4E565A0, 0x0), (0x4E57340, 0x0), (0x4E7BD10, 0x0), (0x4E96E50, 0x0),
    (0x4EFBE60, 0x0), (0x4F192A0, 0x100), (0x4F19610, 0x100), (0x4F199D0, 0x100), (0x4F19DC0, 0x100), (0x4F4DC10, 0x0),
    (0x4FA7AD0, 0x618), (0x4FA8650, 0x0), (0x4FA8840, 0x618), (0x5004200, 0x800), (0x5004850, 0x800), (0x5004C30, 0x800),
    (0x50050D0, 0x0), (0x5005BC0, 0x800), (0x50178C0, 0x0), (0x5095490, 0x0), (0x5095DE0, 0x0), (0x5096530, 0x0),
    (0x50CD410, 0x0), (0x50CF790, 0x0), (0x50D2200, 0x0), (0x50D30E0, 0x0), (0x50D3FC0, 0x0), (0x50D4700, 0x0),
    (0x50D4DC0, 0x0), (0x50D54E0, 0x0), (0x50D6C20, 0x0), (0x50D75D0, 0x0), (0x51DA8C0, 0x0), (0x51FAB80, 0x0),
    (0x5216120, 0x0), (0x52168A0, 0x0), (0x525C1F0, 0x0), (0x525CB20, 0x0), (0x5339BE0, 0x20), (0x5339F90, 0x0),
    (0x533A630, 0x0), (0x533ADA0, 0x0), (0x533B480, 0x0), (0x533BB70, 0x0), (0x533C260, 0x0), (0x533C970, 0x0),
    (0x533D270, 0x0), (0x533DB70, 0x0), (0x533E470, 0x0), (0x533ED70, 0x0), (0x533F4A0, 0x0), (0x533FE70, 0x0),
    (0x5340B70, 0x0), (0x5341290, 0x0), (0x53419F0, 0x0), (0x5342B30, 0x0), (0x5343C80, 0x0), (0x53B3B70, 0x0),
    (0x53C8630, 0x0), (0x53C8F20, 0x0), (0x53CB980, 0x0), (0x550DC10, 0x0), (0x557CD60, 0x0), (0x557D730, 0x0),
    (0x557DE80, 0x0), (0x557E540, 0x0), (0x557EC50, 0x0), (0x557F310, 0x0), (0x557F9D0, 0x0), (0x5580080, 0x0),
    (0x5580730, 0x0), (0x5580DE0, 0x0), (0x5581630, 0x0), (0x5581DC0, 0x0),
];

pub(crate) const PARTICLE_USES: &[(usize, usize)] = &[
        (0xC530A, 0),
        (0x4DE565F, 0),
        (0x4F5DD35, 0),
        (0xC5335, 1),
        (0x4AA60D, 1),
        (0x4AA666, 1),
        (0x4AA698, 1),
        (0x4F5DD60, 1),
        (0x5338C0E, 2),
];
