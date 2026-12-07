// The entries of `by_hash::COUNTED_VIEWS`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // ShallowWaterSim CS_MinTimestepReduce: before anything it loads the view at table +0 (its
    // used-resource entry: SRV, stride 16, 4 dwords) into s[0:3] (0x28), compares dword 2 with 0
    // (0x34) and ends the program when they are equal (0x38); no other instruction reads that
    // view. The rest takes the minimum of four texels a thread of the image at table +0x20 over
    // the 16 x 16 group through LDS and stores it to one texel of the image at table +0x40.
    0xceb5_eb68_cd99_cb07,
]
