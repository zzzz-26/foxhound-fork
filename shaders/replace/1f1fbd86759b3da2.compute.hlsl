// 1f1fbd86759b3da2, compute: CS_ProjDecalReduceClassification_Scalarized. One group per tile of 8 x 8
// pixels in the list of tiles (table 1 +0x60, a word a tile, the group's own: s7, the group plus
// Other(260)). Each pixel inside the target rebuilds its position from the triangle the visibility
// texture (table 1 +0x20) names, as the Vectorized program b96880482a17f632 does; the tile's pixels
// are then bounded by one sphere (their mean position, and the largest distance from it), and the
// 128 projected decals of the mask chosen by the tile's first valid pixel are tested against it, two
// per thread. The tile's four mask words (table 1 +0x40) get one bit per decal whose sphere meets the
// tile's, and a tile with no such decal is taken out of the list (its word written -1). What each
// value is (visibility texel, object, view, decal, box) is inferred from how the code uses it; the
// arithmetic and the addresses are the console's.
//
// Written by hand from the console code (its disassembly; offsets below are the console program's).
// The translation (the "stripped, without
// skips" form) and its decompile were the cross-check. The interface is the translation's (README
// "The one rule"): user data b0 space0, 8 dwords (4: table 0, 5: table 1, 7: Other(260), the first
// group of this part of the dispatch); t252 and t253 space1; views from the heap typed as the
// translation's handles, at the slots it reads, with its clamps. t255 is in the interface and not read.
// 0x244-0x714 (the triangle's indices and the vertex layout's words) is the instruction sequence of
// b96880482a17f632 0x22c-0x6fc up to register numbers.
//
// Lanes: the console runs the group (8 x 8) as one wave of 64 lanes, lane = 8 y + x; here lane t is
// SV_GroupIndex t (numthreads 64, the translation's). What the lanes share, and what is left of it:
// - 0x38-0x4c: the tile's word, read by the first lane; -1 ends the group. Every thread reads the same
//   word and leaves on its own.
// - 0xd4-0xd8: a wave with no lane inside the target ends. Lane 0's pixel is the tile's lowest x and y,
//   so that is "lane 0 is outside", which every thread computes.
// - 0x268-0x338, 0x340-0x614, 0x624-0xe94: the waterfall loops serve one descriptor a pass to the lanes
//   that share it: here each thread reads through its own descriptor (NonUniformResourceIndex). Their
//   bodies hold one access each. The layout's words at 96 and 112 the console loads once per vertex
//   (0x6c0/0x700, 0x9b0/0x9f0, 0xc50/0xc90), from the same view at the same offsets with no store
//   between: read once here.
// - 0xec4-0x1038, 0x1060-0x1078 read at 0x10c0-0x1124: the wave's three sums of the valid lanes'
//   positions (inactive lanes add +0.0; DPP8 pairs, row_mirror, permlanex16, readlane 32: a pairwise
//   tree over lanes 0-63 in order, which tree_sum gives exactly), their count (s_bcnt1 of EXEC, 0xfb4),
//   the largest squared distance from the mean (-inf for inactive lanes; its order does not change a
//   max), and the first valid lane's mask set, view and decal part. That lane writes the radius (the
//   square root of the largest, 0x1058), the mean, the decal part, the mask set and the view to group
//   memory words 4-10 for every lane to read. Here every thread writes its position, whether it is
//   valid, and those three words to its own slots of lane_pos / lane_part; one barrier (meeting 1);
//   every thread then makes the sums, the count, the first valid lane and the largest distance itself
//   from the 64 slots, each with the console's arithmetic: the values the first valid lane writes at
//   0x1060-0x1078.
// - 0x80, 0x12a4, 0x1318: threads 0-3 zero group memory words 0-3, each lane ORs the bit of each of its
//   two decals that is a hit into word i >> 5, threads 0-3 (inside the target) read word t back and
//   store it to the tile's mask. 0x12d4-0x12f8 and 0x1330-0x134c: thread 0 stores -1 to the tile's word
//   when no lane had a hit; a lane had a hit exactly when it ORed a bit, so that is "the four words are
//   0". The zeroing comes before meeting 1, the ORs after it, the reads after meeting 2: the one real
//   exchange the barrier stands for, the ORs of both host waves before threads 0-3 read.
// Two barriers. Every return before them is taken by the whole group (the two tests above).
//
// The decal loop (0x1190-0x12cc) runs on the lanes inside the target, not only the valid ones: lane t
// tests decals t and t + 64 of the mask. A lane outside the target tests none, so a decal of an edge
// tile whose lane is outside is not tested: the console's.
//
// Arithmetic as the translation gives it (each the console's): v_mul_legacy_f32 is mul_legacy (0 times
// anything is 0) or, where the two give the same result (below), the host's *; v_fma_f32 / v_fmac_f32 /
// v_fma_mix_f32 is mad, v_mad_legacy_f32 is a multiply then an add, the clamp modifier is saturate,
// v_rcp_iflag_f32 is 1 / x, v_cvt_i32_f32 is int(); every float value is precise. The stride of each
// title buffer (48, 8, 12, 1472, 420, 16, 4 bytes) is the console's, as the translation takes it from
// the program's resource list.
//
// The translation's guard on the decal loop (4096 passes, then the program ends) is not here: the loop
// stops on the console's own test (0x12bc, i > 127, i from t < 64 by 64), after two passes.
//
// Each table slot is read from its list (t252) once, with its shift (t253), where the console loads the
// descriptor or later, before every use: table 1 +0x60 (0x28: the tile's word and its store at 0x134c),
// +0x80 (0x50: rows 0 and 1), +0x20 (0xdc), +0x40 (0x130c); table 0 +0x560 (0x128), +0xd80 (0x148: the
// object's three words), +0x3c0 (0x154), +0x500, +0x220, +0x760 (0xf4-0x104, every decal's reads). A
// view from an address word (the index and vertex buffers) is read once per lane.
//
// The legacy multiply (0 times anything is +0) is the host's * where the two give the same result:
// - a value times itself (0xfd8, 0x122c, 0x1278: dy * dy, the reach squared): equal for every operand;
// - the barycentrics (0x214-0x22c): a 24-bit count, >= +0 and finite, times 0x33800001 (2^-24 and an
//   ulp): no -0, inf or NaN; in v7's v_mad_legacy_f32 (-bz) * 0x33800001 is -0 for bz = 0 where the
//   legacy form gives +0, and 1.0 is added to it;
// - the mean (0xfc0-0xfc8: a sum times 1 / count, count 1 to 64 by 0xfb4-0xfbc and the test at 0x1098,
//   so finite and not 0) and the cells (0x1158-0x1170: the extents times 1 / 2047, 1 / 1023): the
//   other factor is finite and not 0, so the two forms differ only in the sign of a zero product; the
//   mean and the cells reach every result only through sums and differences that are then squared
//   (0xfcc-0xfe0, 0x1260-0x1280), and a zero's sign does not survive a square.
// The barycentric weight of vertex 0 (0xe9c-0xea4) keeps it: the position can be inf or NaN where the
// weight is 0.
//
// Bounds:
// - a table's list is read with no bound: ((ud + K) >> 5) << 2 is below 2^29;
// - a slot read from a list: min 999999, the null slot. A slot from an index or vertex word (w << 5,
//   0x248, 0x250): min 606782 alone, the null slot that ends the title's slots;
// - the typed index buffer's element (0x268-0x2f4): no bound, 3 * the 19-bit triangle + 2 (0x200);
// - no bound and no wrap test (`near`) for the offsets the listing bounds: the instance's
//   (vis.y >> 16) * 48 + 32 (0x130), the key's * 8 (0x178), the object's three words (* 12 of the
//   16-bit low half minus 1, 0x160), the packed index header's 0 and (h << 4 & 0x1ffff0 | 12) + 4 * the
//   19-bit triangle (0x380-0x398) and ((e >> 17) & 0x7ff0) + 12 (0x3d8-0x3e4), the vertex layout's 0,
//   96 and 112. The object of a low half 0 is element -1 ((x - 1) * 12 with x = 0), which the
//   console's view bounds: tested, 0 given and no load made;
// - the packed indices' words (off & 0x7ffffffc, 0x4b8, 0x52c, 0x5ac): no wrap test (`unwrapped`),
//   the bound on 2 GiB kept: the offset can reach 2^31 - 4;
// - every other offset (the tile list's, the masks', the view record's, the decal's, a vertex's:
//   computed from a group, a view, a decal or an index the listing does not bound): the wrap test and
//   min 2147483584 (`at`). A constant view's row: min 2147483584 alone, as the translation has it.
// - the shift's index into t253 (min 2097151): the layer's root view, kept.
//
// Kept everywhere: precise.
//
// Not reproduced, as in the translation: the console buffer views' bounds on an element index (idxen
// against num_records; here a raw view's size bounds the bytes) and on the offset within an element
// (0x1200 reads 192 + 92 * the decal part within a 420-byte record: past it for a part of 3 or more);
// v_rcp_iflag_f32, v_cvt_i32_f32 and v_sqrt_f32 are the host's 1 / x, float-to-int and sqrt, which may
// differ from the console's in the last bit and out of range; the console's fused multiply-adds are
// mad, which the host may round as a multiply and an add. Not read: the normal format word (offset 8)
// and the format-1 normals (0x888-0x960 and the other two vertices'), which the console loads and never
// uses.
//
// Names are from what the console code does with each value; what the title calls them is not known.

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };

