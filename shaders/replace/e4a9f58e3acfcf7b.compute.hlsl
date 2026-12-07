// e4a9f58e3acfcf7b, compute: CS_ProjDecalResolve_Scalarized. One group per tile of 8 x 8 pixels in the list
// of tiles the classification left (table 1 +0xa0, a word a tile, at the group's index): for each pixel the
// triangle the visibility texture (table 1 +0x60) names is rebuilt from its object's index and vertex buffers,
// its position, normal and a vertex value (the "alpha" below) interpolated at the pixel's barycentrics, and
// the projected decals of one decal mask (128 bits: the tile's mask at table 1 +0x80 ANDed with the mask of
// one view's record at table 0 +0x500) are applied one by one, lowest first, the same decals for every pixel
// of the tile: a decal whose box holds the pixel's position is projected onto its two axes, its textures
// sampled there (a colour, two masks, a normal map and three single channels, through a material record at
// table 0 +0x300), and colour, normal and four other values are blended into the pixel's. After the loop the
// blended normal is turned by the rotation from the visibility normal to the G-buffer normal, and the
// results are blended into six G-buffer targets (table 1 +0xc0 .. +0x160, read and written in place). What
// each value is (colour, normal, roughness, ...) is inferred from how the code uses it; the arithmetic and
// the addresses are the console's.
//
// Written by hand from the console code (its disassembly; offsets below are the console program's), for
// host waves of any width and any mapping of threads to waves; the translation (the conversion before this
// file, 83 group barriers) was the cross-check. The interface is the translation's (README "The one rule"):
// user data b0 space0, 12 dwords (4: table 0, 5: table 1, 8: Other(260), the first group of this part of
// the dispatch); t252 and t253 space1; the immediate sampler s0 (the console's words 0x92, 0x00c00000,
// 0x14500000, 0 at every sample); views from the heap typed as the translation's handles, at the slots it
// reads, with its clamps except where "Bounds" below says. t255 (strides) is in the interface and not read.
//
// The console code is c4183d3cbee28e8e's (CS_ProjDecalResolve_Vectorized) up to register allocation and
// scheduling over 0x380-0x1a20 here (there 0x378-0x1a10: the triangle, its vertices, the vertex value, the
// target's colour and material byte), 0x1c38-0x1c94 (there 0x2c60-0x2cbc: the blend), 0x2cac-0x2ed0 and
// 0x30e8-0x3348 (there 0x2ce4-0x2f1c and 0x3124-0x336c: after the loop), and those parts are written as
// that file has them. The rest differs: below.
//
// Lanes and pixels: thread t is console lane t (one wave of 64 on the console). Its pixel is x0 | (t & 1) |
// ((t >> 1) & 6), y0 + (((t >> 3) & ~1) | ((t >> 1) & 1)) (0x5c-0xac): lanes 4k .. 4k+3 are a 2 x 2 quad,
// 4k the top left, 4k+1 right of it, 4k+2 below it. The console addresses its image loads and stores at
// uint(float(x) + 0.5) (0x10c); x and y are below 2^20, where that is x.
//
// What the console's one wave shares, and what is left of it here:
// - 0x30-0x50: the tile's word at the group's index (s8, the group plus Other(260)), read by the first lane;
//   -1 ends the group. 0x118-0x178: the tile's four mask words at the same index, read by the first lane.
//   Both are loads at a scalar index through a scalar descriptor: every thread reads the same words itself.
// - Every s_cbranch_execz ends the program when no lane is left: here each thread leaves its own work, with
//   no effect on the others (it still meets the barriers below).
// - The waterfall loops before the decal loop (0x3e0-0x18a0, v_readfirstlane_b32 / s_cbranch_execnz) serve
//   one descriptor per pass to the lanes that share it, and each holds one access and nothing across lanes:
//   here each thread reads through its own descriptor (NonUniformResourceIndex). Those in the loop
//   (0x2368-0x2450, 0x2558-0x2640) waterfall over the material's second texture, whose descriptor the loop
//   copied into every lane from scalar registers (0x22f4-0x2310): one pass, one access, here a plain sample.
// - 0x1a40, 0x1a50, 0x1a98: v_readlane of the view (v8), the mask set (v11) and the decal part (v9) at the
//   first lane in the loop (s_ff1 of the launched lanes and EXEC, the lanes with alpha > 0): every lane
//   then takes that lane's view, mask words (0x1aa4), first decal (0x1aac), part offset and part flag
//   (0x1ab8, 0x1b18) and mask slot (0x1b28). These are per-lane values; here each thread publishes them at
//   barrier A and every thread in the loop takes those of the lowest-numbered thread in the loop.
// - 0x1c98-0x1cdc, each pass of the decal loop: s62 (0x3a0) is the number of pixels inside the target, and
//   the pass counts the lanes in the loop (the compare at 0x1cb8 is of s8 with itself, read back through
//   v38: always equal). Equal makes s[52:53] = EXEC ("uniform"), else s[54:55] = EXEC. Every back edge of
//   the loop restores EXEC to its value at the head (0x1c30 from s[0:1] = s[34:35], saved at 0x1e4c before
//   any EXEC change of the pass; the word step at 0x2148-0x218c changes no EXEC) and s62 and s[50:51] are
//   not written in the loop, so the test is the same on every pass: "every pixel inside the target is in
//   the loop". Here each thread publishes whether it is inside and whether it is in the loop at barrier A,
//   and every thread in the loop reads the 64 flags once, before the loop.
// - 0x1f1c-0x1f5c (in the loop): ds_swizzle of the pixel's position v17-v19 from quad lanes 0, 1, 2: the
//   console makes position + (lane 1 - lane 0) and position + (lane 2 - lane 0), for the decal's tangent
//   frame. The position is fixed before the loop: it is published at barrier A and the two points made
//   once per thread.
// - 0x2820-0x2860 (in the loop): ds_swizzle of v5-v7 (the view vector the depth gives, 0x35c) from quad
//   lanes 0, 1, 2, the same way: published at barrier A, the two differences made once.
// - The seven samples of a decal's textures (0x2138 .. 0x2b10): image_sample (taken here as the
//   hardware's coarse derivatives over the quad, lane 1 - lane 0 and lane 2 - lane 0: not in the listing)
//   when the loop is uniform, image_sample_l
//   at level 0 when it is not (the level is `uniform ? -1 : 0`, and that path is taken only when the loop
//   is not uniform). Here SampleGrad, with each quad lane's coordinate computed by this thread, as the
//   console lane holds it in the sample's address registers:
//   - a lane in the loop that passed the box test (0x1ef8): the coordinate it computed, a function of its
//     position (published at barrier A) and of the decal's projection, which is the same for every lane;
//   - a lane in the loop that failed it: on the console it is inactive at the sample (EXEC is the passed
//     lanes from 0x1ef8 to 0x2c78) and its address registers hold what the pass's head wrote (0, cz, cx,
//     cy, a half of the decal's dword 0xd0 + P: world positions, not coordinates). Here, as in
//     c4183d3cbee28e8e, the coordinate is computed at that lane's position for this decal, like a lane
//     that passed. Taking the head's registers gave black squares on the ground at render widths that
//     are not a multiple of 128 (3440 x 1440), most likely through gradients of world-position size.
//   In a uniform loop every pixel inside the target is in the loop, so the only other quad lanes are
//   outside the target, which wrote none of these registers: below.
// - 0x2e74-0x2f68 (after the loop): ds_swizzle of the turned normal (v19, v20, v18), a result of the pixel's
//   whole decal loop, from quad lanes 0, 1, 2, for its variance. No thread can make another's: each
//   publishes its three values and a second barrier (C) is the exchange.
// So: two barriers, none in a loop; group memory: positions, view vectors, turned normals, the view, mask
// set and decal part of the 64 lanes, with a word of flags each.
//
// Where the console's value is not defined, and what is taken here:
// - A ds_swizzle from a quad lane that is not active reads that lane's register. A lane that has computed
//   the value (the position from 0x1544 on, the view vector from 0x35c on, the turned normal after the loop)
//   gives it here whether or not it is in this pass's box; a lane that never computed it (outside the
//   target, no object in the visibility texel, a failed record test; for the turned normal also a lane
//   whose alpha is not above 0) has a register that holds something else (what the listing last wrote
//   there, or what the lane was launched with): here the reading thread's own value is used in its place. Not verified on the console: that
//   ds_swizzle returns an inactive source lane's register as it stands (rather than zero).
// - An implicit derivative from a quad lane outside the target: its address registers were never written
//   by this program; here the reading thread's own coordinate is used in its place. Not verified on the
//   console: that they are coarse, and that a quad is lanes 4k to 4k + 3 with lane 1 at +x and lane 2 at +y.
//
// Arithmetic as the console does it: v_mul_legacy_f32 is mul_legacy (0 times anything is +0),
// v_fma_f32 / v_fmac_f32 / v_fma_mix_f32 is mad (a v_fma_mix_f32 with the factor 1.0, at 0x2480, 0x2498,
// 0x24d8, 0x24e4, 0x269c, 0x279c, 0x27ac, 0x2ba0, 0x2bf0 and 0x2bf8, is the add or subtraction it rounds
// to exactly), v_mad_legacy_f32 is mul_legacy then an add, the clamp modifier is saturate, v_rcp_f32 is
// 1 / x, v_rsq_f32 rsqrt, v_log_f32 log2, v_exp_f32 exp2, v_cvt_* the HLSL conversions, v_min_f32 /
// v_max_f32 min / max; every float value is precise. Where this gives the same value for every input,
// plainer forms are taken:
// - mul_legacy(x, x) is x * x (the two differ only for a zero times an infinity or NaN): the squares in
//   every sum of squares;
// - a finite constant times a value converted from an integer field is the plain product, which is +0
//   where mul_legacy gives +0: 1/255 times a byte (0x1644, 0x1eac-0x1ed8, 0x20dc, 0x20e4, 0x21e4,
//   0x21ec), 2^-24 times the barycentric fields (0x2d0, 0x2e4; at 0x2dc the -0 of a zero field
//   is added to 1.0), 0.5 times the decoded z (never -0) and the rsqrt of a non-zero length (0x30a0, 0x30bc);
// - v_min_f32 / v_max_f32 order -0 below +0, where min / max may not; here no operand is -0: at 0x2978
//   both are sums of squares; at 0x1c80 they are 1.0 or earlier results and an fma with the addend 1.0;
//   at 0x2fc4 they are the blended colour, which starts as to_linear's result (a legacy product or an
//   exp2) and changes only by an fma with itself as the addend.
// The translation's other forms are these: the select around a v_max_f32 of a value with itself and the
// clamp modifier is saturate.
// Strides (4, 16, 12, 48, 8, 1472, 420, 32, 416, 60 bytes) are the console's, as the translation takes them from
// the program's resource list.
//
// Views and loads. Each table's slot is read once from its list, after the tile's word (the lists do not
// change within a dispatch: larp-gpu draw.rs, table_lists); the console loads the descriptors again at
// each use. A dword the console reads twice through one view at one offset is read once: the header's
// first dword of a packed index buffer (0x4d0, 0x578); the decal's dwords 0xb4, 0xbc, 0xc4, 0xc8 and 0xcc
// + P (read in the pass's head and again at 0x2460, 0x24bc, 0x2654 and 0x2684, 0x2b2c and 0x26f8); the
// quantisation base and scale (read per vertex at 0x810, 0xcd0, 0x1140 and 0x850, 0xd10, 0x1180); the
// vertex value, read three times at the triangle's first vertex (v16: 0x1628/0x16b0, 0x1718/0x17a0,
// 0x1808/0x1890), so it is that vertex's value times the sum of the barycentrics. Dwords the console loads
// and never reads (the decal's 0xdc + P in the load at 0x1d44, 0xac + P at 0x1d8c, 0x2c at 0x1f74 and
// 0x3c at 0x1f8c; the material's dword 12 in the load at 0x1fd4; the constants' row 0 z and w at 0x84 and
// 0x34 at 0x194; the view's 0x8c at 0x1da8 and 0x9c at 0x1db0) are not loaded.
//
// Bounds. The clamps that stay are the translation's for this host's view heap of 1,000,000 slots:
// min(word, 999999) on every slot
// read from a table; min(word >> 5, 606782) on a slot the console takes from the heap by address (the
// second clamp to 999999 after it is gone); the t253 index. A byte offset the code does not bound keeps the
// translation's wrap test and bound (at()): the tile's word and masks (the group plus Other(260)), the
// records at a loaded index (views, decals, materials, rec180), vertex data at a loaded index. Removed:
// - the bound on the read of a table's list (its offset is below 2^29 by its arithmetic);
// - the wrap test and the bound (near()) where the offset is below 2^28: the constants (0x08 .. 0x50 and
//   0x134 .. 0x6c4), objects at (vis.y & 0xffff) - 1 times 12 (0x1c4), instances at vis.y >> 16 times 48
//   (0x1c0), the key's view at a 16-bit key times 8 (0x318), rec20 at a 16-bit index times 416 (0x33c),
//   the vertex layout words (0, 4, 8, 96, 112), a packed index buffer's header (0), triangle dword
//   (0x4f4-0x500, below 2^22) and group (0x54c, below 2^15 + 12). Where the low half of vis.y is 0 the
//   object index is 2^32 - 1, past the view's records: the console's three loads of it give 0 and so does
//   this file, without a load;
// - the wrap test (capped()) on a packed buffer's index dwords, whose offset is masked below 2^31 (0x620,
//   0x694, 0x708); the bound stays;
// - the element bound on a typed index buffer: 3 tri + 2 < 2^21 (tri < 2^19 at 0x2c8, 0x3d0).
//
// Not reproduced, as in the translation: the console buffer views' bound on an element index (idxen
// against num_records; here a raw view's size bounds the bytes); v_rcp_f32, v_rsq_f32, v_sqrt_f32,
// v_log_f32, v_exp_f32 and the float-to-int conversions are the host's, which may differ from the
// console's in the last bits and out of range; the host's sampler computes its level from the gradients
// its own way.
//
// Names are from what the console code does with each value; what the title calls them is not known.

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[3]; };

