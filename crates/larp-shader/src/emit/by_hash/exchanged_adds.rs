// The entries of `by_hash::EXCHANGED_ADDS`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // CS_BeginUpdate, the first step of the particle update. Its last block, which every
    // thread below the count in its constants runs, reads a count per thread, negates it at
    // 0x6a8 (v_sub_nc_u32 v1, 0, v1) and adds it at 0x6ac to LDS dword 0 (ds_add_rtn_u32 v1,
    // v3, v1; v3 is 0), which thread 0 wrote at 0x650 with what there is to give: each thread
    // takes its count off what is left and stores min(what was left, its count), not below
    // 0. It is the program's only LDS atomic.
    //
    // The translation with that add as an `atomicrmw add` passes Microsoft's validator, and
    // NVIDIA's D3D12 driver on native Windows refuses its compute pipeline (0x8007000E). In
    // the translation's own code, changed one place at a time and given to the driver: refused
    // with the operand a negation in any spelling (0 - x, x * -1, ~x + 1) and as an atomic
    // subtract of x; made with x, x + 5, 7 - x or a constant as the operand, and with the
    // compare-exchange loop. No other program of the 2,729 compute programs that translate
    // gives an LDS atomic add a negated operand.
    0x7f61_193d_2c0e_5f22,
]