// The lists of host view slots view tables are read through (README "Descriptors").
ByteAddressBuffer table_lists : register(t252, space1);
// The bytes (0, 4, 8 or 12) by which the raw view at each host view heap slot begins before the
// console's view (larp_shader::emit::SLOT_SHIFTS): added to every byte offset through a view from
// the heap, except where the sum passes 2^32, as the translation does.
ByteAddressBuffer view_shifts : register(t253, space1);

static const uint TITLE_SLOTS_END = TITLE_LIMIT;  // the null slot that ends the title's slots
static const uint MAX_BYTE = 2147483584u;     // the translation's bound on a raw byte offset

// The view slot of the descriptor at byte `b` of a table (`table` its user-data dword).
uint table_entry(uint table, uint b) { return table_lists.Load(((table + b) >> 5u) << 2u); }
uint table_slot(uint table, uint b) { return min(table_entry(table, b), NULL_SLOT); }
// The view slot of the descriptor the console loads from the resource heap at byte `b` (s[6:7] + b).
uint heap_slot(uint b) { return min(b >> 5u, TITLE_SLOTS_END); }

// A view of the heap: its slot and the bytes its raw view begins before the console's.
struct View { uint slot; uint shift; };
View view_of(uint slot) { View v; v.slot = slot; v.shift = view_shifts.Load(min(min(slot, 2097151u) << 2u, MAX_BYTE)); return v; }
uint shifted(View v, uint off) { uint b = off + v.shift; return b < v.shift ? off : b; }
uint at(View v, uint off) { return min(shifted(v, off), MAX_BYTE); }
// An offset the listing bounds below 2^32 - 12: no wrap test.
uint unwrapped(View v, uint off) { return min(off + v.shift, MAX_BYTE); }
// An offset the listing bounds below 2147483584 - 12: neither.
uint near(View v, uint off) { return off + v.shift; }

