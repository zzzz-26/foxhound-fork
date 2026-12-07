// The entries of `by_hash::TABLE`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // CS_AlphTransmissionPrefilterMip: a mip chain reduced within the wave. Each lane's quad
    // result goes up through `ds_swizzle` with xor 4, 8 and 16 (0x6d4-0x748, 0x884-0x8a8) under
    // EXEC = the lanes inside the image (0xe8). One of the registers swizzled, v0 at 0x748,
    // holds the thread index in a lane outside the image (no instruction after 0xe8 writes
    // there), which is not 0: a block at the image's edge would take that number for its
    // neighbour's maximum where the console takes 0. (The other swizzled registers are first
    // written after 0xe8 and read 0 in such a lane either way.)
    (
        0xcdbe_f7a4_c5a6_bfb2,
        "2da4beb386509b77 CS_AlphTransmissionPrefilterMip",
        Rules {
            swizzle_exec: true,
            unread: &[],
        },
    ),
    // CS_RaytracingResolve_ae7b7f3c_Wrapped and CS_RaytracingResolve_b1139868_Wrapped: the layers
    // of a surface's material, each as the console compiler laid out
    //     valid = false;
    //     if (index >= 0) { record = layer[index]; valid = (record.a | record.b) != 0; }
    //     if (valid) { ... }
    // with `valid` in a VGPR (offsets of 0ae69044bfd15035; each entry lists its own). The block that
    // holds the layer's index (`v_readfirstlane_b32 s60, v47` 0x42a4) sets the flag to 0
    // (`v_mov_b32 v47, 0` 0x42a8) and leaves past the record's loads when the index is negative
    // (`s_cmp_lt_i32 s60, 0`, `s_cbranch_scc1` 0x42b0), into the join that tests the flag
    // (`v_cmp_eq_u32 vcc, -1, v47`, `s_andn2_b32 vcc, exec, vcc`, `s_cbranch_vccnz` 0x4318-0x4324;
    // in the first layer of the other programs `s_xor_b32 .., vcc, -1`, `s_or_b32` with the test of
    // the record's first dword, `s_and_b32 vcc, exec, ..`). Every lane that comes over that edge
    // holds 0 in the flag, so the branch takes it past the layer's code (0x5754). The registers the
    // record's loads would have written (`s_buffer_load_dwordx4 s[0:3]` 0x42d4, `.._dword s7`,
    // `.._dwordx8 s[12:19]`) hold on that edge what another path left: dwords of the buffer
    // descriptor of the layers' index table (`s_load_dwordx4 s[0:3], s[4:5], 0x960` 0x4280), a lane
    // mask (s7: `s_xor_b32` 0x37bc; s6 or s9 in the second layer of 4e69dc8770bf27fc,
    // a73284b60aa303ed, 52ab310c43b9f99c: the masks of the first layer's own test). The layer's
    // code reads them (`s_cmp_eq_u32 s1, 0` 0x5354 is reached only from the flag's -1), and from
    // the branch's target no path reads them before it writes them (walked over every path of the
    // code, with the next layer's flag 0 again where its index is negative). The lowering's own
    // walk (`Lower::live_edges`) takes the join's value for read in the layer's code, behind the
    // flag's test, which it cannot decide on that edge; before it, the value on such an edge became
    // 0, read by no lane either. Each entry names the edges where a value without a host form comes
    // in, with the branch's target.
    (
        0x1009_d116_6a92_7375,
        "0ae69044bfd15035 CS_RaytracingResolve_ae7b7f3c_Wrapped",
        Rules {
            swizzle_exec: false,
            unread: &[
                // to 0x5754
                Unread {
                    join: 0x4318,
                    from: 0x4314,
                    regs: &[Reg::S(1), Reg::S(7)],
                },
            ],
        },
    ),
    // (the same layer code 8 bytes on)
    (
        0x49d4_2693_dffe_5a15,
        "be85f65a58656cec CS_RaytracingResolve_ae7b7f3c_Wrapped",
        Rules {
            swizzle_exec: false,
            unread: &[
                // to 0x575c
                Unread {
                    join: 0x4320,
                    from: 0x431c,
                    regs: &[Reg::S(1), Reg::S(7)],
                },
            ],
        },
    ),
    // (the same layers at other offsets: the first test with the record's first dword, the
    // second as above)
    (
        0xc025_2be5_3697_3bb0,
        "4e69dc8770bf27fc CS_RaytracingResolve_ae7b7f3c_Wrapped",
        Rules {
            swizzle_exec: false,
            unread: &[
                // to 0x4ad4
                Unread {
                    join: 0x4020,
                    from: 0x3fb0,
                    regs: &[Reg::S(1)],
                },
                // to 0x4bf0
                Unread {
                    join: 0x4b98,
                    from: 0x4b18,
                    regs: &[Reg::S(1), Reg::S(6)],
                },
            ],
        },
    ),
    (
        0x3e83_7834_7ebf_d6ef,
        "a73284b60aa303ed CS_RaytracingResolve_ae7b7f3c_Wrapped",
        Rules {
            swizzle_exec: false,
            unread: &[
                // to 0x4c4c
                Unread {
                    join: 0x4198,
                    from: 0x4128,
                    regs: &[Reg::S(1)],
                },
                // to 0x4d68
                Unread {
                    join: 0x4d10,
                    from: 0x4c90,
                    regs: &[Reg::S(1), Reg::S(6)],
                },
            ],
        },
    ),
    (
        0x2888_ef21_2561_3a27,
        "f018c205b5199d39 CS_RaytracingResolve_ae7b7f3c_Wrapped",
        Rules {
            swizzle_exec: false,
            unread: &[
                // to 0x4c1c
                Unread {
                    join: 0x4168,
                    from: 0x40f8,
                    regs: &[Reg::S(1)],
                },
                // to 0x4d30
                Unread {
                    join: 0x4cd8,
                    from: 0x4c60,
                    regs: &[Reg::S(1)],
                },
            ],
        },
    ),
    (
        0xf2e4_d715_aed9_aaa5,
        "203f78efece5bbdf CS_RaytracingResolve_b1139868_Wrapped",
        Rules {
            swizzle_exec: false,
            unread: &[
                // to 0x4694
                Unread {
                    join: 0x3be0,
                    from: 0x3b70,
                    regs: &[Reg::S(1)],
                },
                // to 0x47b0
                Unread {
                    join: 0x4758,
                    from: 0x4754,
                    regs: &[Reg::S(1)],
                },
            ],
        },
    ),
    (
        0x3c89_2f75_2a0e_c7b1,
        "52ab310c43b9f99c CS_RaytracingResolve_b1139868_Wrapped",
        Rules {
            swizzle_exec: false,
            unread: &[
                // to 0x47d4
                Unread {
                    join: 0x3d20,
                    from: 0x3cb0,
                    regs: &[Reg::S(1)],
                },
                // to 0x48e8
                Unread {
                    join: 0x4890,
                    from: 0x4818,
                    regs: &[Reg::S(1), Reg::S(9)],
                },
            ],
        },
    ),
    (
        0xa9b1_6f07_d49b_0865,
        "a1266cc7391ae0d6 CS_RaytracingResolve_b1139868_Wrapped",
        Rules {
            swizzle_exec: false,
            unread: &[
                // to 0x47e4
                Unread {
                    join: 0x3d30,
                    from: 0x3cc0,
                    regs: &[Reg::S(1)],
                },
                // to 0x4900
                Unread {
                    join: 0x48a8,
                    from: 0x48a4,
                    regs: &[Reg::S(1)],
                },
            ],
        },
    ),
    // (the layer test without the index: `s_andn2_b32 vcc, exec, s47` 0x271c skips the record's
    // loads with the flag v21 at 0; s12 holds a dword of a texture descriptor loaded at 0x25ec or
    // 0x2470 there, or a mask, and the layer reads it at 0x2870)
    (
        0x21f4_14fc_a24d_aada,
        "3d10c5ac254b9a3d CS_RaytracingResolve_b1139868_Wrapped",
        Rules {
            swizzle_exec: false,
            unread: &[
                // to 0x2d14
                Unread {
                    join: 0x2780,
                    from: 0x277c,
                    regs: &[Reg::S(12)],
                },
            ],
        },
    ),
    // CS_PrescalarizeLightLoop: per pixel a bit mask per depth bin, an array of 12 dwords in
    // v3..v14, filled in the loop 0x2c8-0x484 over the bins v28 = v21 .. v19, both clamped to 0 ..
    // 11 (`v_med3_u32 .., 0, 11` 0x234, 0x23c), through `v_movrels_b32 v31, v3` (0x434) and
    // `v_movreld_b32 v3, v29` (0x464) with M0 = v28 (a waterfall over the lanes' values,
    // 0x420-0x43c, 0x450-0x46c). The block before the loops (0xe4) clears the array with a copy of
    // 16 registers, `v_mov_b32` v3..v18 from s0..s15 (0x1ac-0x1f8), of which s0..s11 are 0:
    // v15..v18 take s12..s15, the first four dwords of the UAV descriptor loaded at 0xa0 (address
    // and format). The translation names every VGPR from v3 up as the moves' operands, M0 being a
    // number it does not bound, so those dwords reach the moves' reads through the outer loop's
    // join (0x280). The console's M0 is at most 11: the moves read and write v3..v14 only, and
    // v15..v18 are next written at 0x4b4-0x4cc, before anything reads them. (The value at that edge
    // was 0 before the lowering looked at edges, and no lane read it.)
    (
        0x7dbc_0571_bb32_c1b7,
        "11eeb27c2d15980d CS_PrescalarizeLightLoop_68be7063_Wrapped",
        Rules {
            swizzle_exec: false,
            unread: &[Unread {
                join: 0x280,
                from: 0xe4,
                regs: &[Reg::V(15), Reg::V(16), Reg::V(17), Reg::V(18)],
            }],
        },
    ),
]
