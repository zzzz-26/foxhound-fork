// The entries of `by_hash::WHOLE`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // CS_GenerateShadowMasks_HairOnly (8 x 8 threads: one 8 x 8-pixel tile per console wave).
    // The wave is the tile, and its 64 lanes are also 64 workers on a list:
    // - 0x7128-0x7364: six reductions over all 64 lanes (`s_or_saveexec_b64 s16, -1`, DPP
    //   rows of `v_min_f32` / `v_max_f32`, `v_permlanex16_b32`, `v_readlane_b32` of lanes 32
    //   and 0): the minimum and maximum of the tile's positions, its bounding box.
    // - 0x7368-0x75e0: lane n tests list entries n, n + 64, ... against that box (`v_mbcnt`
    //   of -1 is the lane's number, `v_cmpx_gt_u32 s26, v27`, `v_add_nc_u32 v27, 64, v27`),
    //   a loop the wave leaves together (`s_cbranch_scc1` at 0x75e0 on a mask operation).
    // - 0x1ba4, 0x1bd0, 0x27e4 ... 0x762c: `s_bcnt1_i32_b64` of masks as "some pixel of
    //   the tile" / "every pixel of the tile" choosing the path of the whole tile.
    // - 0x7720-0x7ad8: the tile's results go out through first-lane atomics
    //   (`buffer_atomic_add` at 0x782c, 0x7908, 0x7a70, `buffer_atomic_umax` at 0x78a0) with
    //   counts over the tile's lanes, and through LDS (0x79f0, 0x7ad8).
    // Each host wave on its own gives the upper four rows of the tile their own box, tested
    // by lanes 32-63 against entries 32-63 only, and two paths through one tile.
    (0x0a5ecfee6b79e13b, Rule::WaveWide),
    // The tiled shadow programs (`CS_ShadowRenderTiled*_9945271c`). A thread group is one
    // tile of the tile list (8 x 16 or 16 x 16 threads: two or four console waves); the code
    // steers the filtering of a wave's block of pixels by what its 64 lanes hold together,
    // HLSL's wave operations expanded by the console compiler (addresses of the first of
    // each kind, in f133e35efed2a48a unless named; each program repeats them per cascade):
    // - "every lane's three weights are 1.0": `v_cmp_eq_f32` x 3, `s_and_b64`,
    //   `s_xor_b64 .., exec`, `s_bcnt1_i32_b64` and `s_cselect_b32 .., 0, 1` (0x19c8-0x1a34),
    //   a scalar that later opens a path for the whole wave (`s_cbranch_vccz` at 0x1eb4); in
    //   fa0bd10a35bfef3c the count is branched on at once (0x1764-0x179c);
    // - "every lane holds the first lane's value": `v_readfirstlane_b32`, `v_cmp_eq_f32`,
    //   `s_xor_b64 .., exec`, `s_bcnt1_i32_b64`, `s_cbranch_scc0` (0x38b8-0x38cc; 0x2554 in
    //   20b78ee12ecdb57d): unless they do, all the wave's lanes take the wide filter, whose
    //   result replaces the narrow one's also in the lanes that agreed (0x38d0-0x3ff8);
    // - "some lane's sample is below 0": `v_cmp_gt_f32`, `s_bcnt1_i32_b64 .., vcc`,
    //   `s_cbranch_scc0` (0x5c58-0x5c64; 0x40b8 in ce79e9eba7ae0348, 0x42ac in
    //   fa0bd10a35bfef3c) around code that every lane left in EXEC then runs;
    // - the wave's least and greatest depth ratio: `v_min_f32` / `v_max_f32` rows,
    //   `v_permlanex16_b32`, `v_readlane_b32` at lanes 32 and 0 (0x15a74-0x15b1c; 0x11118 in
    //   20b78ee12ecdb57d), compared to pick one path for the wave;
    // - "some lane has it set": `s_bcnt1_i32_b64 .., vcc` and `s_cbranch_scc0` before the
    //   wave's first lane sets bit 14 of the tile's word (0x2949c-0x2957c; 0xf7a8 in
    //   ce79e9eba7ae0348).
    // A half-wave deciding these for its 32 lanes gives the two halves of a block different
    // filters. Not every lane reaches them (pixels off the target are masked at 0x164, lanes
    // outside a cascade inside its code), and the console waves of a group branch on them
    // each for itself, so the halves cannot meet at a group barrier either.
    (0xf133e35efed2a48a, Rule::LanePairs), // CS_ShadowRenderTiledCascadesAlphaCBPPPC
    (0x20b78ee12ecdb57d, Rule::LanePairs), // CS_ShadowRenderTiledCascadesCBPPPC
    (0xce79e9eba7ae0348, Rule::LanePairs), // CS_ShadowRenderTiledCascadesPPPC
    (0xfa0bd10a35bfef3c, Rule::LanePairs), // CS_ShadowRenderTiledMiscAlphaPPPC
    // The same family without the PPPC paths: CascadesAlphaCB (922e1d0ee1e19a85) and CascadesCB
    // (be6ce5d849d51127). Like the four above: 8 x 16 threads (two console waves), each lane
    // two pixels of the tile ([v1,v0] and [v20,v0] in 922e), no LDS, no `s_barrier`, the
    // waves' only shared store the first lane's tile word. Their wave-wide values are the same
    // kinds, at the first cascade's copy (922e; be6c):
    // - "every lane's three weights are 1.0": `v_cmp_eq_f32 .., 1.0` x 3 to
    //   `s_cselect_b32 s18, 0, 1` (0x1864-0x18c8), made a mask at 0x18e8 and branched on at
    //   0x1d58 (`s_cbranch_vccz`); be6c, like 20b78ee12ecdb57d, has none;
    // - "every lane holds the first lane's value": 0x3620-0x3634, the wide filter after it
    //   0x3638-0x3d60 (only the shadow factor; the colour comes after, 0x3ddc-0x3dec);
    //   0x2420-0x2434 and 0x2438-0x2b48;
    // - "some lane's sample is below 0": 0x59a0-0x59ac; 0x47f0-0x47fc;
    // - the wave's least and greatest depth ratio: 0xace8-0xad98 (`v_readlane_b32` at lanes 32
    //   and 0, 0xad28-0xad90); 0x8980-0x8a30. It decides whether the second pixel's filter
    //   (0xae9c-0x14ac8) runs;
    // - "some lane has it set" before the first lane sets bit 14 of the tile's word:
    //   0x14ae0-0x14b14, the store at 0x14bc0; 0x11540-0x11574, 0x11620.
    // Their other first-lane reads are of the tile's record (0x58-0x120 in both), of the
    // tile's flag loaded at the tile's scalar coordinates (0xae20-0xae84; 0x8ab8-0x8b1c) and
    // of values made of scalars (0x268, 0x670, 0x3d84; be6c 0x64c, 0x1380, 0x13a4, 0x1de0).
    (0x922e1d0ee1e19a85, Rule::LanePairs), // CS_ShadowRenderTiledCascadesAlphaCB
    (0xbe6ce5d849d51127, Rule::LanePairs), // CS_ShadowRenderTiledCascadesCB
    // CS_ProjDecalResolve_Vectorized (64 x 1 x 1: an 8 x 8 pixel tile). 0x398: s80 is the
    // number of lanes inside the target (`s_bcnt1_i32_b64` of EXEC after the bounds test).
    // Each round of the decal loop (0x1c30) takes the lowest decal of every lane's own mask
    // and asks whether the whole tile is on one decal: 0x1c3c-0x1c54 read the first lane's
    // decal number (`s_ff1_i32_b64`, `v_readlane_b32`), 0x1c5c-0x1c68 count the lanes that
    // hold the same, and 0x1c6c-0x1c78 make "all the same" (count == s80) and "not" into the
    // masks s[66:67] and s[70:71]. Every sample of the decal's textures goes by them
    // (`s_andn2_b64 vcc, exec, s[70:71]`, `s_cbranch_vccnz`): `image_sample` with the tile's
    // derivatives when the tile is on one decal, `image_sample_l` at the level
    // `v_cndmask_b32 .., 0, -1.0, s[66:67]` gives when it is not. Half a tile on one decal
    // is no tile on one decal.
    (0xc4183d3cbee28e8e, Rule::ConsoleBranches),
    // CS_ProjDecalResolve_Scalarized (64 x 1 x 1). The whole tile goes by its first lane's
    // records: 0x1a38-0x1a98 read v8, v11 and v9 (a loaded word and two bit fields of the
    // pixel's own) at the first lane inside the target (`s_ff1_i32_b64` of EXEC,
    // `v_readlane_b32`), and the scalar loads that serve every lane are indexed with them
    // (table offsets 0x5c0 s63 and 0x5c s9); 0x3a0 counts the lanes inside the target
    // (s62) and each round of the decal loop (0x1c98) compares it with the count of lanes
    // still there (0x1ca8-0x1ccc) for the same two masks as the vectorized program. The
    // upper half-wave's first lane is lane 32, another pixel with other data.
    (0xe4a9f58e3acfcf7b, Rule::ConsoleBranches),
    // CS_GatherDensityAreaForReadBack (4 x 4 x 4). Each step of the march (0x5e8-0x13e4, left
    // when no lane is still marching: SCC of `s_andn2_b64 s[78:79]`) ORs the two words of
    // light bits the lanes loaded for their own cells over the wave (0xe20, 0x10d4: DPP ORs,
    // `v_permlanex16`, `v_readlane` 32 and 0) and walks the bits of the OR (0xe90, 0x1140):
    // every lane in EXEC adds every light of the walk to its sums (v17-v19), whether its own
    // word has that bit or not. A half-wave's OR leaves out the lights only the other half
    // has.
    (0x136986812880cead, Rule::ConsoleBranches),
    // CS_GenerateShaderBinOffsets (64 x 1 x 1). Thread t holds bin 64 g + t and its two
    // counts. 0x88, 0x100: their exclusive prefix sums over the 64 lanes (DPP row sums,
    // `v_permlanex16`, `v_readlane` 31 into lanes 32-63). 0x190-0x3cc: lane 63 alone
    // (`v_cmpx_eq_u32 exec, 63` of the lane number) adds the wave's totals, its prefix plus
    // its count, to two counters (`buffer_atomic_add`, 0x224 and 0x33c); 0x3d4 and 0x3f4 give
    // what the counters held to every lane (`v_readlane_b32 .., 63`), and a bin's offset is
    // that plus its prefix. A lower half-wave has no lane 63, and an upper one's prefixes and
    // totals leave out the lower half's counts.
    (0x8dd8d739047fe557, Rule::ConsoleBranches),
    // CS_GatherDiffusion (4 x 4 x 4, one voxel a lane). As the density program: 0xc5c ORs the
    // lanes' word masks over the wave and 0xcf8, once per word (0xce8-0xfb0), their light
    // bits; the walk at 0xd70 adds each light of the OR to the sums (v14, v18) of every lane
    // in EXEC.
    (0xce2378e5e8711aad, Rule::ConsoleBranches),
    // ptfx_CS_lightAtlas_Sprite (64 x 1 x 1). Wave-wide values: the minimum and maximum of the
    // lanes' z-bin bounds (0x36a0, 0x36f8: `WaveActiveMin` / `Max` expanded, into s62 and s10)
    // give the words of the light mask to walk (0x3754-0x3764) and, per word, the bits inside
    // the bounds (0x3938-0x3964); the OR of the lanes' mask words (0x38dc) ANDed with those
    // bits is walked bit by bit (0x3978-0x6124), each lane working at its own bits
    // (0x3990-0x3998). The minimum, maximum and OR are used as data, so each must be the
    // console wave's: both host waves give theirs where every thread stands (the skips at
    // 0x1cc, 0x24c, 0x33c, 0x13b4, 0x352c, 0x377c and the branches at 0x3970 and 0x612c taken
    // by the console wave). The skip at 0x377c is kept: the word loop 0x3898-0x612c is left
    // only by `v_cmp_eq_u32 vcc, s65, v66; s_cbranch_vccz 0x3898` (0x6128), which needs a lane
    // in EXEC. The other first-lane reads are of values made of scalars (light records read
    // with `s_buffer_load`, squared, normalised and converted in VGPRs: 0x35b8, 0x3824-0x3854,
    // 0x38a0, 0x3960, 0x3980, 0x3ab0-0x3b00, 0x401c, 0x414c, 0x4168).
    (0x2561_af95_77c4_7289, Rule::WaveWideMade),
    // CS_DeferredFallbacksAlpha_SkyProbe (8 x 8 x 1). Wave-wide values: the OR over the wave of
    // the lanes' probe-mask words (0x1ff0 and 0x2d38: `WaveActiveBitOr` expanded, over the word
    // loop s59 = 0, 1), whose set bits the wave walks (0x2068-0x2324, 0x2db0-0x3054) with every
    // lane in EXEC blending each probe whether or not its own word has the bit. A lane's
    // result depends on the words of all 64 lanes of its tile: the two host waves OR their
    // halves' words where every thread stands. The other first-lane reads in the loops are of
    // values made of scalars (0x205c, 0x2078, 0x2114, 0x2154, 0x226c and the second copy's).
    (0xb795_3a05_b189_dfc1, Rule::WaveWideMade),
    // CS_ClusterLightsWorldSpace (4 x 4 x 4). The wave is used as 64 workers: lane n tests
    // light base + n against the bounds of the group's 4 x 4 x 4 block, built from the first
    // lane's position (0x181c-0x1824, 0x237c-0x2384); the lanes' answers are read as one
    // 64-bit number (0x1a34, 0x2594: s26 the lower 32 lanes', s27 the upper 32 lanes'), and
    // every lane then tests each light that number names against its own cluster. A host wave
    // on its own would see only the 32 lights its own lanes tested: both halves give their 32
    // bits where every thread stands, and the first lane's position comes from the half that
    // holds it. The block's extents (0x100, 0x258, 0x3a8, 0x18a8, 0x2408) and each light's
    // record (0x1af8-0x1f70, 0x2658-0x2ad0) are made of scalars.
    (0xd3e5_b737_ea7c_c150, Rule::WaveWideMade),
    // CS_IrradianceCache_Shade (64 x 1 x 1: one console wave per group, one lane per texel of
    // a probe's 8 x 8 map). Offsets are this program's.
    // - Volume loops (wave OR at 0xa668, 0xb410, 0xded8, 0xec08, 0x11b80, 0x12880; each inside
    //   a loop over two z layers, `s_cmp_eq_u32 s60, 2` at 0xa994): the OR over the wave of the
    //   lanes' cell masks (`image_load` per lane at 0xa658; `s_or_saveexec_b64 s12, -1`, DPP
    //   `v_or_b32` rows, `v_permlanex16_b32`, `v_readlane_b32 ... 32` and `... 0`, 0xa668-0xa6b4),
    //   whose bits the wave then walks (`v_readfirstlane_b32 s44, v70` 0xa6f0, `s_ff1_i32_b32`
    //   0xa6f4, `s_xor_b32 s12, s20, s44` 0xa8d0, until one bit is left, 0xa980-0xa98c) with
    //   EVERY lane in EXEC weighing every volume found: there is no test of the lane's own bit,
    //   so a lane's result depends on the other lanes' cells. The OR is taken where only the
    //   lanes inside the volume grid run: `s_cbranch_execz` at 0x868, 0xa4c, 0xa5b0, 0xa5dc
    //   (and the branches at 0xc1c, 0x1bbc, 0x9c00, 0x9db0 between them).
    // - Light loops (wave OR at 0x71f8, 0xc398, 0xfb64; eight rounds, `s_cmp_eq_u32 s83, 8` at
    //   0x92e4): each lane works only at its own bits (`v_and_b32 v66, s77, v65`,
    //   `v_cmpx_ne_u32` 0x728c-0x7290), but they stand inside the regions above.
    // On the console the wave stands at each OR as long as one lane is in it, so the OR has the
    // whole wave's bits. Here the 42 branches around these places (0x868 ... 0x147ac) are
    // taken by the whole console wave: both host waves vote, walk the region together (lanes
    // outside EXEC under their guard, as on the console), and exchange the OR and the loop's
    // first-lane reads. Every loop with an exchange in it is bounded by
    // its code, whatever the data: 2 or 8 rounds outside, and inside, a walk over the bits of a
    // 32-bit OR that stops when one bit is left (33 rounds at most, even for a zero). No lane
    // ends before the last exchange (the program's only ends are at 0x14df0 and 0x14e60, after
    // the last meeting at 0x14de8).
    (0xa53a_7977_fe76_2268, Rule::WaveWide),
    // CS_IrradianceCache_ShadeSecondary: the same code at other offsets (volume ORs at 0x8c20,
    // 0x99b0, 0xc478, 0xd1a8, 0xffd8, 0x10cd8; light ORs at 0x5a34, 0xa94c, 0xe0f0; loops
    // bounded as in Shade: `s_cmp_eq_u32 ..., 2` and `..., 8`, bit walks of 32-bit ORs), 41
    // branches taken by the wave. Its only end is at 0x13164.
    (0xbe14_e72d_8636_2031, Rule::WaveWide),
    // CS_Tiling_Generate_Opaque (64 x 1 x 1: one 8 x 8 half-resolution tile per console wave).
    // Wave-wide values:
    // - The class loop (0x1e0-0x4cc) over up to four gather4 samples (0x1c4): a lane whose
    //   class & 12 is 4 writes LDS[0] (0x488) and every other lane still in the loop reads it
    //   (0x49c), so the tile stops at the first round in which any of its lanes found that
    //   class. The wave leaves when no lane is still in the loop (0x4b8-0x4bc: SCC of
    //   `s_andn2_b64 s[4:5], s[4:5], exec`) or after four rounds (0x4c4-0x4cc). LDS[0] needs
    //   both host waves at the barriers around 0x488 and 0x49c in every round, and a host wave
    //   leaving on its own lanes alone (none of its 32 left in the loop) would stand at the
    //   barriers after the loop while the other is still at those, and the two would come to
    //   the exchanges after it (0x4f8 on, the tile's appends) having passed different numbers.
    // - The branches around the loop and LDS[1] (set at 0x198, read at 0x4dc): "some lane of
    //   the tile in bounds" (0x98) and "some lane gathered a value that is not 0 and has bit 2
    //   clear" (0xe4-0x184). A half-wave with none would skip the barriers the other half
    //   stands at.
    // The tile's appends (0x530-0x680 at table+0x80, 0x73c-0x7fc at table+0x140 by LDS[0],
    // read at 0x758) are made by lane 0 alone (EXEC at 0x4f4: VCC of 0x28, lane 0, with LDS[1]
    // set), with counts of 1, 2, 4, 8, 1 and 4, their returns given to the wave by
    // `v_readfirstlane_b32`. ConsoleBranches and not WaveWide: only with its rules is the
    // loop's last block (0x470-0x4bc) taken as reached by the lanes still in the loop after the
    // first round, so that the exit at 0x4bc becomes one the wave takes. The only loop is
    // bounded by its code, whatever the data: four rounds (s8 from 0 at 0x194, `s_cmp_gt_i32
    // s8, 3` at 0x4c8). The program's only end is at 0x960, after the last exchange.
    (0x2cc4_c197_ee29_e291, Rule::ConsoleBranches),
    // TV_Tiled_LocalLights (8 x 8 x 1: one console wave, one 8 x 8-pixel tile). Wave-wide
    // values: the tile's sums over all 64 lanes (0x580-0x700 and 0x4c80-0x4d14: DPP rows of
    // `v_add_f32`, `v_permlanex16_b32`, `v_readlane_b32` of lanes 32 and 0). The skip at
    // 0x4d24 is kept: EXEC there is s[74:75] (0x520-0x558), the lane whose x and y are the bytes
    // of the tile's max word LDS[0], so at most one lane. A wave without it skips 0x4d28-0x4e2c
    // as the console's does; otherwise that lane alone runs it, and the `v_readfirstlane_b32` at
    // 0x4d94 / 0x4d98 reads it. In the forms that leave skips out, a wave with no lane walked
    // the loop 0x4dd8-0x4e2c, whose exit test at 0x4e04 lies behind the `s_cbranch_execz` at
    // 0x4de4, to the iteration limit and left the program before its stores at 0x5774-0x578c.
    // A wave with no lane at the skip at 0x2ea4 would go round the light loop 0x2f50-0x48c4 the
    // same way: its only exit, `s_cbranch_vccz` at 0x48c4, needs a lane in EXEC.
    (0x6f22_5b64_1c5b_0708, Rule::WaveWide),
    // TV_GenerateTiles (8 x 8 x 1: one lane per water tile). Its wave-wide values are the two
    // reservations of its tile lists alone: 0x6a8-0x700 (tiles with no local light, the count at
    // byte 0 of the record buffer) and 0x70c-0x76c (the others, the count at byte 32): the first
    // lane of the list's lanes adds their number (`s_bcnt1_i32_b64`, `buffer_atomic_add`), every
    // lane takes that base (`v_readfirstlane_b32`) plus its own place among them (`v_mbcnt`), and
    // stores its tile there (0x794). The first-lane read at 0x1a0 is of a value made of scalars.
    // Its first form, with the lane masks and the base exchanged between the two host waves
    // behind the per-lane cluster loop 0x288-0x694, lost tiles on native Windows D3D12:
    // the transmission target was black in blocks of 8 x 4 tiles on
    // this program's group grid, one host wave's tiles of one list, differing from frame to
    // frame. Under vkd3d-proton the same form lost none.
    (0x1aa2_47ed_3653_b616, Rule::LocalWaves),
]