ByteAddressBuffer srv(uint i) { ByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }
ByteAddressBuffer srv_nu(uint i) { ByteAddressBuffer r = ResourceDescriptorHeap[NonUniformResourceIndex(i)]; return r; }
RWByteAddressBuffer uav(uint i) { RWByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }
Buffer<float4> typed_nu(uint i) { Buffer<float4> r = ResourceDescriptorHeap[NonUniformResourceIndex(i)]; return r; }
Texture2D<float4> tex(uint i) { Texture2D<float4> r = ResourceDescriptorHeap[i]; return r; }

// A table's constant view, by its dword of the table's list (t252): with the top bit set its constants
// lie in the heap view at the offset in its low bits times 16; otherwise the dword is the slot of a raw
// view that begins at them. Row `row` of them (16 bytes).
uint4 table_cbv(uint e, uint row)
{
    bool placed = (e >> 31u) != 0u;
    ByteAddressBuffer b = ResourceDescriptorHeap[min(placed ? HEAP_VIEW_SLOT : e, NULL_SLOT)];
    return b.Load4(min((placed ? (e << 4u) : 0u) + (row << 4u), MAX_BYTE));
}
// Its first two dwords of row `row` (the console's s_buffer_load_dwordx2).
uint2 table_cbv2(uint e, uint row)
{
    bool placed = (e >> 31u) != 0u;
    ByteAddressBuffer b = ResourceDescriptorHeap[min(placed ? HEAP_VIEW_SLOT : e, NULL_SLOT)];
    return b.Load2(min((placed ? (e << 4u) : 0u) + (row << 4u), MAX_BYTE));
}

