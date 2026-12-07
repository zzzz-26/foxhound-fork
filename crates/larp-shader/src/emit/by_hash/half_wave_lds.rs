// The entries of `by_hash::HALF_WAVE_LDS`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // CS_IrradianceCache_IntegrateIrradianceSH: the 64 lanes' SH terms are summed through LDS
    // without a barrier. Every lane writes its terms at 0x1114-0x1144 to four arrays indexed by the
    // lane (byte offsets 8n, 0x200 + 16n, 0x600 + 16n, 0xa00 + 16n: v47, v55, v9, v11). Then five
    // rounds, each one block entered by the lanes below K (`v_cmpx_gt_u32 vcc, K, v0` and
    // `s_cbranch_execz`: K = 32, 16, 8, 4, 2 with the branches at 0x1158, 0x157c, 0x19b8, 0x1df4,
    // 0x2230), and lane 0 last (`v_cmp_eq_u32 s0, 0, v0` 0x2664, reads only, 0x26f8-0x2760): lane n
    // reads its own slots and lane n + K's (`v_add_nc_u32 v12, 16, v0` 0x1580 and the addresses
    // made of it) and writes its own. Every lane of a round is below 32: one host wave. A round
    // needs no order between its lanes (lane n writes only slot n, which no other lane of the round
    // reads: they read slots m and m + K >= K), and the halves meet between rounds, so each round
    // reads what the round before wrote.
    0x0a5d_4f90_47b3_dce4,
]
