// The entries of `by_hash::OWN_BARRIERS`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // CS_CollectTriangles_Meshlets (1024 x 1 x 1: sixteen console waves; 32 KiB of LDS
    // allocated). Per group: dword 0 the highest visible triangle index, 1 the compaction
    // counter, 2 the visible count, 3 the base of the group's indices, 4.. one bit per triangle.
    // - 0x50-0x64: thread 0 sets dwords 0-3; 0x7c-0xcc: every thread zeroes the bit words, 0x1ff7
    //   of them (the clamp at 0x36e8 is the same capacity in triangles, 0x1ff7 x 32): dwords
    //   4..8186, so the program's arrays end at dword 8187. Barrier at 0xd8.
    // - 0x108-0x36c0: each thread culls triangles; a kept one sets its bit with `ds_or_b32` and
    //   counts into dword 2 with `ds_add_u32` (0x2740, 0x2d60, 0x36a0 and their pairs), and the
    //   highest index goes in with `ds_max_i32` (0x36c0): atomics only, nothing read. Barrier at
    //   0x36cc. The bit's word is bounded by the triangle count from a constant buffer alone:
    //   that no index reaches 0x1ff7 x 32 is the program's own premise (it clears no word past
    //   dword 8186, and reserves no more index slots than that at 0x36e8).
    // - 0x36d0-0x393c: thread 0 alone (the mask of thread index 0 made at 0x34) reads dword 2
    //   and writes it clamped, then writes dword 2 = 0 or dword 3 = the base around its
    //   reservation of the group's index range in a buffer (`buffer_atomic_cmpswap` loop).
    //   Barrier at 0x3948.
    // - 0x394c-0x3c04: every thread reads dwords 0 and 3, then walks indices 1024 apart: reads
    //   its bit word (0x39c4) and dword 0 (0x3bec), and the wave appends the kept triangles
    //   (0x39b4-0x3a40: first lane by `s_ff1_i32_b64` of EXEC and the lane number from
    //   `v_mbcnt`, its `ds_add_rtn_u32` at 0x3a14 adds the wave's count from `s_bcnt1_i32_b64`
    //   to dword 1, every lane takes the returned base, read with `v_readfirstlane_b32` at
    //   0x3a28, plus its count of kept lanes below it from `v_mbcnt`). Reads, and atomics on
    //   dword 1 alone.
    // - 0x3c1c-0x3cb0: thread 0 reads dwords 2 and 3 for the draw's arguments.
    // A half-wave appends its own lanes: each kept triangle still gets a slot of its own in the
    // group's range, in another order among the group's waves (which race for dword 1 on the
    // console as well).
    (0x6b82_bc7d_2201_6cb5, 8187),
    // CS_CollectTriangles (1024 x 1 x 1; 32 KiB of LDS allocated): the program above in another
    // build, with the same LDS layout, the same phases and the same count of every LDS, barrier
    // and lane instruction; only the culling and the tail differ.
    // - 0x50-0x64: thread 0 sets dwords 0-3; 0x7c-0xcc: every thread zeroes the bit words 4..8186
    //   (`v_cmpx_gt_u32 0x1ff7, v0`, the loop while the index is at most 0x1ff6), so the arrays
    //   end at dword 8187. Barrier at 0xd8.
    // - 0x108-0x3140: `ds_or_b32` of the bit and `ds_add_u32` on dword 2 (0x21c0/0x21c8,
    //   0x27e0/0x27e8, 0x3120/0x3128), `ds_max_i32` on dword 0 (0x3140): atomics only, nothing
    //   read. Barrier at 0x314c.
    // - 0x3150-0x33bc: thread 0 alone (the mask of thread index 0 made at 0x34): reads dword 2,
    //   writes it clamped to 0x3fee0 (0x1ff7 x 32, 0x3168), reserves the group's range with the
    //   `buffer_atomic_cmpswap` loop (0x324c), writes dword 2 or 3 (0x33a4/0x33b4). Barrier at
    //   0x33c8.
    // - 0x33cc-0x3574: every thread reads dwords 0 and 3 and walks indices 1024 apart: its bit
    //   word (0x343c), dword 0 (0x355c), and the wave's append (`s_ff1_i32_b64` 0x342c,
    //   `v_mbcnt` 0x3450-0x346c, `s_bcnt1_i32_b64` 0x3480, `ds_add_rtn_u32` on dword 1 0x348c,
    //   `v_readfirstlane_b32` 0x34a0; each kept lane's slot is that base plus its `v_mbcnt`
    //   count, 0x34c0). Reads, and atomics on dword 1 alone.
    // - 0x357c-0x35ac: thread 0 reads dwords 2 and 3 for the draw's arguments.
    (0x6832_a9da_15c2_e584, 8187),
    // CS_BuildProjDecalTrailVertexBufferFromNodes (512 x 1 x 1: eight console waves; 5248 dwords
    // of LDS allocated). Dwords 0..1023 sort keys, 1024 the base of the group's output, 1025 the
    // output count, 1026 the record count, 1027.., 2051.., 3075.., 4099.. four payload arrays of
    // 1024 (byte offsets 0x100c and 0x300c, each with its pair 16 x 64 x 4 bytes on).
    // - 0x34-0xa8: every thread writes -1 to keys t and t + 512; 0xac-0xdc: thread 0 zeroes
    //   dwords 1024-1026. Barrier at 0xe4.
    // - 0xe8-0x2b0: every thread looks at records t and t + 512 and the wave appends the kept
    //   ones: the first lane (`s_ff1_i32_b64` of EXEC 0x128, `v_cmpx_eq_i32` with its `v_mbcnt`
    //   0x1a8) adds the wave's `s_bcnt1_i32_b64` count to dword 1026 with `ds_add_rtn_u32`
    //   (0x1bc); each kept lane's slot is the returned base (`v_readfirstlane_b32` 0x1d0) plus
    //   its `v_mbcnt` count of kept lanes below it (0x178-0x180, 0x1d8), and it writes its own
    //   key (0x1f8) and payloads (0x200, 0x208) there. At most 1024 records, so slots stay below
    //   1024 and the payloads below dword 5123. Then the whole wave sums the lanes' sizes
    //   (0x234-0x280: `s_or_saveexec_b64 -1`, DPP, `v_permlanex16_b32`, `v_readlane_b32` lanes 32
    //   and 0) and the first lane adds the sum to dword 1025 with `ds_add_u32` (0x2a8). Atomics
    //   on 1025 and 1026, and each slot written by its one lane. Barrier at 0x2b8.
    // - 0x2bc-0x5c8: thread 0 reads dword 1025 and writes the output's base to 1024 (0x2d8,
    //   0x300); every thread reads 1026 (0x368); a bitonic sort of the keys and payloads in loops
    //   on scalars (the count read from 1026, rounded up to a power of two: at most 1024), with
    //   barriers at 0x4bc and 0x5c8 after every step: in a step each lane below half the count
    //   swaps one pair, (base + off, base + k - 1 - off) at 0x3d0-0x404 and (j, j + h) at
    //   0x4e8-0x514 (h = s23 / 4, 0x4ec and 0x508), pairs no other lane of the step touches.
    //   Barrier at 0x5ec.
    // - 0x5f0-: reads only (0x5f8-0x6d0); nothing after 0x6e0 touches LDS.
    // A host wave reserves its own count on 1026 and adds its own sum to 1025: each kept record
    // still gets a slot of its own, and the group's total is the same.
    (0x1d43_4307_d981_352a, 5123),
    // CS_BuildProjDecalTrailProjectionBoxInstances (512 x 1 x 1; 5248 dwords of LDS allocated):
    // the program above, its code through 0x700 the same up to registers and LDS offsets. Dword
    // 1024 the output count, 1025 the record count, payloads at 1026.., 2050.., 3074.., 4098..
    // (byte offsets 0x1008 and 0x3008), 5122 the output's base.
    // - 0x34-0xb0: keys t and t + 512 to -1; 0xb4-0xdc: thread 0 zeroes dwords 1024-1025.
    //   Barrier at 0xe4.
    // - 0xe8-0x2a0: the wave append of the kept records on dword 1025 (`ds_add_rtn_u32` 0x1ac,
    //   base by `v_readfirstlane_b32` 0x1c0, slot 0x1c8; key 0x1e4, payloads 0x1ec, 0x1f4), the
    //   whole wave's sum (0x224-0x270) added by the first lane to dword 1024 (`ds_add_u32`
    //   0x298). Barrier at 0x2a8.
    // - 0x2ac-0x560: thread 0 reads 1024 and writes dword 5122 (0x2c8, 0x2f4); every thread
    //   reads 1025 (0x304); the same sort, barriers at 0x454 and 0x560. Barrier at 0x584.
    // - 0x588-: reads only (0x590-0x628).
    (0x3b02_415f_67c6_b0d8, 5123),
]