float mul_legacy(float a, float b) { precise float p = a * b; return (a == 0.0f || b == 0.0f) ? 0.0f : p; }

// The three vertex indices of triangle `tri` of the object whose index descriptor is `w0`.
uint3 triangle_indices(uint w0, uint tri)
{
    if (int(w0) >= 0) {
        // 0x268-0x338: a typed index buffer, three entries a triangle.
        Buffer<float4> ib = typed_nu(heap_slot(w0 << 5u));
        uint i = 3u * tri; // v_mul_u32_u24; tri < 2^19
        return uint3(asuint(ib.Load(i).x), asuint(ib.Load(i + 1u).x), asuint(ib.Load(i + 2u).x));
    }
    // 0x340-0x614: a packed buffer: a header, a dword per triangle (its group and three 7-bit
    // offsets), per group a base, and 16-bit indices.
    View s = view_of(heap_slot(w0 << 5u));
    ByteAddressBuffer b = srv_nu(s.slot);
    uint e = b.Load(near(s, (((b.Load(near(s, 0u)) << 4u) & 0x1ffff0u) | 12u) + (tri << 2u)));
    uint2 h0 = b.Load2(near(s, 0u));
    uint2 h1 = b.Load2(near(s, ((e >> 17u) & 0x7ff0u) + 12u));
    uint base = (((h0.x << 4u) & 0x1ffff0u) | 12u) + (h0.y << 2u) + ((((h1.x << 2u) & 0x10000u) | (h1.y & 0xffffu)) << 1u);
    uint3 off = base + uint3((e << 1u) & 0xfeu, (e >> 6u) & 0xfeu, (e >> 13u) & 0xfeu);
    uint3 idx;
    [unroll] for (uint k = 0u; k < 3u; k++) {
        uint w = b.Load(unwrapped(s, off[k] & 0x7ffffffcu));
        idx[k] = ((off[k] >> 1u) & 1u) == 1u ? (w >> 16u) : (w & 0xffffu);
    }
    return idx;
}

// The vertex layout of the object whose vertex descriptor is `w1`: the word at byte 0 is the
// positions' format in bits 0-4, stride ((w >> 3) & 60) and offset ((w >> 7) & 0x1fffffc); for
// quantised positions a base (96), an axis order (108) and a scale (112).
struct Vertices
{
    View view;
    uint pos_word;
    float3 qbase; uint qorder; float3 qscale;
};

// 0x718-0x884 (vertex 0; 0xa08-0xb64, 0xcb4-0xe0c the others): format 3, three floats; format 2, 64
// bits quantised (24, 24, 16), each a mad of the base and scale, the axes ordered by `qorder`, then
// reversed; any other format, zero.
float3 vertex_position(Vertices v, uint i)
{
    uint fmt = v.pos_word & 31u;
    uint off = ((v.pos_word >> 3u) & 60u) * i + ((v.pos_word >> 7u) & 0x1fffffcu);
    ByteAddressBuffer b = srv_nu(v.view.slot);
    if (fmt == 3u) return asfloat(b.Load3(at(v.view, off)));
    if (fmt != 2u) return float3(0.0f, 0.0f, 0.0f);
    uint2 r = b.Load2(at(v.view, off));
    precise float x = mad(float(r.x >> 8u), v.qscale.x, v.qbase.x);
    precise float y = mad(float((r.x & 0xffu) | ((r.y & 0xffffu) << 8u)), v.qscale.y, v.qbase.y); // v_perm_b32 0x0c060500
    precise float z = mad(float(r.y >> 16u), v.qscale.z, v.qbase.z);
    precise float3 p = float3(x, y, z);
    if (v.qorder == 1u) p = float3(x, z, y);
    else if (v.qorder != 0u) p = float3(z, y, x);
    return p.zyx;
}

