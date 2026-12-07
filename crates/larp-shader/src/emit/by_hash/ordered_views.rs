// The entries of `by_hash::ORDERED_VIEWS`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // PS_PedTexturedCutOutTint_Zero, ten builds: the console's rasterizer-ordered views
    // (primitive-ordered pixel shading; the entries of `by_hash::CODE` for the same ten say
    // how the program enters its ordered section, and that their replacement leaves it
    // unordered). The section loads three image descriptors from the table, at 0x1e60,
    // 0x1e00 and 0x1de0 (into s[12:19], s[28:35], s[20:27]; 0x2de0-0x2df8 in the builds of
    // 12,544 bytes of code, 0x3038-0x3050 in those of 13,120), reads each at the pixel
    // (image_load glc dlc), and on two ways stores to them (three image_stores, or two)
    // before MSG_ORDERED_PS_DONE. No other instruction loads those three table offsets, and
    // these loads and stores are the program's only accesses that write or read glc: every
    // other image the program reads is translated as a read-only view. So the program's UAVs
    // are those three views, and each is declared rasterizer ordered: the host then orders
    // overlapping fragments' accesses to them in primitive order, as the console's wait does.
    0x8c5a_e9ea_0f21_58eb,
    0xa766_19e2_dcb4_5652,
    0xaafc_f40b_30b9_df18,
    0xc1da_cd75_698a_5db8,
    0xc94f_f217_93ff_d81e,
    0xf029_6ce9_fbe4_81cb,
    0x09ce_e52e_3ebb_df51,
    0x1b1b_ee1a_b00a_82b5,
    0x5ac9_e776_9a54_e90c,
    0xbb3f_113d_13bd_2788,
]