// The lists of host view slots view tables are read through (README "Descriptors").
ByteAddressBuffer table_lists : register(t252, space1);
// The bytes (0, 4, 8 or 12) by which the raw view at each host view heap slot begins before the
// console's view (larp_shader::emit::SLOT_SHIFTS): added to every byte offset through a view from
// the heap, except where the sum passes 2^32, as the translation does.
ByteAddressBuffer view_shifts : register(t253, space1);
// The console's immediate sampler (s[0:3] = 0x92, 0x00c00000, 0x14500000, 0 at every sample).
SamplerState decal_sampler : register(s0, space0);

static const uint TITLE_SLOTS_END = TITLE_LIMIT;  // the null slot that ends the title's slots
static const uint MAX_BYTE = 2147483584u;     // the translation's bound on a raw byte offset

// The view slot of the descriptor at byte `b` of a table (`table` its user-data dword). The list's offset
// is below 2^29 by its arithmetic; the list's view bounds it.
uint table_entry(uint table, uint b) { return table_lists.Load(((table + b) >> 5u) << 2u); }
uint table_slot(uint table, uint b) { return min(table_entry(table, b), NULL_SLOT); }
// The view slot of the descriptor the console loads from the resource heap at byte `b` (s[6:7] + b).
uint heap_slot(uint b) { return min(b >> 5u, TITLE_SLOTS_END); }

// A byte offset through the raw view at `slot`, moved by the view's shift (t253). at(): an offset the
// console code does not bound: the sum's wrap past 2^32 tested and the offset bounded, as the translation
// does. capped(): one below 2^31 (a mask), which cannot wrap: bounded only. near(): one the code bounds
// below 2^28 by its arithmetic (each use says where), which neither wraps nor passes the bound: neither.
uint view_shift(uint slot) { return view_shifts.Load(min(slot, 2097151u) * 4u); }
uint shifted(uint slot, uint off) { uint s = view_shift(slot); uint b = off + s; return b < s ? off : b; }
uint at(uint slot, uint off) { return min(shifted(slot, off), MAX_BYTE); }
uint capped(uint slot, uint off) { return min(off + view_shift(slot), MAX_BYTE); }
uint near(uint slot, uint off) { return off + view_shift(slot); }

ByteAddressBuffer srv(uint i) { ByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }
ByteAddressBuffer srv_nu(uint i) { ByteAddressBuffer r = ResourceDescriptorHeap[NonUniformResourceIndex(i)]; return r; }
RWByteAddressBuffer uav(uint i) { RWByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }
Buffer<float4> typed_nu(uint i) { Buffer<float4> r = ResourceDescriptorHeap[NonUniformResourceIndex(i)]; return r; }
Texture2D<float4> tex(uint i) { Texture2D<float4> r = ResourceDescriptorHeap[i]; return r; }
RWTexture2D<float4> rwtex(uint i) { RWTexture2D<float4> r = ResourceDescriptorHeap[i]; return r; }

// A table's constant view, by its dword of the table's list (t252): with the top bit set its constants
// lie in the heap view at the offset in its low bits times 16; otherwise the dword is the slot of a raw
// view that begins at them. Row `row` of them (16 bytes).
uint2 table_cbv(uint e, uint row)
{
    bool placed = (e >> 31u) != 0u;
    ByteAddressBuffer b = ResourceDescriptorHeap[min(placed ? HEAP_VIEW_SLOT : e, NULL_SLOT)];
    return b.Load2((placed ? (e << 4u) : 0u) + (row << 4u));   // .x, .y: the only dwords read of each row
}

// The user-data tables (dwords 4 and 5).
static uint table0, table1;

// Raw reads through a view at a slot.
uint ld(uint slot, uint off) { return srv(slot).Load(at(slot, off)); }
uint2 ld2(uint slot, uint off) { return srv(slot).Load2(at(slot, off)); }
uint3 ld3(uint slot, uint off) { return srv(slot).Load3(at(slot, off)); }
uint4 ld4(uint slot, uint off) { return srv(slot).Load4(at(slot, off)); }
uint ld_rw(uint slot, uint off) { return uav(slot).Load(at(slot, off)); }
uint4 ld4_rw(uint slot, uint off) { return uav(slot).Load4(at(slot, off)); }
uint ldn(uint slot, uint off) { return srv(slot).Load(near(slot, off)); }
uint ldn_rw(uint slot, uint off) { return uav(slot).Load(near(slot, off)); }
// A dword of a buffer view the console reads with s_buffer_load at a constant offset (a raw view here).
float ldf(uint slot, uint off) { return asfloat(srv(slot).Load(near(slot, off))); }

// The table views the code reads (byte offsets in their table).
static const uint T0_REC20 = 32u, T0_REC180 = 384u, T0_DECALS = 544u, T0_CB2 = 736u, T0_MATS = 768u;
static const uint T0_KEYVIEWS = 960u, T0_VIEWS = 1280u, T0_INSTANCES = 1376u, T0_BOXES = 1888u;
static const uint T0_DEPTH = 2368u, T0_OBJECTS = 3456u;
static const uint T1_CONSTS = 64u, T1_VIS = 96u, T1_TILEMASKS = 128u, T1_TILES = 160u, T1_GB_C0 = 192u;
static const uint T1_GB_E0 = 224u, T1_GB_100 = 256u, T1_GB_120 = 288u, T1_GB_140 = 320u, T1_GB_160 = 352u;
static const uint T1_CBV = 416u;

// The slots of those views, each read once from its table's list (main, after the tile's word); the
// constant view's dword of table 1's list likewise.
static uint s_rec20, s_rec180, s_decals, s_cb2, s_mats, s_keyviews, s_views, s_instances, s_boxes, s_depth, s_objects;
static uint s_consts, s_vis, s_tilemasks, s_tiles, s_gb_c0, s_gb_e0, s_gb_100, s_gb_120, s_gb_140, s_gb_160, s_cbv;

float mul_legacy(float a, float b) { precise float p = a * b; return (a == 0.0f || b == 0.0f) ? 0.0f : p; }
float f16lo(uint w) { return f16tof32(w & 0xffffu); }
float f16hi(uint w) { return f16tof32(w >> 16u); }
float ubyte(uint w, uint k) { return float((w >> (8u * k)) & 0xffu); }   // v_cvt_f32_ubyte<k>

