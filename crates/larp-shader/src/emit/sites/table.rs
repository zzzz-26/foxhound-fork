// The entries of `sites::TABLE`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // IrradianceCache_ShadowTrace_WithFar (wave32, 64-bit node test). Per thread a shadow
    // ray from the probe's position towards the light (direction the negated constant
    // vector at +0x110 of the constant buffer, t max the constant at +0x44): a near query,
    // then, when it missed and the far distance is past the near one, a far query against
    // the second structure from the moved origin with what is left of t max. Each walk
    // keeps the committed triangle's node pointer in v7 (0 before the walk) and leaves at
    // the first commit; the code after it reads only whether v7 is 0.
    Entry {
        hash: 0xf607_780a_a8e5_02d0,
        sites: &[
            // Near: structure view at table +0x80 (s[20:23], loaded at 0x5c); the root pointer
            // loaded at 0x384 from header +48. The loop is entered at 0x438 (from 0x428);
            // 0x430, which puts EXEC back, is reached only by its back edge from 0xb34; the
            // walk leaves to 0xb38. Instance mask: the instance's bit 30 of +48 (0x7d0), mask
            // bit 6. The cull multiplier folded at 0x940 is 0: no culling. The triangle path
            // commits without an opaque test (force opaque) and a commit ends the lane's walk
            // (0x9f8, 0xb28: accept the first hit). A triangle is taken at 0 <= t < t max
            // (0x9d8, 0x9f0): t min 0.
            Site {
                entry: 0x438,
                exit: 0xb38,
                test: 0x688,
                bottom: None,
                ray: [14, 16, 47, 17, 19, 21, 5],
                view: 0x5c,
                roots: &[0x384],
                flags: FORCE_OPAQUE | ACCEPT_FIRST_HIT_AND_END_SEARCH,
                mask: 0x40,
                tmin: Tmin::Const(0.0),
                outputs: &[(7, Meaning::Hit)],
                loads: &[],
                body: None,
                pair: None,
            },
            // Far: structure view at table +0x60 (s[0:3], loaded at 0xb58); the root pointer
            // loaded at 0xbc4. Entered at 0xc30 (from 0xc24); 0xc28 only by the back edge
            // from 0x133c; leaves to 0x1340. Mask bit 6 (0xfc8). The cull multiplier at
            // 0x1148 is -1: with the instance's flags (no cull disable, clockwise front) a
            // positive denominator, a front face, is rejected: cull front faces. Force opaque,
            // first hit and t min 0 as the near walk.
            Site {
                entry: 0xc30,
                exit: 0x1340,
                test: 0xe80,
                bottom: None,
                ray: [46, 14, 15, 9, 17, 18, 13],
                view: 0xb58,
                roots: &[0xbc4],
                flags: FORCE_OPAQUE | ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_FRONT_FACING_TRIANGLES,
                mask: 0x40,
                tmin: Tmin::Const(0.0),
                outputs: &[(7, Meaning::Hit)],
                loads: &[],
                body: None,
                pair: None,
            },
        ],
    },
    // CS_RaytraceShadows_Mixed (wave32, 64-bit node test). Per thread a shadow ray from the
    // pixel's position, moved along its normal by a distance h the pixel's record holds,
    // towards the light (direction the negated constant vector at +0x110 of the constant
    // buffer at table +0, the same in every lane; t max a root constant; t min a hundredth
    // of h, in v7, which no walk writes). By a uniform root constant either the first
    // structure's query, then the second structure's for the lanes it missed that the
    // shadow test before it does not settle; or the second structure's query alone. Each
    // walk keeps the committed triangle's node pointer (0 before the walk), leaves at the
    // first commit, and the code after it reads the pointer only to form 0 for none, 1 for
    // a triangle and 2 for another node type (its bit 2) and to test that against 0. The
    // node tests' descriptors are constants made in the walk; the nodes' addresses are the
    // view's base address shifted plus the node pointer.
    Entry {
        hash: 0x0873_f80d_d84a_3c5c,
        sites: &[
            // First structure: view at table +0x80 (s[0:3], loaded at 0x62c); the root
            // pointer loaded at 0x6b0 from header +48. Entered at 0x6e0 (from 0x6d4); 0x6d8,
            // which puts EXEC back, only by the back edge from 0xddc; leaves to 0xde0, which
            // puts back the EXEC saved before the walk. Ray as the node test at 0x930 names
            // it, copied from the prologue's before E. Instance mask: bit 31 of the
            // instance's +48 (0xa78), mask bit 7. The cull multiplier at 0xbe8 is 0: no
            // culling. No opaque test on the triangle path (force opaque); a commit ends the
            // lane's walk (0xca0: accept the first hit). A triangle is taken at
            // v7 <= t (0xc80) and t < t max. The committed pointer is v15.
            Site {
                entry: 0x6e0,
                exit: 0xde0,
                test: 0x930,
                bottom: None,
                ray: [18, 21, 23, 26, 19, 22, 24],
                view: 0x62c,
                roots: &[0x6b0],
                flags: FORCE_OPAQUE | ACCEPT_FIRST_HIT_AND_END_SEARCH,
                mask: 0x80,
                tmin: Tmin::Reg { reg: 7, test: 0xc80 },
                outputs: &[(15, Meaning::Hit)],
                loads: &[],
                body: None,
                pair: None,
            },
            // Second structure, alone: view at table +0x20 (s[4:7], loaded at 0x5dc); the
            // root pointer loaded at 0xec0. Entered at 0xf30 (from 0xf24); 0xf28 only by the
            // back edge from 0x162c; leaves to 0x1630, which puts EXEC back. Node test at
            // 0x1180. Mask: bit 30 (0x12c8), mask bit 6. The cull multiplier at 0x1438 is 1:
            // a negative denominator, a back face, is rejected: cull back faces. Force opaque,
            // first hit as the first walk; t min v7 (0x14d0). The committed pointer is v14.
            Site {
                entry: 0xf30,
                exit: 0x1630,
                test: 0x1180,
                bottom: None,
                ray: [8, 18, 20, 12, 44, 19, 25],
                view: 0x5dc,
                roots: &[0xec0],
                flags: FORCE_OPAQUE | ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
                mask: 0x40,
                tmin: Tmin::Reg { reg: 7, test: 0x14d0 },
                outputs: &[(14, Meaning::Hit)],
                loads: &[],
                body: None,
                pair: None,
            },
            // Second structure after the first: the same view load as the site before; the
            // root pointer loaded at 0xe30. Entered at 0x1660 (from 0xe8c); 0x1658 only by
            // the back edge from 0x1d6c; leaves to 0x1d70, which puts EXEC back. Node test at
            // 0x18b0. Mask bit 30 (0x19f8); cull multiplier 1 (0x1b78): cull back faces; t min
            // v7 (0x1c10). The committed pointer is v14. This walk writes registers the first
            // one writes, among them v15; the lanes that hit at the first site skip this one
            // and read the first site's v15 after it.
            Site {
                entry: 0x1660,
                exit: 0x1d70,
                test: 0x18b0,
                bottom: None,
                ray: [8, 21, 22, 23, 24, 25, 44],
                view: 0x5dc,
                roots: &[0xe30],
                flags: FORCE_OPAQUE | ACCEPT_FIRST_HIT_AND_END_SEARCH | CULL_BACK_FACING_TRIANGLES,
                mask: 0x40,
                tmin: Tmin::Reg { reg: 7, test: 0x1c10 },
                outputs: &[(14, Meaning::Hit)],
                loads: &[],
                body: None,
                pair: None,
            },
        ],
    },
    // LaserLightShadowRaytracing (wave32, 32-bit node tests: the top level walked by the
    // whole wave together, the bottom level per lane). Per thread a ray from a light's
    // origin along its normalised direction with t max from the light's record; the output
    // is t + 0.04 where a triangle was committed, else the largest float. Closest hit: a
    // commit keeps the triangle's node pointer and shortens t max to its t, and the walk
    // goes on.
    Entry {
        hash: 0x32ed_072b_9f84_5048,
        sites: &[
            // Structure view at table +0x20 (s[12:15], loaded at 0x74); the root pointer
            // loaded at 0xc4 from header +48 into a scalar (a root not above 0 skips the walk
            // as a miss, 0xec). Entered at 0x170, the loop head, by falling in from the
            // direction's setup (0x16c) and by back edges from inside the walk; leaves to
            // 0xcc8. The walk keeps EXEC as at E (each narrowing is put back before the walk
            // goes on or leaves). Top-level node test at 0x1c8 (descriptor base from the
            // view), bottom-level node test at 0x880. Instance mask: +48 against 0xd5000000
            // (0x3bc): 0xd5. The cull multiplier at 0x7f0 is 1: cull back faces. No opaque
            // test on the triangle path: force opaque. A triangle is taken at 0 <= t < t max
            // (0xaec, 0xaf8): t min 0; it sets v7 to its node pointer (0 before the walk) and
            // v4 to t. v14 counts iterations from 0 (0x180, 0x894); the code after X takes
            // a count past 0xfffe as a hit.
            Site {
                entry: 0x170,
                exit: 0xcc8,
                test: 0x1c8,
                bottom: Some(0x880),
                ray: [4, 1, 2, 3, 6, 9, 11],
                view: 0x74,
                roots: &[0xc4],
                flags: FORCE_OPAQUE | CULL_BACK_FACING_TRIANGLES,
                mask: 0xd5,
                tmin: Tmin::Const(0.0),
                outputs: &[(7, Meaning::Hit), (14, Meaning::Zero), (4, Meaning::CommittedTOrEntry)],
                loads: &[],
                body: None,
                pair: None,
            },
        ],
    },
    // CS_GatherAlphaVBuffer_WithFar (wave32, 64-bit node tests). Per thread a ray from a cell
    // of the view's grid along one of 16 directions, t max a constant (10000 when negative).
    // Lanes outside a sphere trace the first structure alone (site 1); the others trace the
    // second (site 2) and, where that commits nothing, the first again from where the ray
    // leaves the sphere with what is left of t max (site 3); then every lane traces the
    // second structure straight up (site 4). Four copies of one walk, each a closest-hit
    // search with a candidate body: for each candidate the body reads a record of a title
    // buffer at the instance's contribution plus the geometry index and decides by its flag
    // bits and the face whether to commit; it keeps the nearest t of some rejected classes
    // (some with the instance's ID or a record word) in registers of its own, which the code
    // after X reads. A commit sets the committed registers from the candidate's and shortens
    // t max; the walk goes on. The node tests' descriptors are constants made in the walk;
    // nodes are addressed from the view's base address shifted plus the node pointer. After
    // sites 1 to 3 the code reads the committed instance's contribution, its index, the
    // triangle's geometry and primitive (by the pointer's kind) through the committed
    // pointers, each a load whose address is the view's base plus the pointer's offset.
    Entry {
        hash: 0x36f0_4a4e_d0ad_1d9b,
        sites: &[
            // First structure, alone: view at table +0x20 (s[12:15], loaded at 0x260); the
            // root pointer loaded at 0x470. Entered at 0x518 (from 0x508); 0x510, which puts
            // EXEC back, only by the back edge from 0xeec; leaves to 0xef0, which puts back
            // the EXEC saved before the walk. Node test at 0x780. Instance mask: +48 against
            // 0x48000000 (0x8c4). The cull multiplier at 0xa38 is 0: no culling. The walk's
            // opacity bits are the constant 2 (0xa3c), so every triangle goes to the body:
            // force non-opaque. A triangle is taken at 0 <= t < t max (0xac4, 0xadc). The
            // body runs from 0xb4c to the select at 0xd7c, which commits where v53 is all
            // ones. Committed: triangle pointer v18 and instance pointer v15 (0 before the
            // walk), t max v11, hit kind v16, the barycentrics v6 and v5 (0 before the walk);
            // v39 is all ones when the iteration cap was reached. The candidate: t v37, hit
            // kind v48, triangle pointer v19, instance pointer v21. The body reads the
            // candidate instance's +52 and +60 and its triangle's +48, and for one class
            // the instance's +48; after X the code reads the committed instance's +52, +60
            // (three times) and +112 and the triangle's +48 (twice) and +52 or +56.
            Site {
                entry: 0x518,
                exit: 0xef0,
                test: 0x780,
                bottom: None,
                ray: [11, 25, 27, 30, 24, 26, 28],
                view: 0x260,
                roots: &[0x470],
                flags: FORCE_NON_OPAQUE,
                mask: 0x48,
                tmin: Tmin::Const(0.0),
                outputs: &[
                    (18, Meaning::Hit),
                    (15, Meaning::Instance),
                    (11, Meaning::CommittedTOrEntry),
                    (16, Meaning::HitKind),
                    (6, Meaning::BaryI),
                    (5, Meaning::BaryJ),
                    (39, Meaning::Zero),
                ],
                loads: &[
                    (0xf84, Field::Contribution),
                    (0xfb0, Field::Base),
                    (0xfe0, Field::Geometry),
                    (0x1028, Field::Base),
                    (0x1058, Field::Geometry),
                    (0x109c, Field::InstanceIndex),
                    (0x10cc, Field::Base),
                    (0x1114, Field::Primitive),
                ],
                body: Some(Body {
                    c: 0xb4c,
                    j: 0xd7c,
                    decision: 53,
                    commit: Commit::Eq(u32::MAX),
                    candidates: &[(37, Meaning::T), (48, Meaning::HitKind), (19, Meaning::Hit), (21, Meaning::Instance)],
                    loads: &[
                        (0xb84, Field::Contribution),
                        (0xbb0, Field::Base),
                        (0xbe0, Field::Geometry),
                        (0xce4, Field::InstanceId),
                    ],
                }),
                pair: None,
            },
            // Second structure: view at table +0x60 (s[28:31], loaded at 0x248); the root
            // pointer loaded at 0x1360. Entered at 0x1418 (from 0x1408); 0x1410 only by the
            // back edge from 0x1ee4; leaves to 0x1ee8, which puts EXEC back. Node test at
            // 0x1670. Mask 0x48 (0x17b4); no culling (0x1928); force non-opaque (0x192c). The
            // body runs from 0x1a3c to the select at 0x1d74 (v62 all ones commits).
            // Committed: triangle pointer v22, instance pointer v23, t max v28, hit kind v20,
            // barycentrics v6 and v5, iteration count v25. The candidate: t v45, hit kind v55,
            // triangle pointer v10, instance pointer v29. The body reads the candidate
            // instance's +52, +60 (twice) and +48 (twice), its triangle's +48 and +52 or +56.
            // With the next site a pair: its loads after X are those after both.
            Site {
                entry: 0x1418,
                exit: 0x1ee8,
                test: 0x1670,
                bottom: None,
                ray: [28, 33, 35, 37, 31, 34, 36],
                view: 0x248,
                roots: &[0x1360],
                flags: FORCE_NON_OPAQUE,
                mask: 0x48,
                tmin: Tmin::Const(0.0),
                outputs: &[
                    (22, Meaning::Hit),
                    (23, Meaning::Instance),
                    (28, Meaning::CommittedTOrEntry),
                    (20, Meaning::HitKind),
                    (6, Meaning::BaryI),
                    (5, Meaning::BaryJ),
                    (25, Meaning::Zero),
                ],
                loads: &[
                    (0x2aa0, Field::Contribution),
                    (0x2acc, Field::Base),
                    (0x2afc, Field::Geometry),
                    (0x2b44, Field::Base),
                    (0x2b74, Field::Geometry),
                    (0x2bc4, Field::InstanceIndex),
                    (0x2bf0, Field::Base),
                    (0x2c38, Field::Primitive),
                ],
                body: Some(Body {
                    c: 0x1a3c,
                    j: 0x1d74,
                    decision: 62,
                    commit: Commit::Eq(u32::MAX),
                    candidates: &[(45, Meaning::T), (55, Meaning::HitKind), (10, Meaning::Hit), (29, Meaning::Instance)],
                    loads: &[
                        (0x1a74, Field::Contribution),
                        (0x1aa0, Field::Base),
                        (0x1ad0, Field::Geometry),
                        (0x1bd4, Field::InstanceId),
                        (0x1c54, Field::Base),
                        (0x1ca0, Field::Primitive),
                        (0x1d0c, Field::InstanceId),
                    ],
                }),
                pair: Some(2),
            },
            // First structure again, on the lanes the second site committed nothing, from
            // where the ray leaves the sphere: the view load of site 1; the root pointer loaded
            // at 0x1fb0. Entered at 0x2020 (from 0x2014); 0x2018 only by the back edge from
            // 0x29dc; leaves to 0x29e0, which puts EXEC back. Node test at 0x2278. Mask 0x48
            // (0x23bc); no culling (0x2530); force non-opaque (0x2534). The body runs from
            // 0x2644 to the select at 0x286c (v57 all ones commits); it starts from the
            // registers the previous site's body kept. Committed as the previous site, t max
            // v27. The candidate: t v45, hit kind v55, triangle pointer v31, instance pointer
            // v32. The body reads the candidate instance's +52, +60 and +48 and its
            // triangle's +48.
            Site {
                entry: 0x2020,
                exit: 0x29e0,
                test: 0x2278,
                bottom: None,
                ray: [27, 37, 38, 39, 40, 41, 42],
                view: 0x260,
                roots: &[0x1fb0],
                flags: FORCE_NON_OPAQUE,
                mask: 0x48,
                tmin: Tmin::Const(0.0),
                outputs: &[
                    (22, Meaning::Hit),
                    (23, Meaning::Instance),
                    (27, Meaning::CommittedTOrEntry),
                    (20, Meaning::HitKind),
                    (6, Meaning::BaryI),
                    (5, Meaning::BaryJ),
                    (25, Meaning::Zero),
                ],
                loads: &[],
                body: Some(Body {
                    c: 0x2644,
                    j: 0x286c,
                    decision: 57,
                    commit: Commit::Eq(u32::MAX),
                    candidates: &[(45, Meaning::T), (55, Meaning::HitKind), (31, Meaning::Hit), (32, Meaning::Instance)],
                    loads: &[
                        (0x267c, Field::Contribution),
                        (0x26a8, Field::Base),
                        (0x26d8, Field::Geometry),
                        (0x281c, Field::InstanceId),
                    ],
                }),
                pair: Some(1),
            },
            // Second structure, straight up from the cell: the view load of site 2; the root
            // pointer loaded at 0x39cc. Entered at 0x3a58 (from 0x3a48); 0x3a50 only by the
            // back edge from 0x4344; leaves to 0x4348, which puts EXEC back. Node test at
            // 0x3cb8. Mask: +48 against 0x58000000 (0x3e04). The cull multiplier at 0x3f58 is
            // 1: cull back faces. The opacity bits are the instance's flags (0x3f50) and the
            // triangle's opaque bit decides with them (0x402c, 0x4038), as D3D12 does: no
            // opacity flag. The body runs from 0x4040 to the select at 0x41f4 (v48 all ones
            // commits). Committed: triangle pointer v23, t max v4. The candidate: t v37,
            // triangle pointer v7, instance pointer v12. The body reads the candidate
            // instance's +52, +60 and +48 and its triangle's +48; nothing after X reads
            // structure memory.
            Site {
                entry: 0x3a58,
                exit: 0x4348,
                test: 0x3cb8,
                bottom: None,
                ray: [4, 26, 27, 29, 13, 8, 28],
                view: 0x248,
                roots: &[0x39cc],
                flags: CULL_BACK_FACING_TRIANGLES,
                mask: 0x58,
                tmin: Tmin::Const(0.0),
                outputs: &[(23, Meaning::Hit), (4, Meaning::CommittedTOrEntry)],
                loads: &[],
                body: Some(Body {
                    c: 0x4040,
                    j: 0x41f4,
                    decision: 48,
                    commit: Commit::Eq(u32::MAX),
                    candidates: &[(37, Meaning::T), (7, Meaning::Hit), (12, Meaning::Instance)],
                    loads: &[
                        (0x4074, Field::Contribution),
                        (0x40a0, Field::Base),
                        (0x40d0, Field::Geometry),
                        (0x416c, Field::InstanceId),
                    ],
                }),
                pair: None,
            },
        ],
    },
    // CS_Primary_GatherVBuffer_WithFar (wave32, 64-bit node tests). A wave is one probe, a lane one
    // ray from the probe's position along one of the probe's directions. Eight copies of one walk
    // against three structure views (table +0x80, the near structure; +0x40, the far one; +0xc0),
    // each a closest-hit search whose opacity bits are the constant 2 (force non-opaque) with no
    // culling and t min 0. A first phase traces, by a uniform word of the probe and whether the
    // origin lies outside a sphere: the near structure alone (site 1), the far one alone (site 2), or
    // the near one (site 5) and then, where it committed nothing, the far one from where the ray
    // leaves the sphere with what is left of t max (site 8). A second phase, on the lanes the first
    // left with no hit and no back face, traces again from a moved origin: the far structure alone
    // (site 3), or the near one (site 4) and then the far one (site 6) as before. Last, some lanes
    // trace the third view (site 7). Sites 1 to 6 and 8 run a candidate body: it reads a record of a
    // title buffer at the candidate instance's contribution plus its geometry index and decides by
    // its flag bits and the face whether to commit; it keeps the nearest t of some rejected classes
    // (some with the instance's ID, or a word of the record index and primitive index) in registers
    // of its own, which the code after X reads. A commit sets the committed registers from the
    // candidate's and shortens t max; the walk goes on. After sites 1 to 6 and 8 the code reads
    // the committed instance's contribution and index and the triangle's geometry and primitive
    // (by the pointer's kind) through the committed pointers.
    Entry {
        hash: 0x3592_426e_3e91_42d8,
        sites: &[
            // Near structure, alone: view at table +0x80 (s[56:59], loaded at 0x34c); the root pointer
            // loaded at 0x8d8 from header +48. Entered at 0xe60 (from 0x97c); 0xe58, which puts EXEC back,
            // only by the back edge from 0x193c; leaves to 0x1940, which puts back the EXEC saved before
            // the walk. Node test at 0x10c8. Instance mask: +48 against 0x58000000 (0x120c). The cull
            // multiplier at 0x1380 is 0: no culling. The opacity bits are the constant 2 (0x1384), so
            // every triangle goes to the body: force non-opaque. A triangle is taken at 0 <= t < t max
            // (0x1414, 0x1424). The body runs from 0x1494 to the select at 0x17cc, which commits where
            // v60 is all ones. Committed: triangle pointer v22 and instance pointer v21 (0 before the
            // walk), t max v20, hit kind v12, the barycentrics v13 and v14; v44 is all ones when the
            // iteration cap was reached. The candidate: t v42, hit kind v53, triangle pointer v10,
            // instance pointer v27. The body reads the candidate instance's +52, +60 (twice) and +48
            // (twice), its triangle's +48 and +52 or +56; after X the code reads the committed
            // instance's +52, +60 (three times) and +112 and the triangle's +48 (twice) and +52 or +56.
            Site {
                entry: 0xe60,
                exit: 0x1940,
                test: 0x10c8,
                bottom: None,
                ray: [20, 30, 32, 35, 29, 31, 33],
                view: 0x34c,
                roots: &[0x8d8],
                flags: FORCE_NON_OPAQUE,
                mask: 0x58,
                tmin: Tmin::Const(0.0),
                outputs: &[
                    (22, Meaning::Hit),
                    (21, Meaning::Instance),
                    (20, Meaning::CommittedTOrEntry),
                    (12, Meaning::HitKind),
                    (13, Meaning::BaryI),
                    (14, Meaning::BaryJ),
                    (44, Meaning::Zero),
                ],
                loads: &[
                    (0x19ec, Field::Contribution),
                    (0x1a18, Field::Base),
                    (0x1a48, Field::Geometry),
                    (0x1a90, Field::Base),
                    (0x1ac0, Field::Geometry),
                    (0x1b08, Field::InstanceIndex),
                    (0x1b3c, Field::Base),
                    (0x1b80, Field::Primitive),
                ],
                body: Some(Body {
                    c: 0x1494,
                    j: 0x17cc,
                    decision: 60,
                    commit: Commit::Eq(u32::MAX),
                    candidates: &[
                        (42, Meaning::T),
                        (53, Meaning::HitKind),
                        (10, Meaning::Hit),
                        (27, Meaning::Instance),
                    ],
                    loads: &[
                        (0x14cc, Field::Contribution),
                        (0x14f8, Field::Base),
                        (0x1528, Field::Geometry),
                        (0x162c, Field::InstanceId),
                        (0x16ac, Field::Base),
                        (0x16f8, Field::Primitive),
                        (0x1764, Field::InstanceId),
                    ],
                }),
                pair: None,
            },
            // Far structure, alone: view at table +0x40 (s[24:27], loaded at 0x344); the root pointer
            // loaded at 0xb38. Entered at 0x1c18 (from 0xbd0); 0x1c10 only by the back edge from 0x25ec;
            // leaves to 0x25f0, which puts EXEC back. Node test at 0x1e80. Mask 0x58 (0x1fc4); no culling
            // (0x2138); force non-opaque (0x213c). The body runs from 0x224c to the select at 0x247c (v54
            // all ones commits). Committed: triangle pointer v11, instance pointer v16, t max v20, hit
            // kind v12, barycentrics v13 and v14, cap flag v40. The candidate: t v38, hit kind v49,
            // triangle pointer v19, instance pointer v22. The body reads the candidate instance's +52,
            // +60 and +48 and its triangle's +48; after X the loads are site 1's.
            Site {
                entry: 0x1c18,
                exit: 0x25f0,
                test: 0x1e80,
                bottom: None,
                ray: [20, 26, 28, 31, 25, 27, 29],
                view: 0x344,
                roots: &[0xb38],
                flags: FORCE_NON_OPAQUE,
                mask: 0x58,
                tmin: Tmin::Const(0.0),
                outputs: &[
                    (11, Meaning::Hit),
                    (16, Meaning::Instance),
                    (20, Meaning::CommittedTOrEntry),
                    (12, Meaning::HitKind),
                    (13, Meaning::BaryI),
                    (14, Meaning::BaryJ),
                    (40, Meaning::Zero),
                ],
                loads: &[
                    (0x2684, Field::Contribution),
                    (0x26b0, Field::Base),
                    (0x26e0, Field::Geometry),
                    (0x2728, Field::Base),
                    (0x2758, Field::Geometry),
                    (0x27a0, Field::InstanceIndex),
                    (0x27d0, Field::Base),
                    (0x2814, Field::Primitive),
                ],
                body: Some(Body {
                    c: 0x224c,
                    j: 0x247c,
                    decision: 54,
                    commit: Commit::Eq(u32::MAX),
                    candidates: &[
                        (38, Meaning::T),
                        (49, Meaning::HitKind),
                        (19, Meaning::Hit),
                        (22, Meaning::Instance),
                    ],
                    loads: &[
                        (0x2284, Field::Contribution),
                        (0x22b0, Field::Base),
                        (0x22e0, Field::Geometry),
                        (0x23e4, Field::InstanceId),
                    ],
                }),
                pair: None,
            },
            // Second phase, far structure alone: the view load of site 2; the root pointer loaded at
            // 0x2ab4. Entered at 0x2b48 (from 0x2b3c); 0x2b40 only by the back edge from 0x351c; leaves
            // to 0x3520, which puts EXEC back. Node test at 0x2db0. Mask 0x58 (0x2ef4); no culling
            // (0x3068); force non-opaque (0x306c). The body runs from 0x317c to the select at 0x33ac (v60
            // all ones commits). Committed: triangle pointer v20, instance pointer v21, t max v17, hit
            // kind v12, barycentrics v13 and v14 (entering with the values the first phase left, 0 on
            // its misses), cap flag v46. The candidate: t v44, hit kind v55, triangle pointer v23,
            // instance pointer v26. The body's loads are site 2's; after X the loads are site 1's.
            Site {
                entry: 0x2b48,
                exit: 0x3520,
                test: 0x2db0,
                bottom: None,
                ray: [17, 32, 34, 41, 31, 33, 35],
                view: 0x344,
                roots: &[0x2ab4],
                flags: FORCE_NON_OPAQUE,
                mask: 0x58,
                tmin: Tmin::Const(0.0),
                outputs: &[
                    (20, Meaning::Hit),
                    (21, Meaning::Instance),
                    (17, Meaning::CommittedTOrEntry),
                    (12, Meaning::HitKind),
                    (13, Meaning::BaryI),
                    (14, Meaning::BaryJ),
                    (46, Meaning::Zero),
                ],
                loads: &[
                    (0x35b4, Field::Contribution),
                    (0x35e0, Field::Base),
                    (0x3610, Field::Geometry),
                    (0x3658, Field::Base),
                    (0x3688, Field::Geometry),
                    (0x36cc, Field::InstanceIndex),
                    (0x36f8, Field::Base),
                    (0x3744, Field::Primitive),
                ],
                body: Some(Body {
                    c: 0x317c,
                    j: 0x33ac,
                    decision: 60,
                    commit: Commit::Eq(u32::MAX),
                    candidates: &[
                        (44, Meaning::T),
                        (55, Meaning::HitKind),
                        (23, Meaning::Hit),
                        (26, Meaning::Instance),
                    ],
                    loads: &[
                        (0x31b4, Field::Contribution),
                        (0x31e0, Field::Base),
                        (0x3210, Field::Geometry),
                        (0x3314, Field::InstanceId),
                    ],
                }),
                pair: None,
            },
            // Second phase, near structure: the view load of site 1; the root pointer loaded at 0x39a8.
            // Entered at 0x3a50 (from 0x3a44); 0x3a48 only by the back edge from 0x451c; leaves to
            // 0x4520, which puts EXEC back. Node test at 0x3ca8. Mask 0x58 (0x3dec); no culling (0x3f60);
            // force non-opaque (0x3f64). The body runs from 0x4074 to the select at 0x43ac (v70 all ones
            // commits). Committed: triangle pointer v20, instance pointer v30, t max v36, hit kind v12,
            // barycentrics v13 and v14, iteration count v32 (0 before the walk). The candidate: t v53,
            // hit kind v63, triangle pointer v22, instance pointer v34. The body's loads are site 1's.
            // With site 6 a pair: its loads after X are those after both.
            Site {
                entry: 0x3a50,
                exit: 0x4520,
                test: 0x3ca8,
                bottom: None,
                ray: [36, 40, 43, 46, 39, 41, 45],
                view: 0x34c,
                roots: &[0x39a8],
                flags: FORCE_NON_OPAQUE,
                mask: 0x58,
                tmin: Tmin::Const(0.0),
                outputs: &[
                    (20, Meaning::Hit),
                    (30, Meaning::Instance),
                    (36, Meaning::CommittedTOrEntry),
                    (12, Meaning::HitKind),
                    (13, Meaning::BaryI),
                    (14, Meaning::BaryJ),
                    (32, Meaning::Zero),
                ],
                loads: &[
                    (0x5cd8, Field::Contribution),
                    (0x5d04, Field::Base),
                    (0x5d34, Field::Geometry),
                    (0x5d7c, Field::Base),
                    (0x5dac, Field::Geometry),
                    (0x5df8, Field::InstanceIndex),
                    (0x5e2c, Field::Base),
                    (0x5e70, Field::Primitive),
                ],
                body: Some(Body {
                    c: 0x4074,
                    j: 0x43ac,
                    decision: 70,
                    commit: Commit::Eq(u32::MAX),
                    candidates: &[
                        (53, Meaning::T),
                        (63, Meaning::HitKind),
                        (22, Meaning::Hit),
                        (34, Meaning::Instance),
                    ],
                    loads: &[
                        (0x40ac, Field::Contribution),
                        (0x40d8, Field::Base),
                        (0x4108, Field::Geometry),
                        (0x420c, Field::InstanceId),
                        (0x4290, Field::Base),
                        (0x42d8, Field::Primitive),
                        (0x4344, Field::InstanceId),
                    ],
                }),
                pair: Some(5),
            },
            // First phase, near structure, before site 8: the view load of site 1; the root pointer
            // loaded at 0xd48. Entered at 0x4650 (from 0xdf0); 0x4648 only by the back edge from 0x511c
            // (and from a block nothing reaches); leaves to 0x5120, which puts EXEC back. Node test at
            // 0x48a8. Mask 0x58 (0x49ec); no culling (0x4b60); force non-opaque (0x4b64). The body runs
            // from 0x4c74 to the select at 0x4fac (v63 all ones commits). Committed: triangle pointer
            // v20, instance pointer v25, t max v28, hit kind v12, barycentrics v13 and v14, iteration
            // count v27. The candidate: t v46, hit kind v56, triangle pointer v10, instance pointer v30.
            // The body's loads are site 1's. With site 8 a pair: its loads after X are those after both.
            Site {
                entry: 0x4650,
                exit: 0x5120,
                test: 0x48a8,
                bottom: None,
                ray: [28, 33, 36, 39, 32, 35, 37],
                view: 0x34c,
                roots: &[0xd48],
                flags: FORCE_NON_OPAQUE,
                mask: 0x58,
                tmin: Tmin::Const(0.0),
                outputs: &[
                    (20, Meaning::Hit),
                    (25, Meaning::Instance),
                    (28, Meaning::CommittedTOrEntry),
                    (12, Meaning::HitKind),
                    (13, Meaning::BaryI),
                    (14, Meaning::BaryJ),
                    (27, Meaning::Zero),
                ],
                loads: &[
                    (0x97a8, Field::Contribution),
                    (0x97d4, Field::Base),
                    (0x9804, Field::Geometry),
                    (0x984c, Field::Base),
                    (0x987c, Field::Geometry),
                    (0x98c8, Field::InstanceIndex),
                    (0x98f4, Field::Base),
                    (0x9940, Field::Primitive),
                ],
                body: Some(Body {
                    c: 0x4c74,
                    j: 0x4fac,
                    decision: 63,
                    commit: Commit::Eq(u32::MAX),
                    candidates: &[
                        (46, Meaning::T),
                        (56, Meaning::HitKind),
                        (10, Meaning::Hit),
                        (30, Meaning::Instance),
                    ],
                    loads: &[
                        (0x4cac, Field::Contribution),
                        (0x4cd8, Field::Base),
                        (0x4d08, Field::Geometry),
                        (0x4e0c, Field::InstanceId),
                        (0x4e90, Field::Base),
                        (0x4ed8, Field::Primitive),
                        (0x4f44, Field::InstanceId),
                    ],
                }),
                pair: Some(7),
            },
            // Second phase, far structure after site 4, on the lanes it committed nothing, from where
            // the ray leaves the sphere: the view load of site 2; the root pointer loaded at 0x45d4.
            // Entered at 0x5258 (from 0x4640); 0x5250 only by the back edge from 0x5c14; leaves to
            // 0x5c18, which puts EXEC back. Node test at 0x54b0. Mask 0x58 (0x55f4); no culling (0x5768);
            // force non-opaque (0x576c). The body runs from 0x587c to the select at 0x5aa4 (v61 all ones
            // commits); it starts from the registers site 4's body kept. Committed as site 4, t max v17.
            // The candidate: t v49, hit kind v59, triangle pointer v22, instance pointer v35. The body
            // reads the candidate instance's +52, +60 and +48 and its triangle's +48.
            Site {
                entry: 0x5258,
                exit: 0x5c18,
                test: 0x54b0,
                bottom: None,
                ray: [17, 36, 38, 39, 40, 41, 42],
                view: 0x344,
                roots: &[0x45d4],
                flags: FORCE_NON_OPAQUE,
                mask: 0x58,
                tmin: Tmin::Const(0.0),
                outputs: &[
                    (20, Meaning::Hit),
                    (30, Meaning::Instance),
                    (17, Meaning::CommittedTOrEntry),
                    (12, Meaning::HitKind),
                    (13, Meaning::BaryI),
                    (14, Meaning::BaryJ),
                    (32, Meaning::Zero),
                ],
                loads: &[],
                body: Some(Body {
                    c: 0x587c,
                    j: 0x5aa4,
                    decision: 61,
                    commit: Commit::Eq(u32::MAX),
                    candidates: &[
                        (49, Meaning::T),
                        (59, Meaning::HitKind),
                        (22, Meaning::Hit),
                        (35, Meaning::Instance),
                    ],
                    loads: &[
                        (0x58b4, Field::Contribution),
                        (0x58e0, Field::Base),
                        (0x5910, Field::Geometry),
                        (0x5a54, Field::InstanceId),
                    ],
                }),
                pair: Some(3),
            },
            // Last, the third view at table +0xc0 (s[0:3], loaded at 0x7724); the root pointer loaded at
            // 0x779c. Entered at 0x77e8 (from 0x77d8); 0x77e0 only by the back edge from 0x7f64; leaves
            // to 0x7f68, which puts EXEC back. Node test at 0x7a50. Instance mask: any bit of +48's top
            // byte (0x7b94): 0xff. No culling (0x7cf8); force non-opaque (0x7cfc). The non-opaque path
            // is code inside one block: it keeps the nearest front face's t in v17 and commits a back
            // face. The body runs from 0x7e04 to the select at 0x7e18, which takes the candidate's
            // triangle pointer where the hit kind v47 is not 0xfe. Before the body the walk has the
            // kind from the denominator's sign in v47 and the instance's counter-clockwise bit in v49,
            // which the body XORs together. Committed: triangle pointer v19, t max v14, cap flag v46.
            // The candidate: t v43, the kind v47, the bit v49 (0: the query's front face holds the
            // instance's winding), triangle pointer v18. Nothing reads structure memory outside the
            // walk but the root.
            Site {
                entry: 0x77e8,
                exit: 0x7f68,
                test: 0x7a50,
                bottom: None,
                ray: [14, 31, 33, 40, 30, 32, 35],
                view: 0x7724,
                roots: &[0x779c],
                flags: FORCE_NON_OPAQUE,
                mask: 0xff,
                tmin: Tmin::Const(0.0),
                outputs: &[(19, Meaning::Hit), (14, Meaning::CommittedTOrEntry), (46, Meaning::Zero)],
                loads: &[],
                body: Some(Body {
                    c: 0x7e04,
                    j: 0x7e18,
                    decision: 47,
                    commit: Commit::Ne(0xfe),
                    candidates: &[
                        (43, Meaning::T),
                        (47, Meaning::HitKind),
                        (49, Meaning::Zero),
                        (18, Meaning::Hit),
                    ],
                    loads: &[],
                }),
                pair: None,
            },
            // First phase, far structure after site 5, on the lanes it committed nothing, from where the
            // ray leaves the sphere: the view load of site 2; the root pointer loaded at 0x51d8. Entered
            // at 0x8d28 (from 0x524c); 0x8d20 only by the back edge from 0x96e4 (and from a block nothing
            // reaches); leaves to 0x96e8, which puts EXEC back. Node test at 0x8f80. Mask 0x58 (0x90c4);
            // no culling (0x9238); force non-opaque (0x923c). The body runs from 0x934c to the select at
            // 0x9574 (v58 all ones commits); it starts from the registers site 5's body kept. Committed
            // as site 5, t max v29. The candidate: t v46, hit kind v56, triangle pointer v32, instance
            // pointer v33. The body reads the candidate instance's +52, +60 and +48 and its triangle's
            // +48.
            Site {
                entry: 0x8d28,
                exit: 0x96e8,
                test: 0x8f80,
                bottom: None,
                ray: [29, 34, 35, 36, 37, 38, 39],
                view: 0x344,
                roots: &[0x51d8],
                flags: FORCE_NON_OPAQUE,
                mask: 0x58,
                tmin: Tmin::Const(0.0),
                outputs: &[
                    (20, Meaning::Hit),
                    (25, Meaning::Instance),
                    (29, Meaning::CommittedTOrEntry),
                    (12, Meaning::HitKind),
                    (13, Meaning::BaryI),
                    (14, Meaning::BaryJ),
                    (27, Meaning::Zero),
                ],
                loads: &[],
                body: Some(Body {
                    c: 0x934c,
                    j: 0x9574,
                    decision: 58,
                    commit: Commit::Eq(u32::MAX),
                    candidates: &[
                        (46, Meaning::T),
                        (56, Meaning::HitKind),
                        (32, Meaning::Hit),
                        (33, Meaning::Instance),
                    ],
                    loads: &[
                        (0x9384, Field::Contribution),
                        (0x93b0, Field::Base),
                        (0x93e0, Field::Geometry),
                        (0x9524, Field::InstanceId),
                    ],
                }),
                pair: Some(4),
            },
        ],
    },
    // A probe gather (wave32, 64-bit node tests), built as 3592 is: a wave is one probe, a lane one
    // ray from the probe's position along one of its directions; the same eight walks against the
    // same three views (s5-table +0x80, +0x40, +0xc0), in the same two phases and the same pairs
    // (sites 5 and 8 in the first, 4 and 6 in the second), site 7 last. Each walk is a closest-hit
    // search with force non-opaque, no culling and t min 0. The candidate bodies (all but site 7)
    // read a material record at the candidate instance's contribution plus its geometry index and
    // decide by its flag bits and the face, keeping the nearest t of some rejected classes (some
    // with the instance's ID or a word of the record index and primitive index) for the code
    // after X; after sites 1 to 6 and 8 the code reads the committed instance's contribution and
    // index and the triangle's geometry and primitive through the committed pointers.
    Entry {
        hash: 0xb58e_b3ca_6ee4_6427,
        sites: &[
            // Near structure, alone: view at table +0x80 (s[56:59], loaded at 0x98); the root pointer
            // loaded at 0x7f0 from header +48. Entered at 0xd80 (from 0x898); 0xd78, which puts EXEC
            // back, only by the back edge from 0x1848 (and from a block nothing reaches); leaves to
            // 0x1860, which puts back the EXEC saved before the walk. Node test at 0xfe8. Instance mask:
            // +48 against 0x58000000 (0x112c). The cull multiplier at 0x12a0 is 0: no culling. The
            // opacity bits are the constant 2 (0x12a4): force non-opaque. A triangle is taken at
            // 0 <= t < t max (0x1334). The body runs from 0x13b4 to the select at 0x16ec, which commits
            // where v61 is all ones. Committed: triangle pointer v23 and instance pointer v22 (0 before
            // the walk), t max v21, hit kind v12, barycentrics v13 and v14; v45 is all ones when the
            // iteration cap was reached. The candidate: t v43, hit kind v54, triangle pointer v15,
            // instance pointer v28. The body reads the candidate instance's +52, +60 (twice) and +48
            // (twice), its triangle's +48 and +52 or +56; after X the code reads the committed
            // instance's +52, +60 (three times) and +112 and the triangle's +48 (twice) and +52 or +56.
            Site {
                entry: 0xd80,
                exit: 0x1860,
                test: 0xfe8,
                bottom: None,
                ray: [21, 31, 33, 36, 30, 32, 34],
                view: 0x98,
                roots: &[0x7f0],
                flags: FORCE_NON_OPAQUE,
                mask: 0x58,
                tmin: Tmin::Const(0.0),
                outputs: &[
                    (23, Meaning::Hit),
                    (22, Meaning::Instance),
                    (21, Meaning::CommittedTOrEntry),
                    (12, Meaning::HitKind),
                    (13, Meaning::BaryI),
                    (14, Meaning::BaryJ),
                    (45, Meaning::Zero),
                ],
                loads: &[
                    (0x190c, Field::Contribution),
                    (0x1938, Field::Base),
                    (0x1968, Field::Geometry),
                    (0x19b0, Field::Base),
                    (0x19e0, Field::Geometry),
                    (0x1a28, Field::InstanceIndex),
                    (0x1a50, Field::Base),
                    (0x1aa0, Field::Primitive),
                ],
                body: Some(Body {
                    c: 0x13b4,
                    j: 0x16ec,
                    decision: 61,
                    commit: Commit::Eq(u32::MAX),
                    candidates: &[
                        (43, Meaning::T),
                        (54, Meaning::HitKind),
                        (15, Meaning::Hit),
                        (28, Meaning::Instance),
                    ],
                    loads: &[
                        (0x13ec, Field::Contribution),
                        (0x1418, Field::Base),
                        (0x1448, Field::Geometry),
                        (0x154c, Field::InstanceId),
                        (0x15cc, Field::Base),
                        (0x1618, Field::Primitive),
                        (0x1684, Field::InstanceId),
                    ],
                }),
                pair: None,
            },
            // Far structure, alone: view at table +0x40 (s[52:55], loaded at 0x7c); the root pointer
            // loaded at 0xa54. Entered at 0x1b38 (from 0xaec); 0x1b30 only by the back edge from 0x24f8;
            // leaves to 0x2510, which puts EXEC back. Node test at 0x1da0. Mask 0x58 (0x1ee4); no culling
            // (0x2058); force non-opaque (0x205c). The body runs from 0x216c to the select at 0x239c (v55
            // all ones commits). Committed: triangle pointer v15, instance pointer v17, t max v21, hit
            // kind v12, barycentrics v13 and v14, cap flag v41. The candidate: t v39, hit kind v50,
            // triangle pointer v20, instance pointer v24. The body reads the candidate instance's +52,
            // +60 and +48 and its triangle's +48; after X the loads are site 1's.
            Site {
                entry: 0x1b38,
                exit: 0x2510,
                test: 0x1da0,
                bottom: None,
                ray: [21, 27, 29, 32, 26, 28, 30],
                view: 0x7c,
                roots: &[0xa54],
                flags: FORCE_NON_OPAQUE,
                mask: 0x58,
                tmin: Tmin::Const(0.0),
                outputs: &[
                    (15, Meaning::Hit),
                    (17, Meaning::Instance),
                    (21, Meaning::CommittedTOrEntry),
                    (12, Meaning::HitKind),
                    (13, Meaning::BaryI),
                    (14, Meaning::BaryJ),
                    (41, Meaning::Zero),
                ],
                loads: &[
                    (0x25a4, Field::Contribution),
                    (0x25d0, Field::Base),
                    (0x2600, Field::Geometry),
                    (0x2648, Field::Base),
                    (0x2678, Field::Geometry),
                    (0x26c0, Field::InstanceIndex),
                    (0x26f0, Field::Base),
                    (0x2734, Field::Primitive),
                ],
                body: Some(Body {
                    c: 0x216c,
                    j: 0x239c,
                    decision: 55,
                    commit: Commit::Eq(u32::MAX),
                    candidates: &[
                        (39, Meaning::T),
                        (50, Meaning::HitKind),
                        (20, Meaning::Hit),
                        (24, Meaning::Instance),
                    ],
                    loads: &[
                        (0x21a4, Field::Contribution),
                        (0x21d0, Field::Base),
                        (0x2200, Field::Geometry),
                        (0x2304, Field::InstanceId),
                    ],
                }),
                pair: None,
            },
            // Second phase, far structure alone: the view load of site 2; the root pointer loaded at
            // 0x29d4. Entered at 0x2a68 (from 0x2a5c); 0x2a60 only by the back edge from 0x3428; leaves
            // to 0x3440, which puts EXEC back. Node test at 0x2cd0. Mask 0x58 (0x2e14); no culling
            // (0x2f88); force non-opaque (0x2f8c). The body runs from 0x309c to the select at 0x32cc (v61
            // all ones commits). Committed: triangle pointer v21, instance pointer v22, t max v18, hit
            // kind v12, barycentrics v13 and v14, cap flag v47. The candidate: t v45, hit kind v56,
            // triangle pointer v24, instance pointer v27. The body's loads are site 2's; after X the
            // loads are site 1's.
            Site {
                entry: 0x2a68,
                exit: 0x3440,
                test: 0x2cd0,
                bottom: None,
                ray: [18, 33, 35, 42, 32, 34, 36],
                view: 0x7c,
                roots: &[0x29d4],
                flags: FORCE_NON_OPAQUE,
                mask: 0x58,
                tmin: Tmin::Const(0.0),
                outputs: &[
                    (21, Meaning::Hit),
                    (22, Meaning::Instance),
                    (18, Meaning::CommittedTOrEntry),
                    (12, Meaning::HitKind),
                    (13, Meaning::BaryI),
                    (14, Meaning::BaryJ),
                    (47, Meaning::Zero),
                ],
                loads: &[
                    (0x34d4, Field::Contribution),
                    (0x3500, Field::Base),
                    (0x3530, Field::Geometry),
                    (0x3578, Field::Base),
                    (0x35a8, Field::Geometry),
                    (0x35ec, Field::InstanceIndex),
                    (0x3618, Field::Base),
                    (0x3664, Field::Primitive),
                ],
                body: Some(Body {
                    c: 0x309c,
                    j: 0x32cc,
                    decision: 61,
                    commit: Commit::Eq(u32::MAX),
                    candidates: &[
                        (45, Meaning::T),
                        (56, Meaning::HitKind),
                        (24, Meaning::Hit),
                        (27, Meaning::Instance),
                    ],
                    loads: &[
                        (0x30d4, Field::Contribution),
                        (0x3100, Field::Base),
                        (0x3130, Field::Geometry),
                        (0x3234, Field::InstanceId),
                    ],
                }),
                pair: None,
            },
            // Second phase, near structure: the view load of site 1; the root pointer loaded at 0x38c8.
            // Entered at 0x3970 (from 0x3964); 0x3968 only by the back edge from 0x4428; leaves to
            // 0x4440, which puts EXEC back. Node test at 0x3bc8. Mask 0x58 (0x3d0c); no culling (0x3e80);
            // force non-opaque (0x3e84). The body runs from 0x3f94 to the select at 0x42cc (v72 all ones
            // commits). Committed: triangle pointer v21, instance pointer v31, t max v37, hit kind v12,
            // barycentrics v13 and v14, iteration count v33. The candidate: t v54, hit kind v64,
            // triangle pointer v23, instance pointer v38. The body's loads are site 1's. With site 6 a
            // pair: its loads after X are those after both.
            Site {
                entry: 0x3970,
                exit: 0x4440,
                test: 0x3bc8,
                bottom: None,
                ray: [37, 41, 43, 47, 40, 42, 45],
                view: 0x98,
                roots: &[0x38c8],
                flags: FORCE_NON_OPAQUE,
                mask: 0x58,
                tmin: Tmin::Const(0.0),
                outputs: &[
                    (21, Meaning::Hit),
                    (31, Meaning::Instance),
                    (37, Meaning::CommittedTOrEntry),
                    (12, Meaning::HitKind),
                    (13, Meaning::BaryI),
                    (14, Meaning::BaryJ),
                    (33, Meaning::Zero),
                ],
                loads: &[
                    (0x5bf8, Field::Contribution),
                    (0x5c24, Field::Base),
                    (0x5c54, Field::Geometry),
                    (0x5c9c, Field::Base),
                    (0x5ccc, Field::Geometry),
                    (0x5d18, Field::InstanceIndex),
                    (0x5d48, Field::Base),
                    (0x5d90, Field::Primitive),
                ],
                body: Some(Body {
                    c: 0x3f94,
                    j: 0x42cc,
                    decision: 72,
                    commit: Commit::Eq(u32::MAX),
                    candidates: &[
                        (54, Meaning::T),
                        (64, Meaning::HitKind),
                        (23, Meaning::Hit),
                        (38, Meaning::Instance),
                    ],
                    loads: &[
                        (0x3fcc, Field::Contribution),
                        (0x3ff8, Field::Base),
                        (0x4028, Field::Geometry),
                        (0x412c, Field::InstanceId),
                        (0x41ac, Field::Base),
                        (0x41f8, Field::Primitive),
                        (0x4264, Field::InstanceId),
                    ],
                }),
                pair: Some(5),
            },
            // First phase, near structure, before site 8: the view load of site 1; the root pointer
            // loaded at 0xc64. Entered at 0x4570 (from 0xd0c); 0x4568 only by the back edge from 0x5028
            // (and from a block nothing reaches); leaves to 0x5040, which puts EXEC back. Node test at
            // 0x47c8. Mask 0x58 (0x490c); no culling (0x4a80); force non-opaque (0x4a84). The body runs
            // from 0x4b94 to the select at 0x4ecc (v64 all ones commits). Committed: triangle pointer
            // v21, instance pointer v26, t max v29, hit kind v12, barycentrics v13 and v14, iteration
            // count v28. The candidate: t v47, hit kind v57, triangle pointer v11, instance pointer v17.
            // The body's loads are site 1's. With site 8 a pair: its loads after X are those after both.
            Site {
                entry: 0x4570,
                exit: 0x5040,
                test: 0x47c8,
                bottom: None,
                ray: [29, 34, 37, 40, 33, 35, 39],
                view: 0x98,
                roots: &[0xc64],
                flags: FORCE_NON_OPAQUE,
                mask: 0x58,
                tmin: Tmin::Const(0.0),
                outputs: &[
                    (21, Meaning::Hit),
                    (26, Meaning::Instance),
                    (29, Meaning::CommittedTOrEntry),
                    (12, Meaning::HitKind),
                    (13, Meaning::BaryI),
                    (14, Meaning::BaryJ),
                    (28, Meaning::Zero),
                ],
                loads: &[
                    (0x8f70, Field::Contribution),
                    (0x8f9c, Field::Base),
                    (0x8fcc, Field::Geometry),
                    (0x9014, Field::Base),
                    (0x9044, Field::Geometry),
                    (0x9090, Field::InstanceIndex),
                    (0x90c4, Field::Base),
                    (0x9108, Field::Primitive),
                ],
                body: Some(Body {
                    c: 0x4b94,
                    j: 0x4ecc,
                    decision: 64,
                    commit: Commit::Eq(u32::MAX),
                    candidates: &[
                        (47, Meaning::T),
                        (57, Meaning::HitKind),
                        (11, Meaning::Hit),
                        (17, Meaning::Instance),
                    ],
                    loads: &[
                        (0x4bcc, Field::Contribution),
                        (0x4bf8, Field::Base),
                        (0x4c28, Field::Geometry),
                        (0x4d2c, Field::InstanceId),
                        (0x4dac, Field::Base),
                        (0x4df8, Field::Primitive),
                        (0x4e64, Field::InstanceId),
                    ],
                }),
                pair: Some(7),
            },
            // Second phase, far structure after site 4, on the lanes it committed nothing, from where
            // the ray leaves the sphere: the view load of site 2; the root pointer loaded at 0x44f4.
            // Entered at 0x5178 (from 0x4560); 0x5170 only by the back edge from 0x5b20; leaves to
            // 0x5b38, which puts EXEC back. Node test at 0x53d0. Mask 0x58 (0x5514); no culling (0x5688);
            // force non-opaque (0x568c). The body runs from 0x579c to the select at 0x59c4 (v62 all ones
            // commits); it starts from the registers site 4's body kept. Committed as site 4, t max v18.
            // The candidate: t v50, hit kind v60, triangle pointer v23, instance pointer v36. The body
            // reads the candidate instance's +52, +60 and +48 and its triangle's +48.
            Site {
                entry: 0x5178,
                exit: 0x5b38,
                test: 0x53d0,
                bottom: None,
                ray: [18, 37, 39, 40, 41, 42, 43],
                view: 0x7c,
                roots: &[0x44f4],
                flags: FORCE_NON_OPAQUE,
                mask: 0x58,
                tmin: Tmin::Const(0.0),
                outputs: &[
                    (21, Meaning::Hit),
                    (31, Meaning::Instance),
                    (18, Meaning::CommittedTOrEntry),
                    (12, Meaning::HitKind),
                    (13, Meaning::BaryI),
                    (14, Meaning::BaryJ),
                    (33, Meaning::Zero),
                ],
                loads: &[],
                body: Some(Body {
                    c: 0x579c,
                    j: 0x59c4,
                    decision: 62,
                    commit: Commit::Eq(u32::MAX),
                    candidates: &[
                        (50, Meaning::T),
                        (60, Meaning::HitKind),
                        (23, Meaning::Hit),
                        (36, Meaning::Instance),
                    ],
                    loads: &[
                        (0x57d4, Field::Contribution),
                        (0x5800, Field::Base),
                        (0x5830, Field::Geometry),
                        (0x5974, Field::InstanceId),
                    ],
                }),
                pair: Some(3),
            },
            // Last, the third view at table +0xc0 (s[0:3], loaded at 0x6f90); the root pointer loaded at
            // 0x7010. Entered at 0x7050 (from 0x7044); 0x7048 only by the back edge from 0x77b8; leaves
            // to 0x77d0, which puts EXEC back. Node test at 0x72b8. Instance mask: any bit of +48's top
            // byte (0x73fc): 0xff. No culling (0x7568); force non-opaque (0x756c). As 3592's site 7: the
            // body, from 0x766c to the select at 0x7680, keeps the nearest front face's t in v19 and
            // commits where the hit kind v49 is not 0xfe, a back face; it XORs the instance's
            // counter-clockwise bit v51 into the kind from the denominator's sign v49 itself.
            // Committed: triangle pointer v29, t max v18, cap flag v48. The candidate: t v45, the kind
            // v49, the bit v51 (0), triangle pointer v20.
            Site {
                entry: 0x7050,
                exit: 0x77d0,
                test: 0x72b8,
                bottom: None,
                ray: [18, 33, 35, 42, 32, 34, 37],
                view: 0x6f90,
                roots: &[0x7010],
                flags: FORCE_NON_OPAQUE,
                mask: 0xff,
                tmin: Tmin::Const(0.0),
                outputs: &[(29, Meaning::Hit), (18, Meaning::CommittedTOrEntry), (48, Meaning::Zero)],
                loads: &[],
                body: Some(Body {
                    c: 0x766c,
                    j: 0x7680,
                    decision: 49,
                    commit: Commit::Ne(0xfe),
                    candidates: &[
                        (45, Meaning::T),
                        (49, Meaning::HitKind),
                        (51, Meaning::Zero),
                        (20, Meaning::Hit),
                    ],
                    loads: &[],
                }),
                pair: None,
            },
            // First phase, far structure after site 5, on the lanes it committed nothing, from where the
            // ray leaves the sphere: the view load of site 2; the root pointer loaded at 0x50f8. Entered
            // at 0x84f0 (from 0x516c); 0x84e8 only by the back edge from 0x8e98; leaves to 0x8eb0, which
            // puts EXEC back. Node test at 0x8748. Mask 0x58 (0x888c); no culling (0x8a00); force
            // non-opaque (0x8a04). The body runs from 0x8b14 to the select at 0x8d3c (v59 all ones
            // commits); it starts from the registers site 5's body kept. Committed as site 5, t max v30.
            // The candidate: t v47, hit kind v57, triangle pointer v33, instance pointer v34. The body
            // reads the candidate instance's +52, +60 and +48 and its triangle's +48.
            Site {
                entry: 0x84f0,
                exit: 0x8eb0,
                test: 0x8748,
                bottom: None,
                ray: [30, 35, 36, 37, 38, 39, 40],
                view: 0x7c,
                roots: &[0x50f8],
                flags: FORCE_NON_OPAQUE,
                mask: 0x58,
                tmin: Tmin::Const(0.0),
                outputs: &[
                    (21, Meaning::Hit),
                    (26, Meaning::Instance),
                    (30, Meaning::CommittedTOrEntry),
                    (12, Meaning::HitKind),
                    (13, Meaning::BaryI),
                    (14, Meaning::BaryJ),
                    (28, Meaning::Zero),
                ],
                loads: &[],
                body: Some(Body {
                    c: 0x8b14,
                    j: 0x8d3c,
                    decision: 59,
                    commit: Commit::Eq(u32::MAX),
                    candidates: &[
                        (47, Meaning::T),
                        (57, Meaning::HitKind),
                        (33, Meaning::Hit),
                        (34, Meaning::Instance),
                    ],
                    loads: &[
                        (0x8b4c, Field::Contribution),
                        (0x8b78, Field::Base),
                        (0x8ba8, Field::Geometry),
                        (0x8cec, Field::InstanceId),
                    ],
                }),
                pair: Some(4),
            },
        ],
    },
    // CS_ScreenProbes_TraceRays_RayBinning_BVH_Mixed_ShaderBinning_WithFar (wave32, 64-bit node
    // tests). A lane is one ray of a screen probe: its origin the probe's position, its direction
    // decoded from the ray's word, t max from a cascade search (10000 when negative). Lanes outside
    // a sphere trace the structure at s5-table +0x20 alone (site 1); the others trace the one at
    // +0x60 (site 2) and, where that commits nothing, the +0x20 one again from where the ray leaves
    // the sphere with what is left of t max (site 3). Sites 1 to 3 are closest-hit searches that
    // cull back faces, with the instance's flags and the triangle's opaque bit deciding opacity as
    // D3D12 does; a non-opaque candidate goes to a body that reads a record of a title buffer at the
    // candidate instance's contribution plus its geometry index and decides by its flag bits whether
    // to commit, keeping the nearest t of some rejected classes (some with the instance's ID or a
    // word of the record index and primitive index) in registers of its own for the code after X.
    // After sites 1 to 3 the code reads the committed instance's contribution and index and the
    // triangle's geometry and primitive (by the pointer's kind). Then, on the lanes with no hit, the
    // structure at +0xc0 is traced (site 4), and on the lanes site 2 hit, the same structure again
    // (site 5): both with every triangle non-opaque and no culling, a body inside one block that
    // keeps the nearest front face's t and commits a back face, as 3592's site 7.
    Entry {
        hash: 0xf22a_76fc_b967_ee59,
        sites: &[
            // Outside the sphere: view at table +0x20 (s[20:23], loaded at 0x600); the root pointer
            // loaded at 0x7e8 from header +48. Entered at 0x8b0 (from 0x8a0); 0x8a8, which puts EXEC
            // back, only by the back edge from 0x120c (and from a block nothing reaches); leaves to
            // 0x1210, which puts back the EXEC saved before the walk. Node test at 0xb1c. Instance
            // mask: +48 against 0xda000000 (0xc5c). The cull multiplier at 0xdd0 is 1: cull back
            // faces. The opacity bits are the instance's flags (0xdc8) and the triangle's opaque bit
            // decides with them (0xeb4, 0xedc), as D3D12 does: no opacity flag; an opaque triangle
            // commits without the body. A triangle is taken at 0 <= t < t max (0xe64, 0xe74). The
            // body runs from 0xee4 to the select at 0x109c, which commits where v59 is all ones.
            // Committed: triangle pointer v30 and instance pointer v31 (0 before the walk), t max
            // v28, hit kind v29, the barycentrics v17 and v27 (0 before the walk); v45 is all ones
            // when the iteration cap was reached. The candidate: t v44, triangle pointer v20,
            // instance pointer v22 (its hit kind, v55, only the select at J reads: the body
            // decides by the record alone). The body reads the candidate instance's +52, +60 and
            // +48 and its triangle's +48; after X the code reads the committed instance's +52, +60
            // (three times) and +112 and the triangle's +48 (twice) and +52 or +56.
            Site {
                entry: 0x8b0,
                exit: 0x1210,
                test: 0xb1c,
                bottom: None,
                ray: [28, 33, 35, 41, 26, 32, 36],
                view: 0x600,
                roots: &[0x7e8],
                flags: CULL_BACK_FACING_TRIANGLES,
                mask: 0xda,
                tmin: Tmin::Const(0.0),
                outputs: &[
                    (30, Meaning::Hit),
                    (31, Meaning::Instance),
                    (28, Meaning::CommittedTOrEntry),
                    (29, Meaning::HitKind),
                    (17, Meaning::BaryI),
                    (27, Meaning::BaryJ),
                    (45, Meaning::Zero),
                ],
                loads: &[
                    (0x12ac, Field::Contribution),
                    (0x12d8, Field::Base),
                    (0x1308, Field::Geometry),
                    (0x1354, Field::Base),
                    (0x1384, Field::Geometry),
                    (0x13d0, Field::InstanceIndex),
                    (0x1404, Field::Base),
                    (0x1444, Field::Primitive),
                ],
                body: Some(Body {
                    c: 0xee4,
                    j: 0x109c,
                    decision: 59,
                    commit: Commit::Eq(u32::MAX),
                    candidates: &[
                        (44, Meaning::T),
                        (20, Meaning::Hit),
                        (22, Meaning::Instance),
                    ],
                    loads: &[
                        (0xf1c, Field::Contribution),
                        (0xf48, Field::Base),
                        (0xf78, Field::Geometry),
                        (0x1014, Field::InstanceId),
                    ],
                }),
                pair: None,
            },
            // Inside the sphere: view at table +0x60 (s[24:27], loaded at 0x1620); the root pointer
            // loaded at 0x16c4. Entered at 0x1738 (from 0x172c); 0x1730 only by the back edge from
            // 0x21ac; leaves to 0x21b0, which puts EXEC back. Node test at 0x1994. Mask 0xda
            // (0x1ad4); cull back faces (0x1c50); opacity as site 1 (0x1c48, 0x1d34, 0x1d5c). The
            // body runs from 0x1d64 to the select at 0x203c (v68 all ones commits). Committed:
            // triangle pointer v35, instance pointer v36, t max v37, hit kind v30, barycentrics v33
            // and v34, iteration count v25. The candidate: t v52, triangle pointer v17, instance
            // pointer v26. The body reads the candidate instance's +52, +60 (twice) and +48
            // (twice), its triangle's +48 and +52 or +56. With the next site a pair: its loads after
            // X are those after both.
            Site {
                entry: 0x1738,
                exit: 0x21b0,
                test: 0x1994,
                bottom: None,
                ray: [37, 29, 42, 43, 44, 45, 46],
                view: 0x1620,
                roots: &[0x16c4],
                flags: CULL_BACK_FACING_TRIANGLES,
                mask: 0xda,
                tmin: Tmin::Const(0.0),
                outputs: &[
                    (35, Meaning::Hit),
                    (36, Meaning::Instance),
                    (37, Meaning::CommittedTOrEntry),
                    (30, Meaning::HitKind),
                    (33, Meaning::BaryI),
                    (34, Meaning::BaryJ),
                    (25, Meaning::Zero),
                ],
                loads: &[
                    (0x2d10, Field::Contribution),
                    (0x2d3c, Field::Base),
                    (0x2d70, Field::Geometry),
                    (0x2db8, Field::Base),
                    (0x2dec, Field::Geometry),
                    (0x2e38, Field::InstanceIndex),
                    (0x2e6c, Field::Base),
                    (0x2eac, Field::Primitive),
                ],
                body: Some(Body {
                    c: 0x1d64,
                    j: 0x203c,
                    decision: 68,
                    commit: Commit::Eq(u32::MAX),
                    candidates: &[
                        (52, Meaning::T),
                        (17, Meaning::Hit),
                        (26, Meaning::Instance),
                    ],
                    loads: &[
                        (0x1d9c, Field::Contribution),
                        (0x1dc8, Field::Base),
                        (0x1df8, Field::Geometry),
                        (0x1e94, Field::InstanceId),
                        (0x1f14, Field::Base),
                        (0x1f60, Field::Primitive),
                        (0x1fdc, Field::InstanceId),
                    ],
                }),
                pair: Some(2),
            },
            // The structure of site 1 again, on the lanes the previous site committed nothing, from
            // where the ray leaves the sphere: the view load of site 1; the root pointer loaded at
            // 0x2280. Entered at 0x22e8 (from 0x22dc); 0x22e0 only by the back edge from 0x2c3c;
            // leaves to 0x2c40, which puts EXEC back. Node test at 0x2544. Mask 0xda (0x2684); cull
            // back faces (0x2800); opacity as site 1 (0x27f8, 0x28e4, 0x290c). The body runs from
            // 0x2914 to the select at 0x2acc (v60 all ones commits); it starts from the registers
            // the previous site's body kept. Committed as the previous site (entering with its
            // hit kind and barycentrics), t max v26. The candidate: t v49, triangle pointer v27,
            // instance pointer v28. The body reads the candidate instance's +52, +60
            // and +48 and its triangle's +48.
            Site {
                entry: 0x22e8,
                exit: 0x2c40,
                test: 0x2544,
                bottom: None,
                ray: [26, 29, 37, 43, 44, 45, 46],
                view: 0x600,
                roots: &[0x2280],
                flags: CULL_BACK_FACING_TRIANGLES,
                mask: 0xda,
                tmin: Tmin::Const(0.0),
                outputs: &[
                    (35, Meaning::Hit),
                    (36, Meaning::Instance),
                    (26, Meaning::CommittedTOrEntry),
                    (30, Meaning::HitKind),
                    (33, Meaning::BaryI),
                    (34, Meaning::BaryJ),
                    (25, Meaning::Zero),
                ],
                loads: &[],
                body: Some(Body {
                    c: 0x2914,
                    j: 0x2acc,
                    decision: 60,
                    commit: Commit::Eq(u32::MAX),
                    candidates: &[
                        (49, Meaning::T),
                        (27, Meaning::Hit),
                        (28, Meaning::Instance),
                    ],
                    loads: &[
                        (0x294c, Field::Contribution),
                        (0x2978, Field::Base),
                        (0x29a8, Field::Geometry),
                        (0x2a84, Field::InstanceId),
                    ],
                }),
                pair: Some(1),
            },
            // The structure at table +0xc0 (s[20:23], loaded at 0x2ef4) from the probe's position,
            // on the lanes with no hit; the root pointer loaded at 0x2f6c. Entered at 0x2ff0 (from
            // 0x2fe4); 0x2fe8 only by the back edge from 0x3814; leaves to 0x3818, which puts EXEC
            // back. Node test at 0x329c. Instance mask: any bit of +48's top byte (0x3404): 0xff. The
            // cull multiplier at 0x357c is 0: no culling. The opacity bits are the constant 2
            // (0x3580): force non-opaque. A triangle is taken at 0 <= t < t max (0x361c, 0x362c).
            // The non-opaque path is code inside one block: it keeps the nearest front face's t in
            // v28 and commits a back face. The body runs from 0x3694 to the select at 0x36b0, which
            // takes the candidate's triangle pointer where the hit kind v50 is not 0xfe. Before the
            // body the walk has the kind from the denominator's sign in v50 and the instance's
            // counter-clockwise bit in v52, which the body XORs together. Committed: triangle
            // pointer v31, t max v16, cap flag v49. The candidate: t v46, the kind v50, the bit v52
            // (0: the query's front face holds the instance's winding), triangle pointer v29.
            // Nothing reads structure memory outside the walk but the root.
            Site {
                entry: 0x2ff0,
                exit: 0x3818,
                test: 0x329c,
                bottom: None,
                ray: [16, 34, 36, 43, 33, 35, 38],
                view: 0x2ef4,
                roots: &[0x2f6c],
                flags: FORCE_NON_OPAQUE,
                mask: 0xff,
                tmin: Tmin::Const(0.0),
                outputs: &[(31, Meaning::Hit), (16, Meaning::CommittedTOrEntry), (49, Meaning::Zero)],
                loads: &[],
                body: Some(Body {
                    c: 0x3694,
                    j: 0x36b0,
                    decision: 50,
                    commit: Commit::Ne(0xfe),
                    candidates: &[
                        (46, Meaning::T),
                        (50, Meaning::HitKind),
                        (52, Meaning::Zero),
                        (29, Meaning::Hit),
                    ],
                    loads: &[],
                }),
                pair: None,
            },
            // The structure of site 4 again, on the lanes site 2 hit: the view load of site 4; the
            // root pointer loaded at 0x3974. Entered at 0x39f8 (from 0x39ec); 0x39f0 only by the back
            // edge from 0x421c; leaves to 0x4220, which puts EXEC back. Node test at 0x3ca4. Mask
            // 0xff (0x3e0c); no culling (0x3f88); force non-opaque (0x3f8c). As site 4: the body,
            // from 0x409c to the select at 0x40b8, keeps the nearest front face's t in v30 and
            // commits where the hit kind v52 is not 0xfe, a back face; it XORs the instance's
            // counter-clockwise bit v54 into the kind from the denominator's sign v52 itself.
            // Committed: triangle pointer v33, t max v28, cap flag v51. The candidate: t v48, the
            // kind v52, the bit v54 (0), triangle pointer v31.
            Site {
                entry: 0x39f8,
                exit: 0x4220,
                test: 0x3ca4,
                bottom: None,
                ray: [28, 36, 38, 45, 35, 37, 40],
                view: 0x2ef4,
                roots: &[0x3974],
                flags: FORCE_NON_OPAQUE,
                mask: 0xff,
                tmin: Tmin::Const(0.0),
                outputs: &[(33, Meaning::Hit), (28, Meaning::CommittedTOrEntry), (51, Meaning::Zero)],
                loads: &[],
                body: Some(Body {
                    c: 0x409c,
                    j: 0x40b8,
                    decision: 52,
                    commit: Commit::Ne(0xfe),
                    candidates: &[
                        (48, Meaning::T),
                        (52, Meaning::HitKind),
                        (54, Meaning::Zero),
                        (31, Meaning::Hit),
                    ],
                    loads: &[],
                }),
                pair: None,
            },
        ],
    },
]