// A pixel's position (0xdc-0xec0) and whether it is valid: the console's EXEC at 0xec4. `part` is its
// mask set, view and decal part (v4, v1, v5 at 0x1060-0x1068).
bool pixel_position(uint table0, uint table1, uint consts, uint px, uint py, out float3 pos, out uint4 part)
{
    pos = float3(0.0f, 0.0f, 0.0f);
    part = uint4(0u, 0u, 0u, 0u);

    // 0xdc-0x10c: the visibility texel: x the triangle (19 bits), y the instance (high 16) and
    // object + 1 (low 16), z and w two barycentrics (24 bits each).
    uint4 vis = asuint(tex(table_slot(table1, 32u)).Load(int3(px, py, 0)));
    if (vis.y == 0u) return false;

    // 0x128-0x1d0.
    uint2 c1 = table_cbv2(consts, 1u);   // 0x134
    uint obj = (vis.y & 0xffffu) - 1u;
    View instances = view_of(table_slot(table0, 1376u));
    uint key = srv(instances.slot).Load(near(instances, (vis.y >> 16u) * 48u + 32u)) & 0xffffu;
    View objects = view_of(table_slot(table0, 3456u));
    RWByteAddressBuffer ob = uav(objects.slot);
    // 0x160: obj is -1 for a low half of 0, and the console's read of element -1 gives 0.
    bool has_obj = (vis.y & 0xffffu) != 0u;
    uint fields = 0u;
    if (has_obj) fields = ob.Load(near(objects, obj * 12u + 8u));
    View key_views = view_of(table_slot(table0, 960u));
    uint view = srv(key_views.slot).Load(near(key_views, key * 8u));
    uint mask_set = (fields & c1.x) >> (firstbitlow(c1.x) & 31u);
    if (!(key != 0u && view != 0xffffffffu && mask_set < 64u)) return false;

    // 0x1d4-0x250.
    uint w0 = 0u, w1 = 0u;
    if (has_obj) {
        w0 = ob.Load(near(objects, obj * 12u));
        w1 = ob.Load(near(objects, obj * 12u + 4u));
    }
    const float k24 = asfloat(0x33800001u);
    precise float bz = float(vis.z & 0xffffffu);
    precise float bw = float(vis.w & 0xffffffu);
    precise float b1 = saturate(k24 * bw);                   // v6
    precise float b0 = saturate(k24 * bz);                   // v8
    precise float b2 = saturate(-bz * k24 + 1.0f) - b1;      // v7: v_mad_legacy_f32 clamp, then v_sub
    uint decal_part = (fields & c1.y) >> (firstbitlow(c1.y) & 31u);

    uint3 idx = triangle_indices(w0, vis.x & 0x7ffffu);

    // 0x620-0x714.
    Vertices v;
    v.view = view_of(heap_slot(w1 << 5u));
    ByteAddressBuffer vb = srv_nu(v.view.slot);
    v.pos_word = vb.Load(near(v.view, 0u));
    v.qbase = 0.0f; v.qorder = 0u; v.qscale = 0.0f;
    if ((v.pos_word & 31u) == 2u) {
        uint4 q = vb.Load4(near(v.view, 96u));
        v.qbase = asfloat(q.xyz); v.qorder = q.w;
        v.qscale = asfloat(vb.Load3(near(v.view, 112u)));
    }

    // 0xe9c-0xec0: the position at the pixel.
    float3 p0 = vertex_position(v, idx.x), p1 = vertex_position(v, idx.y), p2 = vertex_position(v, idx.z);
    precise float3 p;
    [unroll] for (uint c = 0u; c < 3u; c++) p[c] = mad(p2[c], b2, mad(p1[c], b1, mul_legacy(p0[c], b0)));
    pos = p;
    part = uint4(mask_set, view, decal_part, 0u);
    return true;
}