static const float K255 = asfloat(0x3b808081u);   // 1 / 255
static const float K4095 = asfloat(0x3a000801u);  // 2 / 4095

// ---------------------------------------------------------------------------------------------------
// The triangle (as in c4183d3cbee28e8e: 0x384-0x76c and the vertex fetches 0x770-0x1540 here).

// The three vertex indices of triangle `tri` of the object whose index descriptor is `w0`.
uint3 triangle_indices(uint w0, uint tri)
{
    uint s = heap_slot(w0 << 5u);
    if (int(w0) >= 0) {
        // 0x3c8-0x4a4: a typed index buffer, three entries a triangle.
        Buffer<float4> ib = typed_nu(s);
        uint i = 3u * tri; // v_mul_u32_u24 (0x3d0); tri < 2^19 (0x2c8), so i + 2 < 2^21
        return uint3(asuint(ib.Load(i).x), asuint(ib.Load(i + 1u).x), asuint(ib.Load(i + 2u).x));
    }
    // 0x4a8-0x76c: a packed buffer: a header, a dword per triangle (its group and three 7-bit offsets),
    // per group a base, and 16-bit indices.
    // Offsets: the header's 0; the triangle's dword below 2^22 (0x4f4-0x500: 0x1ffffc + 4 tri); the
    // group's below 2^15 + 12 (0x54c); the indices' below 2^31 by their mask (0x620, 0x694, 0x708).
    // The header's first dword, read at 0x4d0 and again at 0x578, is read once.
    ByteAddressBuffer b = srv_nu(s);
    uint2 h0 = b.Load2(near(s, 0u));
    uint e = b.Load(near(s, (((h0.x << 4u) & 0x1ffff0u) | 12u) + (tri << 2u)));
    uint2 h1 = b.Load2(near(s, ((e >> 17u) & 0x7ff0u) + 12u));
    uint base = (((h0.x << 4u) & 0x1ffff0u) | 12u) + (h0.y << 2u) + ((((h1.x << 2u) & 0x10000u) | (h1.y & 0xffffu)) << 1u);
    uint3 off = base + uint3((e << 1u) & 0xfeu, (e >> 6u) & 0xfeu, (e >> 13u) & 0xfeu);
    uint3 idx;
    [unroll] for (uint k = 0u; k < 3u; k++) {
        uint w = b.Load(capped(s, off[k] & 0x7ffffffcu));
        idx[k] = ((off[k] >> 1u) & 1u) == 1u ? (w >> 16u) : (w & 0xffffu);
    }
    return idx;
}

// The vertex layout of the object whose vertex descriptor is `w1`: words at bytes 0 (positions), 4 (the
// vertex value) and 8 (normals), each a format in bits 0-4, a stride ((w >> 3) & 60) and an offset
// ((w >> 7) & 0x1fffffc); for quantised positions a base (96), an axis order (108) and a scale (112).
struct Vertices
{
    uint slot;
    uint pos_word, val_word, nrm_word;
    float3 qbase; uint qorder; float3 qscale;
};

uint vertex_offset(uint w, uint i) { return ((w >> 3u) & 60u) * i + ((w >> 7u) & 0x1fffffcu); }

// 0x7a0-0x9d4 (vertex 0; 0xc84-0xe84, 0x10ec-0x12ec the others): format 3, three floats; format 2, 64 bits
// quantised (24, 24, 16), each a mad of the base and scale, the axes ordered by `qorder`, then reversed;
// any other format, zero.
float3 vertex_position(Vertices v, uint i)
{
    uint fmt = v.pos_word & 31u;
    uint off = vertex_offset(v.pos_word, i);
    ByteAddressBuffer b = srv_nu(v.slot);
    if (fmt == 3u) return asfloat(b.Load3(at(v.slot, off)));
    if (fmt != 2u) return float3(0.0f, 0.0f, 0.0f);
    uint2 r = b.Load2(at(v.slot, off));
    precise float x = mad(float(r.x >> 8u), v.qscale.x, v.qbase.x);
    precise float y = mad(float((r.x & 0xffu) | ((r.y & 0xffffu) << 8u)), v.qscale.y, v.qbase.y); // v_perm_b32 0x0c060500
    precise float z = mad(float(r.y >> 16u), v.qscale.z, v.qbase.z);
    precise float3 p = float3(x, y, z);
    if (v.qorder == 1u) p = float3(x, z, y);
    else if (v.qorder != 0u) p = float3(z, y, x);
    return p.zyx;
}

// Octahedral decode of x, y in [-1, 1], normalised (0xaa0-0xb28 and the like).
float3 octahedral(precise float x, precise float y)
{
    precise float z = (1.0f - abs(x)) - abs(y);
    precise float t = saturate(-z);
    precise float y2 = ((0.0f <= y) ? -t : t) + y;
    precise float x2 = ((0.0f <= x) ? -t : t) + x;
    precise float l = mad(z, z, mad(x2, x2, y2 * y2));
    precise float r = rsqrt(l);
    precise float3 n = float3(mul_legacy(x2, r), mul_legacy(y2, r), mul_legacy(r, z));
    return n;
}

// 0x9d8-0xc80 (vertex 0; 0xe88-0x10e8, 0x12f0-0x1540 the others): format 1, octahedral from 10:10 bits (the
// dword negative) or 8:8; format 7, three 10-bit signed-normalised; any other format, zero.
float3 vertex_normal(Vertices v, uint i)
{
    uint fmt = v.nrm_word & 31u;
    if (fmt != 1u && fmt != 7u) return float3(0.0f, 0.0f, 0.0f);
    uint n = srv_nu(v.slot).Load(at(v.slot, vertex_offset(v.nrm_word, i)));
    const float k10 = asfloat(0x3b002008u); // 2 / 1023
    const float k8 = asfloat(0x3c008081u);  // 2 / 255
    if (fmt == 7u) {
        precise float3 r = float3(mad(k10, float(n & 0x3ffu), -1.0f), mad(k10, float((n >> 10u) & 0x3ffu), -1.0f),
                                  mad(k10, float((n >> 20u) & 0x3ffu), -1.0f));
        return r;
    }
    if (int(n) < 0)
        return octahedral(mad(k10, float(n & 0x3ffu), -1.0f), mad(k10, float((n >> 10u) & 0x3ffu), -1.0f));
    return octahedral(mad(k8, float(n & 0xffu), -1.0f), mad(k8, float((n >> 8u) & 0xffu), -1.0f));
}

// 0x15b8-0x18a4: the vertex value: format 6, byte 3 / 255; format 4, the float 12 bytes on; else zero.
float vertex_value(Vertices v, uint i)
{
    uint fmt = v.val_word & 31u;
    uint off = vertex_offset(v.val_word, i);
    if (fmt == 6u) return K255 * float(srv_nu(v.slot).Load(at(v.slot, off)) >> 24u);
    if (fmt == 4u) return asfloat(srv_nu(v.slot).Load(at(v.slot, off + 12u)));
    return 0.0f;
}

// ---------------------------------------------------------------------------------------------------
// Group memory.

static const uint INSIDE = 1u;    // the lane's pixel is inside the target (0xc8)
static const uint HAS_POS = 2u;   // the lane computed its position (0x1544)
static const uint HAS_VIEW = 4u;  // the lane computed its view vector (0x35c)
static const uint LIVE = 8u;      // the lane enters the decal loop (passed 0x18b8)

groupshared float3 lane_pos[64];    // v17, v18, v19 before the loop
groupshared float3 lane_view[64];   // v7, v6, v5
groupshared float3 lane_turned[64]; // v19, v20, v18 after 0x2e68
groupshared uint3 lane_key[64];     // v8, v11, v9: the view, the mask set, the decal part
groupshared uint lane_flags[64];

float3 quad_pos(uint j, float3 own) { return (lane_flags[j] & HAS_POS) != 0u ? lane_pos[j] : own; }
float3 quad_view(uint j, float3 own) { return (lane_flags[j] & HAS_VIEW) != 0u ? lane_view[j] : own; }
float3 quad_turned(uint j, float3 own) { return (lane_flags[j] & LIVE) != 0u ? lane_turned[j] : own; }

uint word_of(uint4 m, uint w) { return w == 3u ? m.w : w == 2u ? m.z : w == 1u ? m.y : m.x; }

// ---------------------------------------------------------------------------------------------------
// The decal loop.

// What the loop takes from the first lane in it (0x1a40-0x1b28): the same for every thread.
struct Common
{
    uint view;         // s63
    uint part_off;     // s71: 0x5c times the decal part
    uint mask_off;     // s10: 0xc0 + 4 times the mask set
    float onepart;     // s72: 1 unless the decal part is 1
    uint first_decal;  // s64
    bool all_in;       // s[52:53] = EXEC: every pixel inside the target is in the loop
};

// What the loop reads of the pixel, made before it.
struct Pixel
{
    float3 pos;        // v17, v18, v19
    float3 pdx, pdy;   // 0x1f94-0x1fc0: pos + (quad lane 1 - lane 0), pos + (lane 2 - lane 0)
    float3 qdx, qdy;   // 0x28a4-0x28c4: the view vector's lane 1 - lane 0 and lane 2 - lane 0
    float3 nv;         // v2, v3, v4: the visibility texel's normal
    float3 ng;         // v26, v29, v33: the interpolated normal, normalised
    float3 rc;         // v32, v31, v30: 1 / the record's three floats
    float3 dc;         // v37, v36, v34: the colour less rc
    uint quad;         // the thread's quad lane 0
};

// What the loop blends (0x1c38-0x1c94).
struct Blend
{
    float3 col;   // v12, v13, v14
    float k67;    // v35
    float a20;    // v9
    float a11;    // v8
    float k42;    // v28
    float m33;    // v27
    float3 n;     // v10, v21, v11
    float k30;    // v23
};

// The decal's projection (0x1fc8-0x2104): origin O, axes A and B, scales R.z and R.w.
struct Projection { float3 o, a, b; float rz, rw; };