// Per lane t: its position (x, y, z, the float's bits; 0 for a lane that is not valid) and 1 when it
// is valid; its mask set, view and decal part.
groupshared uint4 lane_pos[64];
groupshared uint4 lane_part[64];
// The tile's mask, a bit per decal: the console's group memory words 0-3.
groupshared uint mask_words[4];

// 0xec4-0xfb0: the sums of the 64 lanes' positions, as the console's reduction adds them: a pairwise
// tree over the lanes in order (float addition commutes exactly, so each step's operand order does not
// matter, only the grouping).
float3 tree_sum()
{
    precise float3 s8[8];
    [unroll] for (uint g = 0u; g < 8u; g++) {
        precise float3 x[8];
        [unroll] for (uint k = 0u; k < 8u; k++) x[k] = asfloat(lane_pos[8u * g + k].xyz);
        s8[g] = ((x[0] + x[1]) + (x[2] + x[3])) + ((x[4] + x[5]) + (x[6] + x[7]));
    }
    precise float3 r = ((s8[0] + s8[1]) + (s8[2] + s8[3])) + ((s8[4] + s8[5]) + (s8[6] + s8[7]));
    return r;
}

// 0xfcc-0xfe0: a valid lane's squared distance from the mean.
float squared_distance(float3 p, float3 mean)
{
    precise float dy = p.y - mean.y;
    precise float dx = p.x - mean.x;
    precise float dz = p.z - mean.z;
    precise float d2 = mad(dz, dz, mad(dx, dx, dy * dy));
    return d2;
}