// The decal coordinates u, v (clamped) at a point (0x2028-0x2098).
float2 project(Projection m, float3 p)
{
    precise float rx = p.x - m.o.x, ry = p.y - m.o.y, rz = p.z - m.o.z;
    precise float da = mad(m.a.z, rz, mad(m.a.x, rx, mul_legacy(m.a.y, ry)));
    precise float db = mad(m.b.z, -rz, -mad(m.b.x, rx, mul_legacy(m.b.y, ry)));
    precise float2 uv = float2(saturate(mul_legacy(da, m.rz)), saturate(mul_legacy(m.rw, db)));
    return uv;
}

// A texture coordinate from u, v: (scale.x (u + offset.x), scale.y (v + offset.y)).
float2 coord(float2 uv, float2 off, float2 scale)
{
    precise float2 c = float2(mul_legacy(scale.x, uv.x + off.x), mul_legacy(scale.y, uv.y + off.y));
    return c;
}

// The decal's box (0x1e58-0x1ef4): its centre and the inverse of its radius; the test, at any position.
struct Box { float3 c; float inv; };
float box_d2(Box bx, float3 p)
{
    precise float sy = mul_legacy(p.y - bx.c.y, bx.inv);
    precise float sx = mul_legacy(p.x - bx.c.x, bx.inv);
    precise float sz = mul_legacy(p.z - bx.c.z, bx.inv);
    precise float d2 = mad(sz, sz, mad(sx, sx, sy * sy));   // v42
    return d2;
}

// The quad's lanes 0, 1, 2 in a uniform loop, for one decal: whether each is in the loop, and its u, v
// there (a lane in the loop, inside the decal's box or not, gives the coordinate at its own position;
// one outside the target gives the reading thread's own coordinate).
struct QuadUV { bool i0, i1, i2; float2 l0, l1, l2; };

bool quad_live(uint j) { return (lane_flags[j] & LIVE) != 0u; }
float2 quad_uv(Projection m, uint j, float2 own) { return quad_live(j) ? project(m, lane_pos[j]) : own; }

float2 quad_coord(bool live, float2 uv, float2 own, float2 off, float2 scale)
{
    return live ? coord(uv, off, scale) : own;
}

// A sample of a decal texture (descriptor word `w`, the console's heap byte w << 5) at the coordinate the
// lane computed from (u, v): with the quad's coarse derivatives in a uniform loop, at level 0 in another.
float4 decal_sample(uint w, float2 uv, float2 off, float2 scale, bool uniform_loop, QuadUV q)
{
    Texture2D<float4> t = tex(heap_slot(w << 5u));
    precise float2 c = coord(uv, off, scale);
    [branch] if (uniform_loop) {
        precise float2 c0 = quad_coord(q.i0, q.l0, c, off, scale);
        precise float2 gx = quad_coord(q.i1, q.l1, c, off, scale) - c0;
        precise float2 gy = quad_coord(q.i2, q.l2, c, off, scale) - c0;
        return t.SampleGrad(decal_sampler, c, gx, gy);
    }
    return t.SampleLevel(decal_sampler, c, 0.0f);
}

// 0x1ce8-0x2c90: decal `d` at the pixel; blends into `acc` when the decal's box holds the position.
void apply_decal(Common g, Pixel p, uint d, inout Blend acc)
{
    uint vr = g.view * 1472u, dr = d * 420u, P = g.part_off;

    // 0x1ce8-0x1e54: the decal's words and its box (scalar loads: the same for every lane).
    precise float3 origin = asfloat(ld3(s_views, vr + 128u));   // s0, s1, s2
    precise float3 extent = asfloat(ld3(s_views, vr + 144u));   // s16, s17, s18
    float d0 = asfloat(ld(s_decals, dr));                       // s2 at 0x1d3c
    uint3 wd0 = ld3(s_decals, dr + 0xd0u + P);                   // s32, s33, s34 (s35 is not read)
    uint3 wa0 = ld3(s_decals, dr + 0xa0u + P);                   // s28, s29, s30
    uint4 wb0 = ld4(s_decals, dr + 0xb0u + P);                   // s8, s9, s10, s11
    uint4 wc0 = ld4(s_decals, dr + 0xc0u + P);                   // s12, s13, s14, s15
    precise float scale = asfloat(ld(s_decals, dr + 12u));       // s35 at 0x1da0
    uint box = asuint(tex(s_boxes).Load(int3(int(d0), int(g.view), 0)).x);   // 0x1d80

    precise float f70l = f16lo(wd0.y);                                  // s87 (v54 at 0x1d70)
    precise float f70h = f16hi(wd0.y);                                  // s90
    precise float f69h = f16hi(wd0.x);                                  // s88 (v65 at 0x1e2c)
    precise float g0 = f16lo(wb0.z);                                    // s93
    precise float h0 = f16lo(wb0.x);                                    // v71
    precise float g3 = f16hi(wb0.w);                                    // v70
    precise float f75l = f16lo(wc0.y);                                  // s92
    precise float f77h = f16hi(wc0.w);                                  // s89
    precise float f77l = f16lo(wc0.w);                                  // v38
    precise float inv = 1.0f / mad(f16lo(wc0.x), scale, 0.0f);          // v_fma_mix_f32, v_rcp_f32: v68
    precise float cell_x = mul_legacy(asfloat(0x3a001002u), extent.x);  // 1 / 2047: v55
    precise float cell_z = mul_legacy(asfloat(0x3a001002u), extent.z);  // v61
    precise float cell_y = mul_legacy(asfloat(0x3a802008u), extent.y);  // 1 / 1023: v39
    precise float by = float((box >> 11u) & 0x3ffu) + 0.5f;
    precise float bx = float(box >> 21u) + 0.5f;
    precise float bz = float(box & 0x7ffu) + 0.5f;
    precise float cy = mad(cell_y, by, origin.y);                       // v56
    precise float cx = mad(cell_x, bx, origin.x);                       // v55
    precise float cz = mad(cell_z, bz, origin.z);                       // v54
    precise float d8b0 = K255 * ubyte(wd0.z, 0u);            // v39
    precise float d8b1 = K255 * ubyte(wd0.z, 1u);            // v40
    precise float d8b2 = K255 * ubyte(wd0.z, 2u);            // v41
    precise float d8b3 = K255 * ubyte(wd0.z, 3u);            // s91
    Box bxs; bxs.c = float3(cx, cy, cz); bxs.inv = inv;

    // 0x1ef8: the box test, per lane.
    precise float d2 = box_d2(bxs, p.pos);
    if (!(1.0f > d2)) return;

    // 0x1f00-0x2110: the projection, u, v and their changes to the quad's neighbours.
    uint mat = ld(s_decals, dr + 0x90u + P);                      // s36
    precise float3 A = asfloat(ld3(s_decals, dr + 32u));         // s16, s17, s18
    precise float4 R = asfloat(ld4(s_decals, dr + 0xdcu + P));    // s0 .. s3
    precise float3 B = asfloat(ld3(s_decals, dr + 48u));          // s44, s45, s46
    uint mr = mat * 32u;
    uint3 m0_ = ld3(s_mats, mr);                                  // s40, s41, s42 (s43 is not read)
    uint4 m16_ = ld4(s_mats, mr + 16u);                           // s36 .. s39
    uint w93 = ld(s_decals, dr + 0x98u + P);                      // s19
    precise float oy_ = mad(R.x, B.y, mad(-R.y, A.y, cy));
    precise float ox_ = mad(R.x, B.x, mad(-R.y, A.x, cx));
    precise float oz_ = mad(R.x, B.z, mad(-R.y, A.z, cz));
    Projection pr;
    pr.o = float3(ox_, oy_, oz_); pr.a = A; pr.b = B; pr.rz = R.z; pr.rw = R.w;
    precise float2 uv = project(pr, p.pos);                            // v56, v55
    precise float ex_x = p.pdx.x - ox_, ex_y = p.pdx.y - oy_, ex_z = p.pdx.z - oz_;
    precise float ey_x = p.pdy.x - ox_, ey_y = p.pdy.y - oy_, ey_z = p.pdy.z - oz_;
    precise float dax = mad(A.z, ex_z, mad(A.x, ex_x, mul_legacy(A.y, ex_y)));   // v53
    precise float dbx = mad(B.z, ex_z, mad(B.x, ex_x, mul_legacy(B.y, ex_y)));   // v43
    precise float day = mad(A.z, ey_z, mad(A.x, ey_x, mul_legacy(A.y, ey_y)));   // v52
    precise float dby = mad(B.z, ey_z, mad(B.x, ey_x, mul_legacy(B.y, ey_y)));   // v44
    precise float dux = mad(dax, R.z, -uv.x);    // v49
    precise float dvx = mad(-R.w, dbx, -uv.y);   // v50
    precise float duy = mad(day, R.z, -uv.x);    // v52
    precise float dvy = mad(-R.w, dby, -uv.y);   // v51

    QuadUV q;
    q.i0 = false; q.i1 = false; q.i2 = false; q.l0 = uv; q.l1 = uv; q.l2 = uv;
    [branch] if (g.all_in) {
        q.i0 = quad_live(p.quad); q.i1 = quad_live(p.quad + 1u); q.i2 = quad_live(p.quad + 2u);
        q.l0 = quad_uv(pr, p.quad, uv); q.l1 = quad_uv(pr, p.quad + 1u, uv); q.l2 = quad_uv(pr, p.quad + 2u, uv);
    }

    // 0x2048-0x2148, 0x2190-0x21a8: the colour.
    uint m24 = m16_.z, m28 = m16_.w;
    uint n93 = w93 & 0xffu, n24 = m24 & 31u;
    precise float2 off1 = float2(float(n93 & ((1u << n24) - 1u)), float(n93 >> n24));   // v46, v45
    precise float2 sc1 = float2(K255 * ubyte(m24, 2u), K255 * ubyte(m24, 3u));  // v48, v47
    precise float4 t1 = decal_sample(m0_.x, uv, off1, sc1, g.all_in, q);   // v45 .. v48

    // 0x21bc-0x2500: two masks, from the material's second texture at three places of an atlas.
    bool atlas = (ld(s_decals, dr + 0x94u + P) & 1u) == 0u;     // s[56:57]
    uint n28 = m28 & 31u, mask28 = (1u << n28) - 1u;                    // s39, s95 (s_bfm_b32)
    precise float2 sc2 = float2(K255 * ubyte(m28, 2u), K255 * ubyte(m28, 3u));  // v68, v67
    precise float ma = t1.w;   // v53
    if (atlas) {
        uint b = (w93 >> 8u) & 0xffu;
        ma = decal_sample(m16_.x, uv, float2(float(b & mask28), float(b >> n28)), sc2, g.all_in, q).x;
    }
    uint b2_ = (w93 >> 16u) & 0xffu;
    precise float t3 = decal_sample(m16_.x, uv, float2(float(b2_ & mask28), float(b2_ >> n28)), sc2, g.all_in, q).x;   // v66
    precise float h1 = f16hi(wb0.x), h2 = f16lo(wb0.y);   // s84; dword 0xb4 + P, read again at 0x2460
    ma = saturate(mul_legacy((-1.0f + h0) + ma, 1.0f / h0));
    ma = saturate(mul_legacy(ma - h1, 1.0f / (h2 - h1)));
    precise float mb = 1.0f;   // v54
    if (!(g3 == 0.0f)) {       // v_cmp_eq_f32, s_cbranch_vccnz: skipped when g3 is 0
        precise float g1 = f16hi(wb0.z), g2 = f16lo(wb0.w);   // s83; dword 0xbc + P, read again at 0x24bc
        mb = saturate(mul_legacy((g0 + -1.0f) + t3, 1.0f / g0));
        mb = saturate(mul_legacy(mb - g1, 1.0f / (g2 - g1)));
    }
    precise float am = mul_legacy(mb, ma);   // v53 from 0x24f8
    precise float mc = t1.w;                 // v54 from 0x24fc
    if (atlas) {
        uint b = w93 >> 24u;
        mc = decal_sample(m16_.x, uv, float2(float(b & mask28), float(b >> n28)), sc2, g.all_in, q).x;
    }

    // 0x2648-0x270c.
    precise float f75 = f75l;    // dword 0xc4 + P, read again at 0x2654
    precise float e93 = mad(asfloat(0x3f733333u), f75, 0.0f);
    precise float fe = 1.0f;   // v55
    if (!(f75l <= e93))        // v_cmp_le_f32, s_cbranch_vccnz: skipped when f75l <= e93
        fe = saturate(mul_legacy(f75 - mc, 1.0f / mad(asfloat(0x3d4cccd0u), f75, 0.0f)));
    precise float3 E = asfloat(ld3(s_decals, dr + 16u));         // s0, s1, s2
    uint flags28 = ld(s_decals, dr + 28u);                        // s3
    precise float fe2 = mad(-fe, f77h, 1.0f);                           // v55
    precise float ww = f77l;                                            // v38
    if ((flags28 & 8u) != 0u)
        ww = mad(asfloat(ld(s_views, vr + g.mask_off)), f77l, 0.0f);   // dword 0xcc + P, read again

    // 0x2710-0x2814: two two-channel textures.
    precise float2 t5 = decal_sample(m0_.z, uv, off1, sc1, g.all_in, q).xy;   // v56, v57
    precise float s77 = saturate(f16lo(wa0.z) + t5.x);
    precise float s73 = saturate(f16hi(wa0.z) + t5.y);
    precise float2 t6 = decal_sample(m0_.y, uv, off1, sc1, g.all_in, q).xy;   // v58, v59

    // 0x2868-0x2ac0: the decal's normal in the tangent frame.
    precise float ny = mad(t6.y, 2.0f, -1.0f);   // v59
    precise float r83 = d2 + asfloat(0xbf266666u);   // - 0.65
    precise float r81 = mad(t1.w, f16hi(wb0.y), 0.0f);
    r83 = saturate(mul_legacy(asfloat(0x4036db6eu), -r83) + 1.0f);   // v_mad_legacy_f32 clamp
    r81 = mul_legacy(r81, am);
    r81 = mul_legacy(r81, r83);                                       // v42
    precise float xx = p.qdx.x, xy = p.qdx.y, xz = p.qdx.z;   // v62, v65, v60
    precise float yx = p.qdy.x, yy = p.qdy.y, yz = p.qdy.z;   // v63, v67, v61
    precise float t103 = mul_legacy(xz, p.nv.z);
    precise float t106 = mul_legacy(yx, p.nv.x);
    precise float t107 = mul_legacy(xx, p.nv.y);
    precise float t108 = mul_legacy(yy, p.nv.z);
    precise float c83 = mad(xx, p.nv.x, -t103);
    precise float c106 = mad(yz, p.nv.z, -t106);
    precise float t100 = mul_legacy(yz, p.nv.y);
    precise float u107 = mul_legacy(c83, duy);
    precise float u83 = mul_legacy(c83, dvy);
    precise float c104 = mad(xy, p.nv.z, -t107);
    t103 = mul_legacy(xy, p.nv.x);
    precise float c101 = mad(yx, p.nv.y, -t108);
    u107 = mad(c106, dux, u107);
    u83 = mad(c106, dvx, u83);
    precise float c100 = mad(yy, p.nv.x, -t100);
    precise float c96 = mad(xz, p.nv.y, -t103);
    precise float u104 = mul_legacy(c104, dvy);
    precise float u103 = mul_legacy(c104, duy);
    precise float u87 = mul_legacy(c96, duy);
    precise float u86 = mul_legacy(c96, dvy);
    u103 = mad(c101, dux, u103);
    precise float l101 = u107 * u107;
    u104 = mad(c101, dvx, u104);
    precise float l96 = u83 * u83;
    u86 = mad(c100, dvx, u86);
    u87 = mad(c100, dux, u87);
    l101 = mad(u103, u103, l101);
    precise float r110 = mad(-ny, ny, 1.0f);
    l96 = mad(u104, u104, l96);
    precise float nx = mad(t6.x, 2.0f, -1.0f);   // v50
    precise float r69 = mad(ny, f16lo(wd0.x), 0.0f);
    l101 = mad(u87, u87, l101);
    l96 = mad(u86, u86, l96);
    r110 = mad(-nx, nx, r110);
    precise float r109 = mad(nx, f16lo(wd0.x), 0.0f);
    precise float lmax = max(l101, l96);
    precise float r102 = max(asfloat(0x38d1b717u), r110);
    precise float v85 = mul_legacy(u107, r109);
    precise float v100 = mul_legacy(u103, r109);
    precise float v102 = mul_legacy(u87, r109);
    precise float v87 = rsqrt(lmax);
    precise float v84 = sqrt(r102);
    if (isinf(v87)) v87 = 0.0f;   // v_cmp_class_f32 0x204
    v84 = mul_legacy(v84, am);
    uint w140 = ld(s_decals, dr + 140u);                          // s16
    v85 = mul_legacy(v85, v87);
    precise float v83 = mul_legacy(v87, u83);
    v84 = max(asfloat(0x38d1b717u), v84);
    precise float v96 = mul_legacy(v100, v87);
    precise float v88 = mul_legacy(v87, u104);
    v85 = mad(r69, v83, v85);
    v100 = mul_legacy(v102, v87);
    v83 = mul_legacy(v87, u86);
    v96 = mad(r69, v88, v96);
    precise float v77 = mul_legacy(E.y, p.ng.y);
    v85 = mad(v84, p.nv.y, v85);
    v100 = mad(r69, v83, v100);
    v96 = mad(v84, p.nv.x, v96);
    v77 = mad(E.x, p.ng.x, v77);
    precise float l69 = v85 * v85;
    v100 = mad(v84, p.nv.z, v100);
    precise float r91 = mad(K255, f16lo(wa0.x), 0.0f);
    precise float r71 = mad(K255, f16hi(wa0.x), 0.0f);
    l69 = mad(v96, v96, l69);
    precise float r94 = mad(K255, f16lo(wa0.y), 0.0f);
    v77 = saturate(mad(E.z, p.ng.z, v77));
    precise float v71 = mul_legacy(r71, t1.y);
    l69 = mad(v100, v100, l69);
    precise float v103 = mul_legacy(r91, t1.x);
    precise float v69 = saturate(v77 + v77);
    precise float fb0 = ubyte(w140, 0u), fb1 = ubyte(w140, 1u), fb2 = ubyte(w140, 2u);
    precise float v73 = mul_legacy(r94, t1.z);
    l69 = rsqrt(l69);
    v69 = mul_legacy(r81, v69);
    precise float v52 = mad(-v103, fb0, d8b0);
    precise float o99 = mul_legacy(v103, fb0);
    precise float v54 = mad(-v71, fb1, d8b1);
    precise float o90 = mul_legacy(v71, fb1);
    precise float v74 = mad(-v73, fb2, d8b2);
    precise float o89 = mul_legacy(v73, fb2);
    precise float o88 = mad(s73, f16hi(wc0.z), 0.0f);
    precise float o91 = mad(s77, f16hi(wc0.z), 0.0f);
    precise float v50 = mad(v69, f16hi(wc0.z), 0.0f);
    precise float o85 = mul_legacy(v69, ww);
    o89 = mad(v74, d8b3, o89);
    o90 = mad(v54, d8b3, o90);
    o99 = mad(v52, d8b3, o99);
    precise float o84 = mul_legacy(l69, v100);   // v46
    precise float o86 = mul_legacy(l69, v85);    // v47
    precise float o87 = mul_legacy(l69, v96);    // v48

    // 0x2ac4-0x2b9c: a single channel and the weights it gives.
    precise float t7 = decal_sample(m16_.y, uv, off1, sc1, g.all_in, q).x;   // v38
    precise float t7c = 1.0f - t7;
    precise float w52 = mad(asfloat(0x3f733333u), f70h, 0.0f);
    precise float w71 = mad(am, f16hi(wc0.y), 0.0f);
    precise float w72 = mul_legacy(t7c, v50);
    precise float w54 = mad(f16lo(wc0.z), f16hi(wa0.y), 0.0f);   // dword 0xc8 + P, read again at 0x2b2c
    w54 = mul_legacy(w54, v69);
    precise float o59 = mad(-w71, fe2, 1.0f);
    precise float o79 = ((flags28 >> 4u) & 1u) == 1u ? w72 : v50;
    precise float o102 = mul_legacy(w54, t7c);
    precise float w50 = 1.0f;
    if (!(f70h <= w52))        // v_cmp_le_f32, s_cbranch_vccnz: skipped when f70h <= w52
        w50 = saturate(mul_legacy(f70h - mc, 1.0f / mad(asfloat(0x3d4cccd0u), f70h, 0.0f)));

    // 0x2bc0-0x2c74: the colour's weight against the pixel's own colour.
    uint2 w300 = ld2(s_decals, dr + 300u);
    precise float z36 = mad(-w50, f77h, 1.0f);
    z36 = mad(-z36, am, 1.0f);
    precise float z38 = mul_legacy(g.onepart, z36);
    precise float z36b = f69h - f16hi(w300.x);
    precise float z43 = f70l - f16lo(w300.y);
    precise float z40 = mad(z38, z36b, f16hi(w300.x));
    precise float z36c = mad(z38, z43, f16lo(w300.y));
    if (0.0f < z40) {
        precise float lg = mad(z38, p.dc.y, p.rc.y);
        precise float lr = mad(z38, p.dc.x, p.rc.x);
        precise float lb = mad(z38, p.dc.z, p.rc.z);
        precise float zr = 1.0f / z40;
        precise float lum = mul_legacy(asfloat(0x3f372474u), lg);
        lum = mad(asfloat(0x3e59999au), lr, lum);
        lum = saturate(mad(asfloat(0x3d93a92au), lb, lum));
        precise float z38c = 1.0f - z36c;
        zr = saturate(mul_legacy(zr, lum));
        z36c = mad(zr, z38c, z36c);
        o99 = mul_legacy(z36c, o99);
        o90 = mul_legacy(z36c, o90);
        o89 = mul_legacy(z36c, o89);
    }

    // 0x1c38-0x1c94: the blend.
    precise float b36 = o99 - acc.col.x, b38 = o90 - acc.col.y, b40 = o89 - acc.col.z;
    precise float b43 = 1.0f - o102, b45 = 1.0f - o79;
    precise float3 col = acc.col;
    col.x = mad(o102, b36, col.x);
    precise float c36 = o91 - acc.a20;
    col.y = mad(o102, b38, col.y);
    precise float c38 = o88 - acc.a11;
    col.z = mad(o102, b40, col.z);
    precise float c40 = o84 - acc.n.x;
    precise float k67 = mul_legacy(b43, acc.k67);
    precise float a20 = mad(o79, c36, acc.a20);
    precise float c36b = o87 - acc.n.y;
    precise float a11 = mad(o79, c38, acc.a11);
    precise float c38b = o86 - acc.n.z;
    precise float c43 = 1.0f - o85;
    precise float k42 = mul_legacy(b45, acc.k42);
    precise float m33 = min(acc.m33, o59);
    precise float b28 = mad(o85, c36b, acc.n.y);
    precise float b32 = mad(o85, c38b, acc.n.z);
    precise float b27 = mad(o85, c40, acc.n.x);
    precise float k30 = mul_legacy(c43, acc.k30);
    acc.col = col; acc.k67 = k67; acc.a20 = a20; acc.a11 = a11; acc.k42 = k42; acc.m33 = m33;
    acc.n = float3(b27, b28, b32); acc.k30 = k30;
}