[numthreads(64, 1, 1)]
void main(uint3 group_id : SV_GroupID, uint t : SV_GroupIndex)
{
    uint table0 = ud[1].x, table1 = ud[1].y;

    // 0x1c-0x4c: the tile's word, the group's own in the list.
    uint tile = group_id.x + ud[1].w;
    View tiles = view_of(table_slot(table1, 96u));
    uint word = uav(tiles.slot).Load(at(tiles, tile * 4u));
    if (word == 0xffffffffu) return;

    // 0x64-0x88: the tile's mask, zero.
    if (t < 4u) mask_words[t] = 0u;

    // 0x6c-0xd8: the pixel; the group ends when no pixel of the tile is inside the target (c0.x, c0.y).
    uint consts = table_entry(table1, 128u);
    uint4 c0 = table_cbv(consts, 0u);
    uint x0 = (word << 3u) & 0x7fff8u, y0 = ((word >> 16u) & 0xffffu) << 3u;
    if (c0.y <= y0 || c0.x <= x0) return;
    uint px = (t & 7u) | x0, py = y0 + (t >> 3u);
    bool inside = !(c0.y <= py || c0.x <= px);

    float3 pos = float3(0.0f, 0.0f, 0.0f);
    uint4 part = uint4(0u, 0u, 0u, 0u);
    bool valid = false;
    if (inside) valid = pixel_position(table0, table1, consts, px, py, pos, part);

    // Meeting 1: every lane's position, for the sums, the count, the first valid lane and the radius.
    lane_pos[t] = valid ? uint4(asuint(pos), 1u) : uint4(0u, 0u, 0u, 0u);
    lane_part[t] = part;
    GroupMemoryBarrierWithGroupSync();

    if (inside) {
        // 0xfb4, 0x1044: the valid lanes' count and the first of them.
        uint count = 0u, first = 64u;
        [loop] for (uint j = 0u; j < 64u; j++) {
            uint w = lane_pos[j].w;
            count += w;
            if (w != 0u && first == 64u) first = j;
        }
        // 0x108c-0x1098: the decals are tested when a lane is valid.
        if (count != 0u) {
            // 0xec4-0xfc8: the mean position.
            float3 sum = tree_sum();
            precise float rc = 1.0f / float(count & 0xffu);   // v_cvt_f32_ubyte0, v_rcp_iflag_f32
            precise float3 mean = sum * rc;
            // 0xfcc-0x1038, 0x1058: the radius, the largest distance of a valid lane from the mean.
            precise float far2 = asfloat(0xff800000u);
            [loop] for (uint k = 0u; k < 64u; k++) {
                uint4 r = lane_pos[k];
                if (r.w != 0u) far2 = max(far2, squared_distance(asfloat(r.xyz), mean));
            }
            precise float radius = sqrt(far2);
            // 0x1060-0x1068: the first valid lane's mask set, view and decal part.
            uint4 fp = lane_part[first];
            uint mask_set = fp.x, view = fp.y, decal_part = fp.z;

            // 0x10b8-0x1188: the view's record: the decal mask chosen by mask_set (448), the origin (128)
            // and extent (144) of the boxes' packed positions, the first decal of the mask (160).
            uint vr = view * 1472u;
            View views = view_of(table_slot(table0, 1280u));
            ByteAddressBuffer vw = srv(views.slot);
            uint4 mask = vw.Load4(at(views, vr + (mask_set << 4u) + 448u));
            float3 origin = asfloat(vw.Load3(at(views, vr + 128u)));
            float3 extent = asfloat(vw.Load3(at(views, vr + 144u)));
            uint first_decal = vw.Load(at(views, vr + 160u));
            View decals = view_of(table_slot(table0, 544u));
            ByteAddressBuffer dc = srv(decals.slot);
            Texture2D<float4> boxes = tex(table_slot(table0, 1888u));
            precise float3 cell = float3(asfloat(0x3a001002u) * extent.x,   // 1 / 2047
                                         asfloat(0x3a802008u) * extent.y,   // 1 / 1023
                                         asfloat(0x3a001002u) * extent.z);
            precise float3 rel = mean - origin;
            uint half_at = 0xc0u + 0x5cu * decal_part;

            // 0x1190-0x12cc: decals t and t + 64; a decal of the mask whose sphere (the half at
            // half_at times its scale, plus the tile's radius) holds its box's packed position sets
            // its bit.
            [loop] for (uint i = t;;) {
                uint m = (i >> 5u) == 3u ? mask.w : (i >> 5u) == 2u ? mask.z : (i >> 5u) == 1u ? mask.y : mask.x; // 0x1198-0x11dc
                uint bit = 1u << (i & 31u);
                if ((m & bit) != 0u) {
                    uint r = (first_decal + i) * 420u;
                    int bx = int(asfloat(dc.Load(at(decals, r))));
                    uint half_word = dc.Load(at(decals, r + half_at));
                    precise float scale = asfloat(dc.Load(at(decals, r + 12u)));
                    precise float reach = mad(f16tof32(half_word), scale, radius);  // v_fma_mix_f32
                    precise float reach2 = reach * reach;
                    uint box = asuint(boxes.Load(int3(bx, view, 0)).x);
                    precise float dy = mad(float((box >> 11u) & 0x3ffu) + 0.5f, -cell.y, rel.y);
                    precise float dx = mad(float(box >> 21u) + 0.5f, -cell.x, rel.x);
                    precise float dz = mad(float(box & 0x7ffu) + 0.5f, -cell.z, rel.z);
                    precise float d2 = mad(dz, dz, mad(dx, dx, dy * dy));
                    precise bool hit = d2 <= reach2;   // 0x1284 v_cmp_le_f32: false for NaN
                    if (hit) InterlockedOr(mask_words[i >> 5u], bit);
                }
                i += 64u;
                if (i > 127u) break;   // 0x12b4-0x12cc: i starts at t < 64, so two passes
            }
        }
    }

    // Meeting 2: the ORs of every lane before threads 0-3 read the words.
    GroupMemoryBarrierWithGroupSync();

    // 0x1300-0x1324: the tile's mask.
    if (inside && t < 4u) {
        View masks = view_of(table_slot(table1, 64u));
        uav(masks.slot).Store(at(masks, tile * 16u + (t << 2u)), mask_words[t]);
    }
    // 0x1330-0x134c: a tile with no hit leaves the list (thread 0 is inside).
    if (t == 0u && (mask_words[0] | mask_words[1] | mask_words[2] | mask_words[3]) == 0u) {
        uav(tiles.slot).Store(at(tiles, tile * 4u), 0xffffffffu);
    }
}