// ---------------------------------------------------------------------------------------------------

// sRGB to linear (0x18ec-0x1998) and back (0x30f4-0x31ac).
float to_linear(precise float c)
{
    precise float r;
    if (asfloat(0x3d25aee6u) < c)
        r = exp2(mul_legacy(asfloat(0x4019999au), log2(mul_legacy(asfloat(0x3f72a76fu), c + asfloat(0x3d6147aeu)))));
    else
        r = mul_legacy(asfloat(0x3d9e8391u), c);
    return r;
}
float to_srgb(precise float c)
{
    precise float r;
    if (asfloat(0x3b4d2e1cu) < c)
        r = mad(exp2(mul_legacy(asfloat(0x3ed55555u), log2(c))), asfloat(0x3f870a3du), asfloat(0xbd6147aeu));
    else
        r = mul_legacy(asfloat(0x414eb852u), c);
    return r;
}

[numthreads(64, 1, 1)]
void main(uint3 group_id : SV_GroupID, uint t : SV_GroupIndex)
{
    table0 = ud[1].x; table1 = ud[1].y;

    // 0x2c-0x50: the tile's word, at the group's index in the list.
    uint tile = group_id.x + ud[2].x;   // s8
    s_tiles = table_slot(table1, T1_TILES);
    uint word = ld_rw(s_tiles, tile * 4u);
    if (word == 0xffffffffu) return;

    s_cbv = table_entry(table1, T1_CBV);
    s_consts = table_slot(table1, T1_CONSTS); s_vis = table_slot(table1, T1_VIS);
    s_tilemasks = table_slot(table1, T1_TILEMASKS);
    s_gb_c0 = table_slot(table1, T1_GB_C0); s_gb_e0 = table_slot(table1, T1_GB_E0);
    s_gb_100 = table_slot(table1, T1_GB_100); s_gb_120 = table_slot(table1, T1_GB_120);
    s_gb_140 = table_slot(table1, T1_GB_140); s_gb_160 = table_slot(table1, T1_GB_160);
    s_rec20 = table_slot(table0, T0_REC20); s_rec180 = table_slot(table0, T0_REC180);
    s_decals = table_slot(table0, T0_DECALS); s_cb2 = table_slot(table0, T0_CB2);
    s_mats = table_slot(table0, T0_MATS); s_keyviews = table_slot(table0, T0_KEYVIEWS);
    s_views = table_slot(table0, T0_VIEWS); s_instances = table_slot(table0, T0_INSTANCES);
    s_boxes = table_slot(table0, T0_BOXES); s_depth = table_slot(table0, T0_DEPTH);
    s_objects = table_slot(table0, T0_OBJECTS);

    // 0x54-0xcc: the pixel; a lane whose pixel is outside the target (the constants' c0.x, c0.y) stops.
    uint2 c0 = table_cbv(s_cbv, 0u);
    uint x0 = (word << 3u) & 0x7fff8u, y0 = ((word >> 16u) & 0xffffu) << 3u;
    uint px = ((t >> 1u) & 6u) | (t & 1u) | x0;
    uint py = (y0 << 0u) + (((t >> 3u) & 0x1ffffffeu) | ((t >> 1u) & 1u));
    bool inside = !(c0.x <= px || c0.y <= py);
    uint2 xy = uint2(px, py);

    bool has_view = false, has_pos = false, live = false;
    precise float3 view_vec = 0.0f;   // v7, v6, v5
    precise float3 nv = 0.0f;         // v2, v3, v4
    Pixel p = (Pixel)0;
    uint4 tile_mask = 0u;             // s61, s60, s59, s58
    uint3 key = 0u;                   // v8, v11, v9: the view, the mask set, the decal part
    precise float alpha = 0.0f;       // v20
    precise float4 col = 0.0f;        // v12, v13, v14 (linear), v15
    bool blend_ok = false;            // v16 == 0
    precise float nb_x = 0.0f, nb_y = 0.0f, nb_zz = 0.0f;   // v25, v22, v24

    if (inside) {
        // 0xd0-0x184.
        tile_mask = ld4_rw(s_tilemasks, tile * 16u);
        uint4 vis = asuint(tex(s_vis).Load(int3(px, py, 0)));
        precise float fx = float(px), fy = float(py);
        precise float s40 = ldf(s_consts, 0x4cu), s41 = ldf(s_consts, 0x50u);
        precise float ndc_y = mad(-(fy + fy), s41, 1.0f);    // v7 at 0x14c
        precise float ndc_x = mad(fx + fx, s40, -1.0f);      // v17 at 0x154
        if (vis.y != 0u) {
            // 0x188-0x384.
            uint obj = (vis.y & 0xffffu) - 1u;   // v15
            uint inst = vis.y >> 16u;            // v10
            uint2 c1 = table_cbv(s_cbv, 1u);   // s38, s39
            precise float s8 = ldf(s_consts, 0x08u), s9 = ldf(s_consts, 0x0cu), s10 = ldf(s_consts, 0x10u);
            precise float s11 = ldf(s_consts, 0x14u), s12 = ldf(s_consts, 0x18u), s13 = ldf(s_consts, 0x1cu);
            precise float s14 = ldf(s_consts, 0x20u), s15 = ldf(s_consts, 0x24u);
            precise float s32 = ldf(s_consts, 0x28u), s33 = ldf(s_consts, 0x2cu), s34 = ldf(s_consts, 0x30u);
            precise float s42 = ldf(s_consts, 0x44u), s43 = ldf(s_consts, 0x48u);
            precise float gx = s42 * (s40 * (fx + 0.5f)), gy = s43 * (s41 * (fy + 0.5f));   // v_mul_f32
            nv = octahedral(mad(asfloat(0x3c008081u), float(vis.z >> 24u), -1.0f),
                            mad(asfloat(0x3c008081u), float(vis.w >> 24u), -1.0f));
            // obj * 12 + 8 < 2^20, except where the low half is 0 and obj is 2^32 - 1 (0x1c4): the
            // console's index is then past the view's records and its three loads give 0.
            bool has_obj = (vis.y & 0xffffu) != 0u;
            uint fields = has_obj ? ldn_rw(s_objects, obj * 12u + 8u) : 0u;    // v19
            uint inst28 = ldn(s_instances, inst * 48u + 28u);            // v20; inst < 2^16 (0x1c0)
            uint kword = ldn(s_instances, inst * 48u + 32u) & 0xffffu;   // v10
            precise float depth = tex(s_depth).Load(int3(uint(gx), uint(gy), 0)).x;
            uint mask_set = (fields & c1.x) >> (firstbitlow(c1.x) & 31u);     // v11
            uint part = (fields & c1.y) >> (firstbitlow(c1.y) & 31u);         // v9
            uint view = ldn(s_keyviews, kword * 8u);                     // v8; kword < 2^16 (0x318)
            const float k24 = asfloat(0x33800001u);
            precise float bz = float(vis.z & 0xffffffu), bw = float(vis.w & 0xffffffu);
            precise float b0 = saturate(k24 * bz);                      // v14
            precise float b1 = saturate(k24 * bw);                      // v12
            precise float b2 = saturate(-bz * k24 + 1.0f) - b1;         // v13
            precise float vx = mad(s32, ndc_x, mad(ndc_y, s33, s34));             // v18
            precise float vy = mad(s13, ndc_x, mad(s14, ndc_y, s15));             // v22
            precise float vz = mad(s10, ndc_x, mad(s11, ndc_y, s12));             // v7
            precise float vs = mul_legacy(s8, 1.0f / ((s9 + 1.0f) - depth));      // v16
            view_vec = float3(mul_legacy(vs, vx), mul_legacy(vs, vy), mul_legacy(vs, vz));
            has_view = true;

            if (!(kword == 0u || view == 0xffffffffu || 63u < mask_set)) {
                // 0x38c-0x1544: the triangle's position and normal at the pixel.
                uint w0 = has_obj ? ldn_rw(s_objects, obj * 12u) : 0u;
                uint w1 = has_obj ? ldn_rw(s_objects, obj * 12u + 4u) : 0u;
                uint3 idx = triangle_indices(w0, vis.x & 0x7ffffu);
                Vertices v;
                v.slot = heap_slot(w1 << 5u);
                ByteAddressBuffer vb = srv_nu(v.slot);
                v.pos_word = vb.Load(near(v.slot, 0u));
                v.val_word = vb.Load(near(v.slot, 4u));
                v.nrm_word = vb.Load(near(v.slot, 8u));
                v.qbase = 0.0f; v.qorder = 0u; v.qscale = 0.0f;
                if ((v.pos_word & 31u) == 2u) {
                    uint4 qw = vb.Load4(near(v.slot, 96u));
                    v.qbase = asfloat(qw.xyz); v.qorder = qw.w;
                    v.qscale = asfloat(vb.Load3(near(v.slot, 112u)));
                }
                float3 p0 = vertex_position(v, idx.x), p1 = vertex_position(v, idx.y), p2 = vertex_position(v, idx.z);
                float3 n0 = vertex_normal(v, idx.x), n1 = vertex_normal(v, idx.y), n2 = vertex_normal(v, idx.z);
                precise float3 pos, nrm;   // v17, v18, v19; v21, v25, v22
                [unroll] for (uint c = 0u; c < 3u; c++) {
                    pos[c] = mad(p2[c], b2, mad(p1[c], b1, mul_legacy(p0[c], b0)));
                    nrm[c] = mad(n2[c], b2, mad(n1[c], b1, mul_legacy(n0[c], b0)));
                }
                p.pos = pos;
                has_pos = true;
                // 0x1590-0x18b4: the vertex value, at the first vertex three times.
                // The console reads it three times (0x1628/0x16b0, 0x1718/0x17a0, 0x1808/0x1890), each at v16.
                float a0 = vertex_value(v, idx.x);
                alpha = mad(a0, b2, mad(a0, b1, mul_legacy(a0, b0)));

                if (0.0f < alpha) {
                    live = true;
                    key = uint3(view, mask_set, part);
                    // 0x18c0-0x1a0c: the target's colour and the material byte in its w.
                    precise float4 c = rwtex(s_gb_160)[xy];
                    uint m = uint(mul_legacy(asfloat(0x437f0000u), c.w));
                    col = float4(to_linear(c.x), to_linear(c.y), to_linear(c.z), c.w);
                    uint m5 = m & 31u, m28 = m & 28u;
                    uint f16_ = 0u;
                    if (!(m28 == 0u || m28 == 4u || m28 == 8u || (m & 15u) == 12u)) {
                        f16_ = 0x2000u;
                        if (m5 != 29u) f16_ = (m5 - 21u < 2u && 7u < m5 - 13u) ? 0x400u : 0u;
                    }
                    blend_ok = f16_ == 0u;

                    // 0x1a10-0x1c24: the pixel's own values for the loop.
                    precise float nl = rsqrt(mad(nrm.z, nrm.z, mad(nrm.x, nrm.x, nrm.y * nrm.y)));   // v35
                    p.ng = float3(mul_legacy(nl, nrm.x), mul_legacy(nl, nrm.y), mul_legacy(nl, nrm.z));
                    uint ri = ldn(s_rec20, (inst28 >> 16u) * 416u + 356u);   // < 2^25 (0x33c)               // v24
                    precise float4 nb = rwtex(s_gb_140)[xy];   // .y, .z, .w (dmask 0xe)
                    precise float3 rec = asfloat(ld3(s_rec180, ri * 60u));                // v32, v33, v34
                    uint e6 = uint(mul_legacy(asfloat(0x437f0000u), nb.y));
                    uint e20 = uint(mul_legacy(asfloat(0x437f0000u), nb.z));
                    uint e27 = uint(mul_legacy(asfloat(0x437f0000u), nb.w));
                    e6 = (e20 << 8u) | e6;
                    e20 = (e27 << 16u) | e6;
                    precise float qx = mad(K4095, float(e6 & 0xfffu), -1.0f);
                    precise float qy = mad(K4095, float((e20 >> 12u) & 0xfffu), -1.0f);
                    precise float qz = (1.0f - abs(qx)) - abs(qy);   // v24
                    precise float qt = saturate(-qz);
                    precise float qy2 = ((0.0f <= qy) ? -qt : qt) + qy;   // v36
                    precise float qx2 = ((0.0f <= qx) ? -qt : qt) + qx;   // v37
                    precise float ql = rsqrt(mad(qz, qz, mad(qx2, qx2, qy2 * qy2)));   // v38
                    nb_x = mul_legacy(qx2, ql); nb_zz = mul_legacy(ql, qz); nb_y = mul_legacy(qy2, ql);
                    precise float3 rcp_ = float3(1.0f / rec.x, 1.0f / rec.y, 1.0f / rec.z);
                    p.rc = rcp_;
                    precise float3 dc_ = float3(col.x - rcp_.x, col.y - rcp_.y, col.z - rcp_.z);
                    p.dc = dc_;
                    p.nv = nv;
                }
            }
        }
    }

    // Barrier A: positions, view vectors, flags, and the view, mask set and part of the lanes in the loop.
    lane_pos[t] = p.pos;
    lane_view[t] = view_vec;
    lane_key[t] = key;
    lane_flags[t] = (inside ? INSIDE : 0u) | (has_pos ? HAS_POS : 0u) | (has_view ? HAS_VIEW : 0u) | (live ? LIVE : 0u);
    GroupMemoryBarrierWithGroupSync();

    Blend acc;
    acc.col = col.xyz; acc.k67 = 1.0f; acc.a20 = 0.0f; acc.a11 = 0.0f; acc.k42 = 1.0f; acc.m33 = 1.0f;
    acc.n = 0.0f; acc.k30 = 1.0f;
    precise float r19 = 0.0f, r20 = 0.0f, r18 = 0.0f;   // the turned normal
    precise float pv5 = 0.0f, pv6 = 0.0f, pv7 = 0.0f, pv8 = 0.0f;
    p.quad = t & ~3u;
    if (live) {
        // 0x1a30-0x1b28 and 0x1c98-0x1cdc: the first lane in the loop, and whether every pixel inside the
        // target is in it.
        uint first = 64u;
        bool all_in = true;
        [unroll] for (uint j = 0u; j < 64u; j++) {
            uint f = lane_flags[j];
            if (first == 64u && (f & LIVE) != 0u) first = j;
            if ((f & (INSIDE | LIVE)) == INSIDE) all_in = false;
        }
        uint3 k0 = lane_key[first];
        Common g;
        g.view = k0.x;
        g.part_off = 0x5cu * k0.z;
        g.mask_off = (k0.y << 2u) + 0xc0u;
        g.onepart = k0.z != 1u ? 1.0f : 0.0f;
        uint vr = g.view * 1472u;
        uint4 vmask = ld4(s_views, vr + (k0.y << 4u) + 448u);   // s20 .. s23
        g.first_decal = ld(s_views, vr + 160u);                  // s64
        g.all_in = all_in;

        // 0x1f1c-0x1fc0 and 0x2820-0x28c4: the quad's lanes 0, 1, 2.
        precise float3 q0 = quad_pos(p.quad, p.pos), q1 = quad_pos(p.quad + 1u, p.pos), q2 = quad_pos(p.quad + 2u, p.pos);
        precise float3 pdx = (q1 - q0) + p.pos, pdy = (q2 - q0) + p.pos;
        p.pdx = pdx; p.pdy = pdy;
        precise float3 w0 = quad_view(p.quad, view_vec), w1 = quad_view(p.quad + 1u, view_vec), w2 = quad_view(p.quad + 2u, view_vec);
        precise float3 qdx = w1 - w0, qdy = w2 - w0;
        p.qdx = qdx; p.qdy = qdy;

        // 0x1c98-0x2190: the decal loop; each pass takes one bit of the mask, or moves to the next word.
        uint w = 0u;                              // s85
        uint bits = tile_mask.x & vmask.x;        // s86
        [loop] while (true) {
            if (bits == 0u) {
                w++;
                if (w > 3u) break;
                bits = word_of(tile_mask, w) & word_of(vmask, w);
                continue;
            }
            uint b = firstbitlow(bits);
            bits ^= 1u << b;
            apply_decal(g, p, (w << 5u) + b + g.first_decal, acc);
        }

        // 0x2c94-0x2e6c: the blended normal, turned by the rotation from the visibility normal to the
        // G-buffer normal (scaled by the blend's weight).
        precise float l23 = mad(acc.n.x, acc.n.x, mad(acc.n.y, acc.n.y, acc.n.z * acc.n.z));
        pv7 = mul_legacy(1.0f - acc.k67, alpha);
        pv5 = mul_legacy(1.0f - acc.k42, alpha);
        pv6 = mul_legacy(1.0f - acc.k30, alpha);
        pv8 = mul_legacy(acc.m33, alpha);
        if (asfloat(0x3727c5acu) < l23) {
            precise float rl = rsqrt(l23);
            r19 = mul_legacy(rl, acc.n.y); r20 = mul_legacy(rl, acc.n.z); r18 = mul_legacy(rl, acc.n.x);
        }
        precise float dd = mad(nv.z, nb_zz, mad(nv.x, nb_x, mul_legacy(nv.y, nb_y)));   // v21
        precise float q21 = 0.0f, q23 = 0.0f, q25 = 0.0f, q26 = 0.0f;
        if (asfloat(0x38d1b717u) <= abs(-1.0f + dd)) {
            precise float dp = 1.0f + dd;
            precise float bx_ = nb_x, by_ = nb_y, bz_ = nb_zz;
            if (asfloat(0x38d1b717u) > abs(dp)) {
                bool zmax = abs(nv.z) > abs(nv.x) && abs(nv.z) > abs(nv.y);
                by_ = zmax ? 1.0f : 0.0f; bz_ = zmax ? 0.0f : 1.0f; bx_ = 0.0f;
            }
            precise float t23 = mul_legacy(by_, nv.z), t24 = mul_legacy(bz_, nv.x), t27 = mul_legacy(bx_, nv.y);
            q21 = -1.0f + dp;
            q25 = mad(bz_, nv.y, -t23);
            q26 = mad(bx_, nv.z, -t24);
            q23 = mad(by_, nv.x, -t27);
        }
        precise float e2 = mul_legacy(q26, pv8), e4 = mul_legacy(q25, pv8), e10 = mad(q21, pv8, 1.0f), e18 = mul_legacy(q23, pv8);
        pv8 = 1.0f - pv8;
        precise float el = rsqrt(mad(e18, e18, mad(e10, e10, mad(e4, e4, e2 * e2))));
        precise float qx = mul_legacy(el, e2), qy = mul_legacy(el, e4), qz = mul_legacy(el, e18), qw = mul_legacy(e10, el);
        precise float f22 = mul_legacy(qx, r19), f21 = mul_legacy(qy, r18), f23 = mul_legacy(qz, r20);
        precise float f10 = mad(qy, r20, -f22), f21b = mad(qz, r19, -f21), f22b = mad(qx, r18, -f23);
        f10 = mad(qw, r18, f10); f21b = mad(qw, r20, f21b); f22b = mad(qw, r19, f22b);
        precise float g3 = mul_legacy(f10, qy), g23 = mul_legacy(f21b, qz);
        g3 = mad(f22b, qz, -g3);
        precise float g10 = mad(f10, qx, -g23);
        precise float g2 = mul_legacy(f22b, qx);
        r20 = mad(2.0f, g3, r20);
        r19 = mad(2.0f, g10, r19);
        g2 = mad(f21b, qy, -g2);
        r18 = mad(2.0f, g2, r18);
    }

    // Barrier C: the turned normals.
    lane_turned[t] = float3(r19, r20, r18);
    GroupMemoryBarrierWithGroupSync();
    if (!live) return;

    // 0x2e6c-0x30f0: the normal encoded to 12:12 octahedral and decoded again; the variance of the
    // turned normal over the quad.
    precise float s4 = ldf(s_cb2, 0x620u), s2 = ldf(s_cb2, 0x6c0u), s3 = ldf(s_cb2, 0x6c4u);
    precise float f24 = 1.0f / (s3 - s2);
    precise float3 own = float3(r19, r20, r18);
    precise float3 l0 = quad_turned(p.quad, own), l1 = quad_turned(p.quad + 1u, own), l2 = quad_turned(p.quad + 2u, own);
    precise float hr = 1.0f / ((abs(r20) + abs(r19)) + abs(r18));
    precise float k3 = mul_legacy(r19, hr), k4 = mul_legacy(r20, hr), k10 = saturate(mul_legacy(r18, -hr));
    k3 = (0.0f <= k3) ? k10 : -k10;
    k4 = (0.0f <= k4) ? k10 : -k10;
    k3 = mad(r19, hr, k3);
    k4 = mad(r20, hr, k4);
    uint ex = uint(mad(asfloat(0x44fff000u), k3, asfloat(0x44fff000u)));
    uint ey = uint(mad(asfloat(0x44fff000u), k4, asfloat(0x44fff000u)));
    uint packed = (ey << 12u) | ex;
    uint lo = (((packed >> 8u) & 0xffu) << 8u) | (ex & 0xffu);
    uint hi = (((packed >> 16u) & 0xffu) << 16u) | lo;
    precise float dx_ = mad(K4095, float(lo & 0xfffu), -1.0f);           // v2
    precise float dy_ = mad(K4095, float((hi >> 12u) & 0xfffu), -1.0f);   // v3
    precise float dy17 = l2.y - l0.y, dx17 = l1.y - l0.y, dy16 = l2.x - l0.x, dx16 = l1.x - l0.x;
    precise float dy9 = l2.z - l0.z, dx9 = l1.z - l0.z;
    precise float sum_y = mad(dy9, dy9, mad(dy16, dy16, dy17 * dy17));
    precise float sum_x = mad(dx9, dx9, mad(dx16, dx16, dx17 * dx17));
    precise float oz_ = (1.0f - abs(dx_)) - abs(dy_);   // v20
    precise float mx = max(max(acc.col.x, acc.col.y), acc.col.z) - s2;   // v_max3_f32
    precise float r21 = isinf(f24) ? abs(f24) : f24;
    precise float ot = saturate(-oz_);
    precise float var = sum_y + sum_x;
    precise float oy2 = ((0.0f <= dy_) ? -ot : ot) + dy_;
    r21 = saturate(mul_legacy(r21, mx));
    precise float keep = saturate(1.0f - acc.a20);                     // v23 at 0x2ffc
    precise float out_g = mul_legacy(keep, acc.col.y);                  // v18
    precise float ox2 = ((0.0f <= dx_) ? -ot : ot) + dx_;
    precise float out_b = mul_legacy(keep, acc.col.z);                  // v11
    precise float out_r = mul_legacy(keep, acc.col.x);                  // v19
    precise float s4p = s4 + 1.0f;
    const float k0416 = asfloat(0xbd2a64c3u);
    precise float cb_ = mad(k0416, r21, acc.col.z);
    precise float cr_ = mad(k0416, r21, acc.col.x);
    precise float w22 = mad(k0416, r21, 1.0f);
    precise float cg_ = mad(k0416, r21, acc.col.y);
    precise float rv = mul_legacy(0.15915494f, var);
    precise float ol = oy2 * oy2;
    precise float u12 = mad(acc.a20, -cr_, w22);
    precise float u2 = mad(acc.a20, -cg_, w22);
    precise float u9 = mul_legacy(rv, s4p);
    precise float u22 = mad(-cb_, acc.a20, w22);
    ol = mad(ox2, ox2, ol);
    u12 = sqrt(u12);
    u9 = min(asfloat(0x3e3851ecu), u9);
    ol = mad(oz_, oz_, ol);
    u2 = sqrt(u2);
    precise float f8 = blend_ok ? pv8 : 0.0f;
    precise float u13 = sqrt(u22);
    precise float u21 = 1.0f - u12;
    precise float u14 = sqrt(u9);
    u2 = 1.0f - u2;
    precise float orr = rsqrt(ol);
    precise float u9b = 1.0f - u13;
    precise float o12 = sqrt(u2);
    precise float u2b = u14 + acc.a11;
    precise float h14 = 0.5f * oz_;
    precise float h18 = 0.5f * orr;
    precise float o9 = sqrt(u9b);
    precise float o11 = saturate(1.0f - u2b);
    precise float enc_z = mad(h14, orr, 0.5f);   // v2
    precise float enc_y = mad(h18, oy2, 0.5f);   // v3
    precise float o13 = sqrt(u21);
    precise float enc_x = mad(h18, ox2, 0.5f);   // v4

    // 0x31b0-0x3344: the six targets, read and written in place.
    RWTexture2D<float4> t160 = rwtex(s_gb_160);
    precise float4 s_col = float4(to_srgb(out_r), to_srgb(out_g), to_srgb(out_b), col.w);
    t160[xy] = s_col;
    RWTexture2D<float4> t140 = rwtex(s_gb_140);
    precise float4 l = t140[xy];
    l.x = mad(o11 - l.x, pv5, l.x);
    t140[xy] = l;
    RWTexture2D<float4> te0 = rwtex(s_gb_e0);
    l = te0[xy];
    precise float d10 = o13 - l.x, d14 = o12 - l.y, d9 = o9 - l.z;
    l.x = mad(d10, pv7, l.x); l.y = mad(d14, pv7, l.y); l.z = mad(d9, pv7, l.z);
    te0[xy] = l;
    RWTexture2D<float4> t100 = rwtex(s_gb_100);
    l = t100[xy];
    precise float s8c = ldf(s_cb2, 0x134u);
    precise float y7 = mad(l.x, 2.0f, -1.0f);
    precise float y9 = mul_legacy(asfloat(0x40384a12u), abs(y7));
    y7 = mul_legacy(y9, y7);
    y9 = 1.0f / mul_legacy(asfloat(0x40384a12u), s8c);
    precise float y8 = mul_legacy(mul_legacy(s8c, y7), f8);
    y7 = mul_legacy(mad(y7, s8c, -y8), y9);
    y8 = sqrt(abs(y7));
    y7 = asfloat((asuint(y7) & 0x80000000u) | (asuint(y8) & 0x7fffffffu));   // v_bfi_b32
    l.x = saturate(mad(y7, 0.5f, 0.5f));
    t100[xy] = l;
    RWTexture2D<float4> tc0 = rwtex(s_gb_c0);
    l = tc0[xy];
    precise float e4_ = enc_x - l.x, e3_ = enc_y - l.y, e15 = enc_z - l.z;
    l.w = mul_legacy(l.w, 1.0f - pv6);
    l.x = mad(e4_, pv6, l.x); l.y = mad(e3_, pv6, l.y); l.z = mad(e15, pv6, l.z);
    tc0[xy] = l;
    RWTexture2D<float4> t120 = rwtex(s_gb_120);
    l = t120[xy];
    precise float4 o = float4(mad(pv5, -l.x, l.x), mad(pv5, -l.y, l.y), mad(pv5, -l.z, l.z), mul_legacy(l.w, 1.0f - pv5));
    t120[xy] = o;
}
