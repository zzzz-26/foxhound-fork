// 191ecaed66eea3b1, compute: CS_ShadowRenderTiledCascades_9945271c_Wrapped. One group per tile of 16 x 16
// pixels in the title's tile list: the tile's word (table 0 +0x780, a typed buffer, at the index table 1
// +0x20 gives for the list plus the group) holds its x and y in tiles and 16 bits of flags. For each pixel
// inside the target (table 1 +0x80, dwords 0x44 and 0x48: width and height) the program reads the
// G-buffer and the depth (table 0 +0x680, +0x3c0, +0x560, +0x540, +0x320, +0x440), rebuilds the position
// and a normal, picks a shadow cascade, takes three compares against its shadow map (+0x360) and a march
// of depth samples, and writes two targets (table 0 +0x7e0: one value in all four channels, its square
// root; +0x7c0: four values). A tile with a pixel whose result is the mark -1 (0x7d94) gets bit 14 of
// its flag word set. What each value means is not read here beyond what the code does with it.
//
// The code: the console program (its disassembly; addresses below are the console's) run for one lane.
// Each console instruction is one statement, with its address; the registers are variables: v<n> and
// s<n> hold their 32 bits, m<n> this lane's bit of the lane mask in s[n:n+1], vcc and ex this lane's
// bit of VCC and EXEC. A VALU write happens where ex holds; a v_cmp writes ex && (the compare), as the
// console writes 0 for a lane outside EXEC. The program has no back edge: a branch (s_cbranch_execz,
// _vccz, _scc0, s_branch) clears `live` up to its target, whose flag j_<address> sets it again, and every
// run of instructions between two branch points or targets is one `if (live)` at the top level of main.
// Descriptors are not values here: an s_load of a descriptor from table 0 or 1 (user data 4, 5) names
// that view, and the access through it is written with the view's table and offset; from the resource
// heap (s[6:7], 0x30f0 and 0x6774) at the byte offset in s0, the heap view there (heap0, heap1).
//
// Why that is the title's result for the thread: the console code is the compiled form of a program
// whose result for a lane does not depend on the other lanes, except where it uses the wave itself.
// The console runs it the same way whatever lanes share the wave, and a wave of this one lane is one of
// those ways; in it, EXEC is this lane's bit, a skip (s_cbranch_execz) is taken exactly when the lane is
// outside EXEC, and VCC, a lane mask and SCC after a mask operation are this lane's bit. So the per-lane
// form is exact except at the four places the program uses the wave, which are these:
// - 0x34-0x10c: the first lane in EXEC reads the tile's word and v_readfirstlane gives it to the wave.
//   Its address (a constant of table 1 +0xc0, a word of table 1 +0x20, the group) is the same for every
//   thread, which reads it itself.
// - 0x25d8 and 0x5c60: v_readfirstlane of v_cvt_i32_f32 of s53 and s49 (constants of table 1 +0xe0,
//   0x12bc and 0x4944): the same in every lane; the lane's own value is taken.
// - 0x3f88 and 0x7610, one in each of the two paths after 0x101c: s_bcnt1 of VCC (lanes whose depth
//   sample at 0x3f70 / 0x75f8 is below 0) and s_cbranch_scc0 past 0x3f90-0x4688 / 0x7618-0x7d10, which
//   take more samples and give v7 again for every lane of the console wave in EXEC: the result of a lane
//   depends on its console wave's other lanes there. The console wave is threads 64 w .. 64 w + 63 of the
//   group (the group is 16 x 16, x fastest: four rows of 16). Here each thread at that point with its bit
//   set writes 1 to its wave's word of wave_flags (cleared at the start, before a barrier), a barrier,
//   and every thread reads its wave's word as the count's test. The code is at the top level, so every
//   thread meets the barriers: three in all, none in a branch.
// - 0x7d9c-0x7e68: the count of lanes with VCC (v6 = -1) set, and the first lane's read, OR and write of
//   the tile's flag word (0x7df0-0x7e68: at the tile's x plus its y times the tiles across, past twice
//   the tile count; not the word the tile was read from). The word and the value are the same for the whole group; here the first lane of
//   each host wave that holds such a thread writes it (WaveActiveAnyTrue, WaveIsFirstLane), so no
//   operation depends on the host's wave width or on how threads are put into host waves.
// The prologue (0x00-0x110) and that epilogue are written by hand; the lines between, 0xfc-0x7dc0
// without 0x104-0x10c, are the console's instructions in order.
//
// The interface is the translation's (README "The one rule"): user data b0 space0, 8 dwords (4: table 0,
// 5: table 1, 7: Other(260), the first group of this part of the dispatch); t252 and t253 space1; the
// immediate samplers s0..s4, numbered as the translation numbers them (each one's words below); views
// from the heap typed as the translation's handles. [numthreads(256, 1, 1)] as the translation; no
// [WaveSize]: nothing depends on it.
//
// Arithmetic as the translation does it (larp-shader emit/lower.rs): v_mul_legacy_f32 is mul_legacy
// (0 times anything is +0); v_fma_f32, v_fmac_f32, v_fmaak_f32 are mad; v_mad_f32 and v_madak_f32 a
// multiply then an add; v_max_f32 / v_min_f32 order -0 below +0 (vmax, vmin); v_med3_f32 gives the least
// of three with a NaN among them; v_rcp_f32 is 1 / x; v_fract_f32 never reaches 1.0; v_sin_f32 and
// v_cos_f32 take turns (sin_turns, cos_turns); a negated operand is -0.0 - x; the clamp modifier is
// saturate, after mul:2 / div:2; every float value is precise; v_cvt_* are the HLSL conversions.
//
// Float forms. v_max_f32 and v_min_f32 are the host's max and min (pmax, pmin) where the select for two
// zeros of opposite sign cannot be taken: one operand a nonzero constant (v_min_f32 at 0x23a8-0x25d4,
// 0x5a30-0x5c5c; v_max_f32 at 0x1aac, 0x234c, 0x2390, 0x5134, 0x59d4, 0x5a18), both an absolute value
// (0x1468, 0x1538, 0x157c, 0x15d8, 0x4af0, 0x4bc0, 0x4c04, 0x4c60), the same operand twice (0x35c, 0xae4,
// 0x1b1c, 0x51a4). v_max_f32 of 0 and x (0x122c, 0x1484, 0x1554, 0x15a8, 0x15fc, 0x1aec, 0x48b4, 0x4b0c,
// 0x4bdc, 0x4c30, 0x4c84, 0x5174) is max_zero: x > 0 ? x : +0, which is what the select and max give for
// -0, +0, a NaN and every other x. The other 24 v_max_f32, 10 v_min_f32 and 2 v_min3_f32 keep the select. v_med3_f32 at 0x13e8 and 0x4a70
// stays: its bounds (0x13b8, 0x13e0: a constant s88 times -0.5 and 0.5) are ordered only where s88 is
// positive, which the listing does not show.
// Views and bounds. Each view's list word (t252) is read once, at the start, and a raw view's shift
// (t253) with it; the table's list does not change within a dispatch. The constants the console reads
// again on one path are read once at the start too: table 1 +0x0 bytes 272-287 (0x1034, 0x1684, 0x2678,
// 0x2b1c; 0x4d0c, 0x5d00, 0x61a4) and table 1 +0xe0 bytes 80-111 (0x13c4, 0x1b14, 0x1bbc; 0x4a4c, 0x519c,
// 0x5244). What stays as translated: every slot clamped to 999999 (the heap's null slot); a constant
// view (table 1 +0xc0, +0xe0, +0x100, +0x120; table 0 +0x840, +0x860, +0x880, +0x8a0) read at its list
// word's offset in the heap view (606783) where the word's top bit is set, that offset plus the read's
// bounded to 2147483584; the index into t253 bounded to 2097151; the reads at an offset made from a
// lane's value (0xbfc, 0xc04, 0x1324, 0x1334, 0x14f0, 0x168c, 0x49ac, 0x49bc, 0x4b78, 0x4d14) with the wrap
// test of the offset plus the shift and the bound 2147483584; every typed element index (0xb8, 0xa4c,
// 0x7e44, 0x7e68) bounded to 134217727. Element strides of the views read by index (48, 32, 32, 4 and
// 16 bytes) are the translation's, from the program's resource list. Bounds gone, each where the
// listing gives the offset: the list read itself (its offset is below 2^29 by its arithmetic); the
// byte offset of every s_buffer_load, a constant of at most 1856, where it is not added to a list
// word's; the wrap test and the bound on a raw view's constant offset, and on the tile list's offset at
// 0xa4, at most 248 (0x98, 0xa0), plus a shift of at most 12; the second bound (999999) on the heap view
// at 0x30f0 and 0x6774, after min(offset >> 5, 606782); the bound 2147483584 on the index into t253, after
// its own bound 2097151.
//
// Not established:
// - v_mul_legacy_f32 (717) keeps its tests: where an operand can be infinite or NaN and whether the sign
//   of a zero product is read later were not traced.
// - The offsets made from a lane's value (above) were not traced to their sources; their bounds stay.
// - The results were not compared with the translation's or the console's by running either; the
//   statements were made from the listing and compiled.
// - v_rcp_f32, v_rsq_f32, v_sqrt_f32, v_log_f32, v_exp_f32, v_sin_f32, v_cos_f32 and the conversions are
//   the host's, which may differ from the console's in the last bits and out of range; the host's sampler
//   filters its own way.

// ---------------------------------------------------------------------------------------------------
// Bindings: the translation's interface (README "Bindings").

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };   // ud[1].x table 0, .y table 1, .w Other(260)

// The lists of host view slots the tables are read through, and the bytes (0, 4, 8, 12) the raw view at
// each slot begins before the console's view.
ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);

// The immediate samplers, from the console's words (s[0:3] of each sample), numbered in the order the
// translation numbers them.
SamplerState samp_0 : register(s0, space0);               // 0x0, 0x00c00000, 0x18500000, 0 (table 0 +0x2c0)
SamplerState samp_1 : register(s1, space0);               // 0x92, 0x00c00000, 0x14500000, 0
SamplerState samp_2 : register(s2, space0);               // 0x92, 0x00c00000, 0x14000000, 0
SamplerComparisonState samp_3 : register(s3, space0);     // 0x3092, 0x00c00000, 0x18500000, 0 (the compares)
SamplerState samp_4 : register(s4, space0);               // 0x1b6, 0x00c00000, 0x14000000, 0
#define SAMPLER_00000000_00c00000_18500000_00000000 samp_0
#define SAMPLER_00000092_00c00000_14500000_00000000 samp_1
#define SAMPLER_00000092_00c00000_14000000_00000000 samp_2
#define SAMPLER_00003092_00c00000_18500000_00000000 samp_3
#define SAMPLER_000001b6_00c00000_14000000_00000000 samp_4

static const uint TITLE_SLOTS_END = TITLE_LIMIT;  // the null slot that ends the title's slots
static const uint MAX_BYTE = 2147483584u;     // the translation's bound on a raw byte offset
static const uint MAX_INDEX = 134217727u;     // and on a typed element index

// The two group words of each exchange (one per console wave).
groupshared uint wave_flags[8];

// ---------------------------------------------------------------------------------------------------
// Views. A view is named by its table (0: user data 4, 1: user data 5) and the byte offset of its
// descriptor in the table, as the console loads it (s_load_dwordx4/x8 from s[4:5] or s[80:81]).

uint table_base(uint t) { return t == 0u ? ud[1].x : ud[1].y; }
// The word of the table's list for that descriptor (t252). No bound: the offset is below 2^29 by its
// arithmetic and the list's view is a bounded one.
uint list_word(uint t, uint b) { return table_lists.Load(((table_base(t) + b) >> 5u) << 2u); }
// The bytes (0, 4, 8, 12) the raw view at a slot begins before the console's view (t253, a root view:
// its index bounded).
uint view_shift(uint e) { return view_shifts.Load(min(e, 2097151u) << 2u); }

ByteAddressBuffer heap_bab(uint i) { ByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }
Buffer<float4> heap_buffer(uint i) { Buffer<float4> r = ResourceDescriptorHeap[i]; return r; }
RWBuffer<float4> heap_rwbuffer(uint i) { RWBuffer<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture2D<float4> heap_texture(uint i) { Texture2D<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture2DArray<float4> heap_texture_array(uint i) { Texture2DArray<float4> r = ResourceDescriptorHeap[i]; return r; }
RWTexture2D<float4> heap_rwtexture(uint i) { RWTexture2D<float4> r = ResourceDescriptorHeap[i]; return r; }

// Where the dwords of a read through a buffer view lie: (the heap slot, the dword index of the first).
// e is the view's list word. A constant view (table 1 +0xc0, +0xe0, +0x100, +0x120; table 0 +0x840 ..
// +0x8a0): with the word's top bit set its constants lie in the heap view at the word's low bits times
// 16, else at byte 0 of the raw view at that slot. Every s_buffer_load in the program has a constant
// offset (at most 1856): the byte offset is bounded only where it is added to the word's.
uint2 cbv_at(uint e, uint off)
{
    bool placed = (e >> 31u) != 0u;
    return uint2(min(placed ? HEAP_VIEW_SLOT : e, NULL_SLOT), (placed ? min((e << 4u) + off, MAX_BYTE) : off) >> 2u);
}
// A constant view read by an element index (buffer_load idxen at 0x168c, 0x4d14): the byte offset rounded
// down to a dword, bounded.
uint2 cbv_at_index(uint e, uint off)
{
    bool placed = (e >> 31u) != 0u;
    return uint2(min(placed ? HEAP_VIEW_SLOT : e, NULL_SLOT), min((placed ? (e << 4u) : 0u) + (off & 0xfffffffcu), MAX_BYTE) >> 2u);
}
// A raw buffer view (table 1 +0x0, +0x20, +0x80; table 0 +0x60, +0x120, +0x140, +0x1e0, +0x220,
// +0x260), sh its shift. At a byte offset the listing bounds (a constant, at most 1856; the tile list's
// at 0x98-0xa0, at most 248): the offset plus the shift, which neither wraps nor reaches the bound.
uint2 raw_const(uint e, uint sh, uint off) { return uint2(min(e, NULL_SLOT), (off + sh) >> 2u); }
// At an offset made from a lane's value (buffer_load idxen): the wrap test and the bound as translated.
uint2 raw_at(uint e, uint sh, uint off)
{
    uint x = off + sh;
    return uint2(min(e, NULL_SLOT), min(x < sh ? off : x, MAX_BYTE) >> 2u);
}
uint view_dword(uint2 w, uint k) { return heap_bab(w.x).Load((w.y + k) << 2u); }

// The element strides of the views read by index, as the translation takes them.
static const uint STRIDE_0_260 = 48u, STRIDE_0_60 = 32u, STRIDE_0_1e0 = 32u, STRIDE_0_220 = 4u, STRIDE_1_e0 = 16u;

// Typed views: table 0 +0xa0 (read), +0x780 (read and written).
uint typed_x(uint e, uint i) { return asuint(heap_buffer(min(e, NULL_SLOT)).Load(min(i, MAX_INDEX)).x); }
uint typed_rw_x(uint e, uint i) { return asuint(heap_rwbuffer(min(e, NULL_SLOT))[min(i, MAX_INDEX)].x); }
void typed_rw_store(uint e, uint i, uint w) { heap_rwbuffer(min(e, NULL_SLOT))[min(i, MAX_INDEX)] = asfloat(uint4(w, w, w, w)); }

// Textures from a table, and from the heap at a byte offset the code computes (s_load from s[6:7] at
// 0x30f0, 0x6774: a constant of table 0 +0x880 shifted left 5 at 0x30ec, 0x6770): one bound on the slot.
Texture2D<float4> tex(uint e) { return heap_texture(min(e, NULL_SLOT)); }
Texture2DArray<float4> tex_array(uint e) { return heap_texture_array(min(e, NULL_SLOT)); }
RWTexture2D<float4> rwtex(uint e) { return heap_rwtexture(min(e, NULL_SLOT)); }
Texture2D<float4> heap_tex(uint x) { return heap_texture(min(x >> 5u, TITLE_SLOTS_END)); }

// ---------------------------------------------------------------------------------------------------
// The console's operations, as the translation computes them (larp-shader emit/lower.rs).

float fadd(float a, float b) { precise float r = a + b; return r; }
float fsub(float a, float b) { precise float r = a - b; return r; }
float fmul(float a, float b) { precise float r = a * b; return r; }
float fneg(float a) { precise float r = -0.0f - a; return r; }
float fmad(float a, float b, float c) { precise float r = mad(a, b, c); return r; }
// v_mul_legacy_f32: 0 times anything is +0.
float mul_legacy(float a, float b) { precise float p = a * b; return (a == 0.0f || b == 0.0f) ? 0.0f : p; }
// v_max_f32 / v_min_f32: -0 orders below +0.
float vmax(float a, float b)
{
    precise float r = max(a, b);
    uint ia = asuint(a), ib = asuint(b);
    return ((ia | ib) & 0x7fffffffu) == 0u ? asfloat(ia & ib) : r;
}
float vmin(float a, float b)
{
    precise float r = min(a, b);
    uint ia = asuint(a), ib = asuint(b);
    return ((ia | ib) & 0x7fffffffu) == 0u ? asfloat(ia | ib) : r;
}
// Where the two zeros of opposite sign cannot both come (0x...: the header, "Float forms").
float pmax(float a, float b) { precise float r = max(a, b); return r; }
float pmin(float a, float b) { precise float r = min(a, b); return r; }
// v_max_f32 of +0 and x: +0 for -0, +0, a NaN and every x below 0.
float max_zero(float x) { precise float r = x > 0.0f ? x : 0.0f; return r; }
bool is_nan(float x) { return (asuint(x) & 0x7fffffffu) > 0x7f800000u; }
// v_med3_f32: with a NaN among them, the least of the three.
float med3_f32(float a, float b, float c)
{
    precise float lo = min(a, b);
    precise float hi = max(a, b);
    precise float median = max(lo, min(hi, c));
    precise float least = min(lo, c);
    return (is_nan(a) || is_nan(b) || is_nan(c)) ? least : median;
}
float rcp_(float a) { precise float r = 1.0f / a; return r; }
float rsq_(float a) { precise float r = rsqrt(a); return r; }
float sqrt_(float a) { precise float r = sqrt(a); return r; }
float exp2_(float a) { precise float r = exp2(a); return r; }
float log2_(float a) { precise float r = log2(a); return r; }
float trunc_(float a) { precise float r = trunc(a); return r; }
// v_fract_f32: never 1.0.
float fract_(float a) { precise float r = frac(a); return r >= 1.0f ? asfloat(0x3f7fffffu) : r; }
// v_sin_f32 / v_cos_f32 of an angle in turns.
float sin_turns(float x)
{
    precise float part = (x == 0.0f) ? x : x - round(x);
    precise float r = sin(part * 6.28318548f);
    return abs(part) == 0.5f ? 0.0f : r;
}
float cos_turns(float x)
{
    precise float part = (x == 0.0f) ? x : x - round(x);
    precise float r = cos(part * 6.28318548f);
    return abs(part) == 0.25f ? 0.0f : r;
}
uint bfe_u32(uint a, uint off, uint w)
{
    uint m = w >= 32u ? 0xffffffffu : ((1u << (w & 31u)) - 1u);
    return (a >> (off & 31u)) & m;
}
int med3_i32_(int a, int b, int c) { int lo = min(a, b), hi = max(a, b); return max(lo, min(hi, c)); }
uint med3_i32(uint a, uint b, uint c) { return uint(med3_i32_(int(a), int(b), int(c))); }
uint mul_hi_u32(uint a, uint b) { return uint((uint64_t(a) * uint64_t(b)) >> 32u); }

[numthreads(256, 1, 1)]
void main(uint3 group_id : SV_GroupID, uint gi : SV_GroupIndex)
{
    // The console's registers (the header: "The code").
    uint v0 = 0u, v1 = 0u, v2 = 0u, v3 = 0u, v4 = 0u, v5 = 0u, v6 = 0u, v7 = 0u, v8 = 0u, v9 = 0u, v10 = 0u,
        v11 = 0u, v12 = 0u, v13 = 0u, v14 = 0u, v15 = 0u, v16 = 0u, v17 = 0u, v18 = 0u, v19 = 0u, v20 = 0u,
        v21 = 0u, v22 = 0u, v23 = 0u, v24 = 0u, v25 = 0u, v26 = 0u, v27 = 0u, v28 = 0u, v29 = 0u, v30 = 0u,
        v31 = 0u, v32 = 0u, v33 = 0u, v34 = 0u, v35 = 0u, v36 = 0u, v37 = 0u, v38 = 0u, v39 = 0u, v40 = 0u,
        v41 = 0u, v42 = 0u, v43 = 0u, v44 = 0u, v45 = 0u, v46 = 0u, v47 = 0u, v48 = 0u, v49 = 0u, v50 = 0u,
        v51 = 0u, v52 = 0u, v53 = 0u, v54 = 0u, v55 = 0u;
    uint s0 = 0u, s1 = 0u, s2 = 0u, s3 = 0u, s7 = 0u, s8 = 0u, s9 = 0u, s10 = 0u, s11 = 0u, s12 = 0u, s13 = 0u,
        s14 = 0u, s15 = 0u, s16 = 0u, s17 = 0u, s18 = 0u, s19 = 0u, s20 = 0u, s21 = 0u, s22 = 0u, s23 = 0u,
        s24 = 0u, s25 = 0u, s26 = 0u, s27 = 0u, s28 = 0u, s29 = 0u, s30 = 0u, s31 = 0u, s32 = 0u, s33 = 0u,
        s34 = 0u, s35 = 0u, s36 = 0u, s37 = 0u, s38 = 0u, s39 = 0u, s40 = 0u, s41 = 0u, s42 = 0u, s43 = 0u,
        s44 = 0u, s45 = 0u, s46 = 0u, s47 = 0u, s48 = 0u, s49 = 0u, s50 = 0u, s51 = 0u, s52 = 0u, s53 = 0u,
        s54 = 0u, s55 = 0u, s56 = 0u, s57 = 0u, s58 = 0u, s59 = 0u, s64 = 0u, s65 = 0u, s66 = 0u, s67 = 0u,
        s68 = 0u, s69 = 0u, s70 = 0u, s71 = 0u, s74 = 0u, s82 = 0u, s83 = 0u, s84 = 0u, s85 = 0u, s86 = 0u,
        s87 = 0u, s88 = 0u, s89 = 0u;
    bool m0 = false, m2 = false, m6 = false, m8 = false, m10 = false, m12 = false, m14 = false, m16 = false,
        m18 = false, m20 = false, m22 = false, m24 = false, m26 = false, m28 = false, m30 = false, m32 = false,
        m34 = false, m36 = false, m38 = false, m40 = false, m42 = false, m44 = false, m46 = false, m48 = false,
        m50 = false, m52 = false, m54 = false, m56 = false, m58 = false, m60 = false, m62 = false, m66 = false,
        m68 = false, m72 = false, m74 = false, m76 = false, m78 = false, m82 = false, m84 = false;
    bool ex = true, vcc = false, scc = false, live = true;
    bool j_005ec = false, j_00944 = false, j_00980 = false, j_00984 = false, j_009cc = false, j_009d4 = false,
        j_009e0 = false, j_009ec = false, j_009f0 = false, j_00d44 = false, j_00eb4 = false, j_00ec4 = false,
        j_00ecc = false, j_00f70 = false, j_00f7c = false, j_00fd8 = false, j_00fe0 = false, j_0121c = false,
        j_01250 = false, j_01360 = false, j_01494 = false, j_0150c = false, j_01518 = false, j_01564 = false,
        j_015b8 = false, j_0160c = false, j_01a2c = false, j_01a50 = false, j_01aa4 = false, j_01b08 = false,
        j_01ba4 = false, j_01be0 = false, j_01c94 = false, j_01ca4 = false, j_0255c = false, j_02568 = false,
        j_025b4 = false, j_02614 = false, j_02648 = false, j_02658 = false, j_026b4 = false, j_02a6c = false,
        j_02a74 = false, j_02aa0 = false, j_02ab0 = false, j_02b78 = false, j_02ba0 = false, j_02bd0 = false,
        j_02bf4 = false, j_02c1c = false, j_02c30 = false, j_02c5c = false, j_02c88 = false, j_02cf8 = false,
        j_02d30 = false, j_02d8c = false, j_02df4 = false, j_02e4c = false, j_02e90 = false, j_02f04 = false,
        j_03174 = false, j_0325c = false, j_03348 = false, j_03434 = false, j_0353c = false, j_03638 = false,
        j_03734 = false, j_03830 = false, j_0392c = false, j_03a28 = false, j_03b24 = false, j_03c08 = false,
        j_03c38 = false, j_03c88 = false, j_03d5c = false, j_03e34 = false, j_03f0c = false, j_04030 = false,
        j_04114 = false, j_041f8 = false, j_042dc = false, j_043c0 = false, j_044a4 = false, j_0458c = false,
        j_04660 = false, j_0468c = false, j_046b4 = false, j_046f0 = false, j_046f4 = false, j_048a4 = false,
        j_048d8 = false, j_049e8 = false, j_04b1c = false, j_04b94 = false, j_04ba0 = false, j_04bec = false,
        j_04c40 = false, j_04c94 = false, j_050b4 = false, j_050d8 = false, j_0512c = false, j_05190 = false,
        j_0522c = false, j_05268 = false, j_0531c = false, j_0532c = false, j_05be4 = false, j_05bf0 = false,
        j_05c3c = false, j_05c9c = false, j_05cd0 = false, j_05ce0 = false, j_05d3c = false, j_060f4 = false,
        j_060fc = false, j_06128 = false, j_06138 = false, j_06200 = false, j_06228 = false, j_06258 = false,
        j_0627c = false, j_062a4 = false, j_062b8 = false, j_062e4 = false, j_06310 = false, j_06380 = false,
        j_063b8 = false, j_06414 = false, j_0647c = false, j_064d4 = false, j_06518 = false, j_0658c = false,
        j_067fc = false, j_068e4 = false, j_069d0 = false, j_06abc = false, j_06bc4 = false, j_06cc0 = false,
        j_06dbc = false, j_06eb8 = false, j_06fb4 = false, j_070b0 = false, j_071ac = false, j_07290 = false,
        j_072c0 = false, j_07310 = false, j_073e4 = false, j_074bc = false, j_07594 = false, j_076b8 = false,
        j_0779c = false, j_07880 = false, j_07964 = false, j_07a48 = false, j_07b2c = false, j_07c14 = false,
        j_07ce8 = false, j_07d14 = false, j_07d3c = false, j_07d78 = false, j_07e70 = false;
    uint heap0 = 0u, heap1 = 0u;

    // The list words of the views (table, byte offset of the descriptor), each read once.
    uint e_0_60 = list_word(0u, 0x60u);
    uint e_0_a0 = list_word(0u, 0xa0u);
    uint e_0_120 = list_word(0u, 0x120u);
    uint e_0_140 = list_word(0u, 0x140u);
    uint e_0_1e0 = list_word(0u, 0x1e0u);
    uint e_0_220 = list_word(0u, 0x220u);
    uint e_0_260 = list_word(0u, 0x260u);
    uint e_0_2c0 = list_word(0u, 0x2c0u);
    uint e_0_320 = list_word(0u, 0x320u);
    uint e_0_340 = list_word(0u, 0x340u);
    uint e_0_360 = list_word(0u, 0x360u);
    uint e_0_380 = list_word(0u, 0x380u);
    uint e_0_3c0 = list_word(0u, 0x3c0u);
    uint e_0_3e0 = list_word(0u, 0x3e0u);
    uint e_0_420 = list_word(0u, 0x420u);
    uint e_0_440 = list_word(0u, 0x440u);
    uint e_0_480 = list_word(0u, 0x480u);
    uint e_0_4a0 = list_word(0u, 0x4a0u);
    uint e_0_4c0 = list_word(0u, 0x4c0u);
    uint e_0_4e0 = list_word(0u, 0x4e0u);
    uint e_0_520 = list_word(0u, 0x520u);
    uint e_0_540 = list_word(0u, 0x540u);
    uint e_0_560 = list_word(0u, 0x560u);
    uint e_0_5e0 = list_word(0u, 0x5e0u);
    uint e_0_680 = list_word(0u, 0x680u);
    uint e_0_6a0 = list_word(0u, 0x6a0u);
    uint e_0_6e0 = list_word(0u, 0x6e0u);
    uint e_0_720 = list_word(0u, 0x720u);
    uint e_0_740 = list_word(0u, 0x740u);
    uint e_0_760 = list_word(0u, 0x760u);
    uint e_0_780 = list_word(0u, 0x780u);
    uint e_0_7c0 = list_word(0u, 0x7c0u);
    uint e_0_7e0 = list_word(0u, 0x7e0u);
    uint e_0_840 = list_word(0u, 0x840u);
    uint e_0_860 = list_word(0u, 0x860u);
    uint e_0_880 = list_word(0u, 0x880u);
    uint e_0_8a0 = list_word(0u, 0x8a0u);
    uint e_1_0 = list_word(1u, 0x0u);
    uint e_1_20 = list_word(1u, 0x20u);
    uint e_1_80 = list_word(1u, 0x80u);
    uint e_1_c0 = list_word(1u, 0xc0u);
    uint e_1_e0 = list_word(1u, 0xe0u);
    uint e_1_100 = list_word(1u, 0x100u);
    uint e_1_120 = list_word(1u, 0x120u);
    uint sh_0_60 = view_shift(e_0_60);
    uint sh_0_120 = view_shift(e_0_120);
    uint sh_0_140 = view_shift(e_0_140);
    uint sh_0_1e0 = view_shift(e_0_1e0);
    uint sh_0_220 = view_shift(e_0_220);
    uint sh_0_260 = view_shift(e_0_260);
    uint sh_1_0 = view_shift(e_1_0);
    uint sh_1_20 = view_shift(e_1_20);
    uint sh_1_80 = view_shift(e_1_80);

    // table 1 +0x0 dwords 272..287 (0x1034, 0x1684, 0x2678, 0x2b1c; 0x4d0c, 0x5d00, 0x61a4)
    uint2 w_c_1_0_272 = raw_const(e_1_0, sh_1_0, 272u);
    uint c_1_0_272_0 = view_dword(w_c_1_0_272, 0u);
    uint c_1_0_272_1 = view_dword(w_c_1_0_272, 1u);
    uint c_1_0_272_2 = view_dword(w_c_1_0_272, 2u);
    uint c_1_0_272_3 = view_dword(w_c_1_0_272, 3u);
    // table 1 +0xe0 dwords 80..111 (0x13c4, 0x1b14, 0x1bbc; 0x4a4c, 0x519c, 0x5244)
    uint2 w_c_1_e0_80 = cbv_at(e_1_e0, 80u);
    uint c_1_e0_80_0 = view_dword(w_c_1_e0_80, 0u);
    uint c_1_e0_80_1 = view_dword(w_c_1_e0_80, 1u);
    uint c_1_e0_80_2 = view_dword(w_c_1_e0_80, 2u);
    uint c_1_e0_80_3 = view_dword(w_c_1_e0_80, 3u);
    uint c_1_e0_80_4 = view_dword(w_c_1_e0_80, 4u);
    uint c_1_e0_80_5 = view_dword(w_c_1_e0_80, 5u);
    uint c_1_e0_80_6 = view_dword(w_c_1_e0_80, 6u);
    uint c_1_e0_80_7 = view_dword(w_c_1_e0_80, 7u);

    // ---- 0x00-0x110: the tile. The console's first lane reads it and passes it to the wave
    // (v_readfirstlane at 0xc4, 0x104-0x10c); its address is the same for every thread, which reads it
    // itself. ----
    v0 = gi & 15u;                                    // the console's thread id x
    v1 = gi >> 4u;                                    // and y (the group is 16 x 16)
    v5 = gi & 63u;                                    // v_mbcnt (0x34, 0x50): the lane in its console wave
    {
        uint group = group_id.x + ud[1].w;            // s7 (0x48), with Other(260)
        uint2 w0 = cbv_at(e_1_c0, 0u);             // 0x7c
        uint k = (view_dword(w0, 0u) & 31u) << 3u;    // 0x98, 0xa0
        uint2 w1 = raw_const(e_1_20, sh_1_20, k);              // 0xa4
        uint tile = typed_rw_x(e_0_780, view_dword(w1, 0u) + group); // 0xb0, 0xb8
        s87 = (tile & 0xffu) << 4u;                   // 0xc8, 0xe4: x of the tile's first pixel
        s86 = ((tile >> 8u) & 0xffu) << 4u;           // 0xd0, 0xe0: its y
        s85 = tile >> 16u;                            // 0xd8: the tile's flags
    }

    // The words of the two exchanges below, cleared before either is written.
    if (gi < 8u) wave_flags[gi] = 0u;
    GroupMemoryBarrierWithGroupSync();

    if (live) {
        { uint2 w = raw_const(e_1_80, sh_1_80, 68u); s64 = view_dword(w, 0u); s65 = view_dword(w, 1u); s66 = view_dword(w, 2u); s67 = view_dword(w, 3u); } // 000fc
        s7 = 0x0u; // 00110
        if (ex) v0 = s87 + v0; // 00114
        if (ex) v1 = s86 + v1; // 00118
        if (ex) v3 = asuint(float(v0)); // 0011c
        if (ex) v4 = asuint(float(v1)); // 00120
        vcc = ex && (asfloat(s64) > asfloat(v3)); // 00128
        m0 = ex && (asfloat(s65) > asfloat(v4)); // 0012c
        m0 = vcc && m0; scc = m0; // 00134
        { bool t = m0; m0 = ex; ex = ex && t; scc = ex; } // 00138
        j_07e70 = j_07e70 || (!ex); live = !(!ex); // 0013c
    }
    if (live) {
        if (ex) v24 = asuint(float(int(v0))); // 00158
        if (ex) v29 = asuint(float(int(v1))); // 0015c
        if (ex) v2 = asuint(fadd(0.5f, asfloat(v24))); // 00178
        if (ex) v22 = uint(asfloat(v24)); // 0017c
        if (ex) v21 = uint(asfloat(v29)); // 00180
        if (ex) v7 = asuint(mul_legacy(asfloat(s66), asfloat(v2))); // 00194
        if (ex) v3 = asuint(fadd(0.5f, asfloat(v29))); // 001a0
        s88 = s85 & 0x2004u; scc = s88 != 0u; // 001a4
        s84 = 0x40b84a12u; // 001ac
        if (ex) v8 = asuint(fmad(asfloat(v7), 2.0f, -1.0f)); // 001b4
        scc = s88 == 0x0u; // 001bc
        if (ex) v9 = asuint(mul_legacy(asfloat(s67), asfloat(v3))); // 001c0
        { uint2 w = cbv_at(e_1_e0, 32u); s68 = view_dword(w, 0u); s69 = view_dword(w, 1u); s70 = view_dword(w, 2u); s71 = view_dword(w, 3u); } // 001c8
        if (ex) { float4 t = tex(e_0_680).Load(int3(uint2(v22, v21), 0)); v40 = asuint(t.x); v41 = asuint(t.y); v42 = asuint(t.z); v43 = asuint(t.w); } // 001d0
        { uint2 w = cbv_at(e_1_120, 32u); s0 = view_dword(w, 0u); s1 = view_dword(w, 1u); s2 = view_dword(w, 2u); s3 = view_dword(w, 3u); } // 001dc
        { uint2 w = cbv_at(e_1_120, 64u); s82 = view_dword(w, 0u); s83 = view_dword(w, 1u); } // 001e4
        if (ex) { float4 t = tex(e_0_3c0).Load(int3(uint2(v22, v21), 0)); v2 = asuint(t.w); } // 001ec
        if (ex) { float4 t = tex(e_0_560).Load(int3(uint2(v22, v21), 0)); v37 = asuint(t.x); v38 = asuint(t.z); v39 = asuint(t.w); } // 001f8
        if (ex) { float4 t = tex(e_0_540).Load(int3(uint2(v22, v21), 0)); v6 = asuint(t.x); } // 00204
        { uint2 w = cbv_at(e_1_120, 0u); s16 = view_dword(w, 0u); s17 = view_dword(w, 1u); s18 = view_dword(w, 2u); s19 = view_dword(w, 3u); s20 = view_dword(w, 4u); s21 = view_dword(w, 5u); s22 = view_dword(w, 6u); s23 = view_dword(w, 7u); } // 00214
        { uint2 w = cbv_at(e_1_e0, 0u); s8 = view_dword(w, 0u); s9 = view_dword(w, 1u); s10 = view_dword(w, 2u); s11 = view_dword(w, 3u); s12 = view_dword(w, 4u); s13 = view_dword(w, 5u); s14 = view_dword(w, 6u); s15 = view_dword(w, 7u); } // 0021c
        if (ex) v10 = asuint(fmad(asfloat(v9), -2.0f, 1.0f)); // 00224
        { uint2 w = raw_const(e_0_140, sh_0_140, 308u); s88 = view_dword(w, 0u); } // 0022c
        if (ex) { float4 t = tex(e_0_320).Load(int3(uint2(v22, v21), 0)); v13 = asuint(t.y); } // 00234
        m76 = scc ? ex : false; // 00240
        if (ex) { float4 t = tex(e_0_440).Load(int3(uint2(v22, v21), 0)); v3 = asuint(t.y); v4 = asuint(t.z); v5 = asuint(t.w); } // 00244
        s3 = s85 & 0x8u; scc = s3 != 0u; // 00254
        scc = s3 == 0x0u; // 00258
        m72 = scc ? ex : false; // 0025c
        if (ex) v8 = asuint(fadd(asfloat(s82), asfloat(v8))); // 00260
        if (ex) v10 = asuint(fadd(asfloat(s83), asfloat(v10))); // 00264
        if (ex) v8 = asuint(mul_legacy(asfloat(s19), asfloat(v8))); // 00268
        if (ex) v10 = asuint(mul_legacy(asfloat(s23), asfloat(v10))); // 0026c
        if (ex) v15 = asuint(mul_legacy(asfloat(s16), asfloat(v8))); // 00270
        if (ex) v16 = asuint(mul_legacy(asfloat(s17), asfloat(v8))); // 00274
        if (ex) v8 = asuint(mul_legacy(asfloat(s18), asfloat(v8))); // 00278
        if (ex) v15 = asuint(fmad(asfloat(s20), asfloat(v10), asfloat(v15))); // 0027c
        if (ex) v16 = asuint(fmad(asfloat(s21), asfloat(v10), asfloat(v16))); // 00280
        if (ex) v8 = asuint(fmad(asfloat(s22), asfloat(v10), asfloat(v8))); // 00284
        if (ex) v28 = asuint(fsub(asfloat(v15), asfloat(s0))); // 00288
        if (ex) v25 = asuint(fsub(asfloat(v16), asfloat(s1))); // 0028c
        if (ex) v26 = asuint(fsub(asfloat(v8), asfloat(s2))); // 00290
        m0 = ex; // 00294
        if (ex) v31 = asuint(mul_legacy(asfloat(s8), asfloat(v28))); // 00298
        if (ex) v32 = asuint(mul_legacy(asfloat(s9), asfloat(v28))); // 0029c
        if (ex) v33 = asuint(mul_legacy(asfloat(s10), asfloat(v28))); // 002a0
        if (ex) v31 = asuint(fmad(asfloat(s12), asfloat(v25), asfloat(v31))); // 002a4
        if (ex) v32 = asuint(fmad(asfloat(s13), asfloat(v25), asfloat(v32))); // 002a8
        if (ex) v33 = asuint(fmad(asfloat(s14), asfloat(v25), asfloat(v33))); // 002ac
        if (ex) v31 = asuint(fmad(asfloat(s68), asfloat(v26), asfloat(v31))); // 002b0
        if (ex) v32 = asuint(fmad(asfloat(s69), asfloat(v26), asfloat(v32))); // 002b4
        if (ex) v33 = asuint(fmad(asfloat(s70), asfloat(v26), asfloat(v33))); // 002b8
        if (ex) v11 = asuint(mul_legacy(255.0f, asfloat(v41))); // 002c0
        if (ex) v12 = asuint(mul_legacy(255.0f, asfloat(v42))); // 002c8
        if (ex) v14 = asuint(mul_legacy(255.0f, asfloat(v43))); // 002d0
        if (ex) v2 = asuint(mul_legacy(255.0f, asfloat(v2))); // 002dc
        if (ex) v15 = asuint(fmad(asfloat(v37), asfloat(s84), -2.879521f)); // 002e8
        if (ex) v11 = uint(asfloat(v11)); // 002f4
        if (ex) v12 = uint(asfloat(v12)); // 002f8
        if (ex) v14 = uint(asfloat(v14)); // 002fc
        if (ex) v16 = asuint(mul_legacy(255.0f, asfloat(v38))); // 00300
        if (ex) v11 = (v12 << (0x8u & 31u)) | v11; // 00308
        if (ex) v12 = (v14 << (0x10u & 31u)) | v11; // 00310
        if (ex) v11 = 0xfffu & v11; // 00318
        if (ex) v12 = bfe_u32(v12, 0xcu, 0xcu); // 00320
        if (ex) v11 = asuint(float(v11)); // 00328
        if (ex) v12 = asuint(float(v12)); // 0032c
        if (ex) v11 = asuint(fmad(0.000488400517f, asfloat(v11), -1.0f)); // 00330
        if (ex) v12 = asuint(fmad(0.000488400517f, asfloat(v12), -1.0f)); // 0033c
        if (ex) v14 = asuint(fsub(1.0f, abs(asfloat(v11)))); // 00348
        vcc = ex && (0.0f <= asfloat(v12)); // 00350
        if (ex) v20 = asuint(fsub(asfloat(v14), abs(asfloat(v12)))); // 00354
        if (ex) v17 = asuint(saturate(pmax(fneg(asfloat(v20)), fneg(asfloat(v20))))); // 0035c
        if (ex) v10 = vcc ? asuint(fneg(asfloat(v17))) : asuint(asfloat(v17)); // 00364
        vcc = ex && (0.0f <= asfloat(v11)); // 0036c
        if (ex) v19 = asuint(fadd(asfloat(v10), asfloat(v12))); // 00370
        if (ex) v18 = vcc ? asuint(fneg(asfloat(v17))) : asuint(asfloat(v17)); // 00374
        if (ex) v12 = asuint(fmad(asfloat(v37), 2.0f, -1.0f)); // 0037c
        if (ex) v17 = asuint(mul_legacy(255.0f, asfloat(v39))); // 00384
        if (ex) v8 = asuint(fadd(asfloat(v18), asfloat(v11))); // 0038c
        if (ex) v11 = asuint(mul_legacy(asfloat(v19), asfloat(v19))); // 00390
        if (ex) v12 = asuint(mul_legacy(asfloat(v15), abs(asfloat(v12)))); // 00394
        if (ex) v15 = uint(asfloat(v16)); // 0039c
        if (ex) v16 = uint(asfloat(v17)); // 003a0
        if (ex) v17 = 0x0u; // 003a4
        if (ex) v11 = asuint(fmad(asfloat(v8), asfloat(v8), asfloat(v11))); // 003a8
        if (ex) v35 = asuint(mul_legacy(asfloat(s88), asfloat(v12))); // 003ac
        if (ex) v30 = (v16 << (0x8u & 31u)) | v15; // 003b0
        if (ex) v11 = asuint(fmad(asfloat(v20), asfloat(v20), asfloat(v11))); // 003b8
        if (ex) v18 = asuint(rsq_(asfloat(v11))); // 003bc
        if (ex) v11 = uint(asfloat(v2)); // 003c0
        if (ex) v2 = 0x7fffffffu & v6; // 003c8
        if (ex) v27 = 0x1fu & v11; // 003d0
        if (ex) v11 = asuint(mul_legacy(asfloat(v8), asfloat(v18))); // 003d4
        if (ex) v12 = asuint(mul_legacy(asfloat(v19), asfloat(v18))); // 003d8
        if (ex) v10 = asuint(mul_legacy(asfloat(v18), asfloat(v20))); // 003dc
        ex = ex && (0x0u != v27); // 003e0
        j_005ec = j_005ec || (!ex); live = !(!ex); // 003e4
    }
    if (live) {
        if (ex) v17 = 0x1u; // 003e8
        m2 = ex; // 003ec
        ex = ex && (0x1u != v27); // 003f0
        j_005ec = j_005ec || (!ex); live = !(!ex); // 003f4
    }
    if (live) {
        if (ex) v17 = 0x4u; // 003f8
        m8 = ex; // 003fc
        ex = ex && (0x2u != v27); // 00400
        j_005ec = j_005ec || (!ex); live = !(!ex); // 00404
    }
    if (live) {
        if (ex) v17 = 0x2u; // 00408
        m10 = ex; // 0040c
        ex = ex && (0x3u != v27); // 00410
        j_005ec = j_005ec || (!ex); live = !(!ex); // 00414
    }
    if (live) {
        if (ex) v17 = 0x40u; // 00418
        m12 = ex; // 0041c
        ex = ex && (0x4u != v27); // 00420
        j_005ec = j_005ec || (!ex); live = !(!ex); // 00424
    }
    if (live) {
        if (ex) v17 = 0x10u; // 00428
        m14 = ex; // 0042c
        ex = ex && (0x5u != v27); // 00430
        j_005ec = j_005ec || (!ex); live = !(!ex); // 00434
    }
    if (live) {
        if (ex) v17 = 0x80u; // 00438
        m16 = ex; // 00440
        ex = ex && (0x6u != v27); // 00444
        j_005ec = j_005ec || (!ex); live = !(!ex); // 00448
    }
    if (live) {
        if (ex) v17 = 0x8u; // 0044c
        m18 = ex; // 00450
        ex = ex && (0x7u != v27); // 00454
        j_005ec = j_005ec || (!ex); live = !(!ex); // 00458
    }
    if (live) {
        if (ex) v17 = 0x1000u; // 0045c
        m20 = ex; // 00464
        ex = ex && (0x8u != v27); // 00468
        j_005ec = j_005ec || (!ex); live = !(!ex); // 0046c
    }
    if (live) {
        if (ex) v17 = 0x200u; // 00470
        m22 = ex; // 00478
        ex = ex && (0x9u != v27); // 0047c
        j_005ec = j_005ec || (!ex); live = !(!ex); // 00480
    }
    if (live) {
        if (ex) v17 = 0x4000u; // 00484
        m24 = ex; // 0048c
        ex = ex && (0xau != v27); // 00490
        j_005ec = j_005ec || (!ex); live = !(!ex); // 00494
    }
    if (live) {
        if (ex) v17 = 0x8000u; // 00498
        m26 = ex; // 004a0
        ex = ex && (0xbu != v27); // 004a4
        j_005ec = j_005ec || (!ex); live = !(!ex); // 004a8
    }
    if (live) {
        if (ex) v17 = 0x18000u; // 004ac
        m28 = ex; // 004b4
        ex = ex && (0xcu != v27); // 004b8
        j_005ec = j_005ec || (!ex); live = !(!ex); // 004bc
    }
    if (live) {
        if (ex) v17 = 0x40000u; // 004c0
        m30 = ex; // 004c8
        ex = ex && (0x1cu != v27); // 004cc
        j_005ec = j_005ec || (!ex); live = !(!ex); // 004d0
    }
    if (live) {
        if (ex) v17 = 0x2020u; // 004d4
        m32 = ex; // 004dc
        ex = ex && (0x1du != v27); // 004e0
        j_005ec = j_005ec || (!ex); live = !(!ex); // 004e4
    }
    if (live) {
        if (ex) v17 = 0x5u; // 004e8
        m34 = ex; // 004ec
        ex = ex && (0xdu != v27); // 004f0
        j_005ec = j_005ec || (!ex); live = !(!ex); // 004f4
    }
    if (live) {
        if (ex) v17 = 0x8001u; // 004f8
        m36 = ex; // 00500
        ex = ex && (0xeu != v27); // 00504
        j_005ec = j_005ec || (!ex); live = !(!ex); // 00508
    }
    if (live) {
        if (ex) v17 = 0x18001u; // 0050c
        m38 = ex; // 00514
        ex = ex && (0xfu != v27); // 00518
        j_005ec = j_005ec || (!ex); live = !(!ex); // 0051c
    }
    if (live) {
        if (ex) v17 = 0x3u; // 00520
        m40 = ex; // 00524
        ex = ex && (0x10u != v27); // 00528
        j_005ec = j_005ec || (!ex); live = !(!ex); // 0052c
    }
    if (live) {
        if (ex) v17 = 0x1001u; // 00530
        m42 = ex; // 00538
        ex = ex && (0x11u != v27); // 0053c
        j_005ec = j_005ec || (!ex); live = !(!ex); // 00540
    }
    if (live) {
        if (ex) v17 = 0xcu; // 00544
        m44 = ex; // 00548
        ex = ex && (0x12u != v27); // 0054c
        j_005ec = j_005ec || (!ex); live = !(!ex); // 00550
    }
    if (live) {
        if (ex) v17 = 0x2cu; // 00554
        m46 = ex; // 00558
        ex = ex && (0x13u != v27); // 0055c
        j_005ec = j_005ec || (!ex); live = !(!ex); // 00560
    }
    if (live) {
        if (ex) v17 = 0xau; // 00564
        m48 = ex; // 00568
        ex = ex && (0x14u != v27); // 0056c
        j_005ec = j_005ec || (!ex); live = !(!ex); // 00570
    }
    if (live) {
        if (ex) v17 = 0x422u; // 00574
        m50 = ex; // 0057c
        ex = ex && (0x15u != v27); // 00580
        j_005ec = j_005ec || (!ex); live = !(!ex); // 00584
    }
    if (live) {
        if (ex) v17 = 0x622u; // 00588
        m52 = ex; // 00590
        ex = ex && (0x16u != v27); // 00594
        j_005ec = j_005ec || (!ex); live = !(!ex); // 00598
    }
    if (live) {
        if (ex) v17 = 0x240u; // 0059c
        m54 = ex; // 005a4
        ex = ex && (0x17u != v27); // 005a8
        j_005ec = j_005ec || (!ex); live = !(!ex); // 005ac
    }
    if (live) {
        if (ex) v17 = 0x8040u; // 005b0
        m56 = ex; // 005b8
        ex = ex && (0x18u != v27); // 005bc
        if (ex) v17 = 0x8200u; // 005c0
        m58 = ex; // 005c8
        ex = ex && (0x19u != v27); // 005cc
        vcc = ex && (0x1bu == v27); // 005d0
        if (ex) v6 = vcc ? 0x21010u : 0x0u; // 005d4
        vcc = ex && (0x1au != v27); // 005e0
        if (ex) v17 = vcc ? v6 : 0x21000u; // 005e4
    }
    live = live || j_005ec; // 005ec
    if (live) {
        ex = m0; // 005ec
        if (ex) v8 = asuint(fadd(asfloat(s64), -1.0f)); // 005f0
        if (ex) v6 = asuint(float(int(v22))); // 005f8
        if (ex) v14 = asuint(fadd(asfloat(s65), -1.0f)); // 00604
        if (ex) v38 = v5; // 00610
        if (ex) v23 = uint(int(asfloat(v8))); // 00614
        vcc = ex && (asfloat(v6) == asfloat(v8)); // 00618
        if (ex) v6 = asuint(fmul(fadd(asfloat(v6), 0.5f), 2.0f)); // 0061c
        if (ex) v15 = uint(int(asfloat(v14))); // 00624
        m24 = ex; // 00628
        if (ex) v8 = med3_i32(v22, 0x0u, v23); // 0062c
        if (ex) v18 = vcc ? 0xffffffffu : 0x1u; // 00634
        if (ex) v6 = asuint(fmad(asfloat(v6), asfloat(s66), -1.0f)); // 0063c
        if (ex) v20 = med3_i32(v21, 0x0u, v15); // 00644
        if (ex) v16 = v18 + v22; // 0064c
        if (ex) v19 = med3_i32(v16, 0x0u, v23); // 00650
        if (ex) { float4 t = tex(e_0_540).Load(int3(uint2(v19, v20), 0)); v16 = asuint(t.x); } // 0065c
        if (ex) v19 = asuint(float(int(v21))); // 00664
        vcc = ex && (asfloat(v19) == asfloat(v14)); // 00668
        if (ex) v20 = vcc ? 0xffffffffu : 0x1u; // 0066c
        if (ex) v14 = v20 + v21; // 00674
        vcc = ex && (v18 != v20); // 00678
        if (ex) v14 = med3_i32(v14, 0x0u, v15); // 0067c
        if (ex) v15 = asuint(fmul(asfloat(asuint(float(int(v20)))), 2.0f)); // 00684
        if (ex) { float4 t = tex(e_0_540).Load(int3(uint2(v8, v14), 0)); v8 = asuint(t.x); } // 0068c
        if (ex) v14 = asuint(fmul(fadd(asfloat(v19), 0.5f), 2.0f)); // 006a0
        if (ex) v14 = asuint(fmad(fneg(asfloat(v14)), asfloat(s67), 1.0f)); // 006a8
        { uint2 w = raw_const(e_1_80, sh_1_80, 8u); s8 = view_dword(w, 0u); s9 = view_dword(w, 1u); s10 = view_dword(w, 2u); s11 = view_dword(w, 3u); s12 = view_dword(w, 4u); s13 = view_dword(w, 5u); s14 = view_dword(w, 6u); s15 = view_dword(w, 7u); } // 006b4
        { uint2 w = raw_const(e_1_80, sh_1_80, 40u); s0 = view_dword(w, 0u); s1 = view_dword(w, 1u); s2 = view_dword(w, 2u); s3 = view_dword(w, 3u); } // 006bc
        if (ex) v34 = asuint(fadd(asfloat(s9), 1.0f)); // 006c8
        if (ex) v19 = asuint(fmad(asfloat(s11), asfloat(v14), asfloat(s12))); // 006d0
        if (ex) v23 = asuint(fmad(asfloat(s14), asfloat(v14), asfloat(s15))); // 006d8
        if (ex) v36 = asuint(fmad(asfloat(v14), asfloat(s1), asfloat(s2))); // 006e0
        if (ex) v14 = asuint(fmad(fneg(asfloat(v15)), asfloat(s67), asfloat(v14))); // 006e8
        if (ex) v15 = asuint(fmul(asfloat(asuint(float(int(v18)))), 2.0f)); // 006f0
        if (ex) v2 = asuint(fsub(asfloat(v34), asfloat(v2))); // 006f8
        if (ex) v39 = asuint(fmad(asfloat(s11), asfloat(v14), asfloat(s12))); // 006fc
        if (ex) v41 = asuint(fmad(asfloat(s14), asfloat(v14), asfloat(s15))); // 00704
        if (ex) v42 = asuint(fmad(asfloat(v14), asfloat(s1), asfloat(s2))); // 0070c
        if (ex) v15 = asuint(fmad(asfloat(v15), asfloat(s66), asfloat(v6))); // 00714
        if (ex) v2 = asuint(rcp_(asfloat(v2))); // 0071c
        if (ex) v39 = asuint(fmad(asfloat(s10), asfloat(v6), asfloat(v39))); // 00720
        if (ex) v41 = asuint(fmad(asfloat(s13), asfloat(v6), asfloat(v41))); // 00724
        if (ex) v42 = asuint(fmad(asfloat(s0), asfloat(v6), asfloat(v42))); // 00728
        if (ex) v19 = asuint(fmad(asfloat(s10), asfloat(v15), asfloat(v19))); // 0072c
        if (ex) v23 = asuint(fmad(asfloat(s13), asfloat(v15), asfloat(v23))); // 00730
        if (ex) v36 = asuint(fmad(asfloat(s0), asfloat(v15), asfloat(v36))); // 00734
        if (ex) v2 = asuint(mul_legacy(asfloat(s8), asfloat(v2))); // 00738
        if (ex) v14 = asuint(mul_legacy(asfloat(v2), asfloat(v25))); // 0073c
        if (ex) v15 = asuint(mul_legacy(asfloat(v2), asfloat(v26))); // 00740
        if (ex) v6 = asuint(fsub(asfloat(v34), abs(asfloat(v16)))); // 00748
        if (ex) v16 = asuint(mul_legacy(asfloat(v2), asfloat(v28))); // 00750
        if (ex) v6 = asuint(rcp_(asfloat(v6))); // 00754
        if (ex) v6 = asuint(mul_legacy(asfloat(s8), asfloat(v6))); // 00758
        if (ex) v19 = asuint(fmad(asfloat(v19), asfloat(v6), fneg(asfloat(v16)))); // 0075c
        if (ex) v23 = asuint(fmad(asfloat(v23), asfloat(v6), fneg(asfloat(v14)))); // 00764
        if (ex) v6 = asuint(fmad(asfloat(v36), asfloat(v6), fneg(asfloat(v15)))); // 0076c
        if (ex) v8 = asuint(fsub(asfloat(v34), abs(asfloat(v8)))); // 00778
        if (ex) v8 = asuint(rcp_(asfloat(v8))); // 00780
        if (ex) v8 = asuint(mul_legacy(asfloat(s8), asfloat(v8))); // 00784
        if (ex) v36 = asuint(fmad(asfloat(v42), asfloat(v8), fneg(asfloat(v15)))); // 00788
        if (ex) v39 = asuint(fmad(asfloat(v39), asfloat(v8), fneg(asfloat(v16)))); // 00790
        if (ex) v8 = asuint(fmad(asfloat(v41), asfloat(v8), fneg(asfloat(v14)))); // 00798
        if (ex) v41 = asuint(mul_legacy(asfloat(v36), asfloat(v23))); // 007a0
        if (ex) v41 = asuint(fmad(asfloat(v8), asfloat(v6), fneg(asfloat(v41)))); // 007a4
        if (ex) v6 = asuint(mul_legacy(asfloat(v39), asfloat(v6))); // 007ac
        if (ex) v8 = asuint(mul_legacy(asfloat(v8), asfloat(v19))); // 007b0
        if (ex) v6 = asuint(fmad(asfloat(v36), asfloat(v19), fneg(asfloat(v6)))); // 007b4
        if (ex) v8 = asuint(fmad(asfloat(v39), asfloat(v23), fneg(asfloat(v8)))); // 007bc
        if (ex) v19 = vcc ? 0xbf800000u : 0x3f800000u; // 007c4
        if (ex) v36 = asuint(fsub(1.0f, asfloat(v40))); // 007cc
        if (ex) v39 = 0x80u & v17; // 007d0
        if (ex) v18 = asuint(mul_legacy(asfloat(v6), asfloat(v6))); // 007d8
        if (ex) v18 = asuint(fmad(asfloat(v41), asfloat(v41), asfloat(v18))); // 007dc
        if (ex) v18 = asuint(fmad(asfloat(v8), asfloat(v8), asfloat(v18))); // 007e0
        if (ex) v18 = asuint(rsq_(asfloat(v18))); // 007e4
        if (ex) v23 = asuint(mul_legacy(asfloat(v18), asfloat(v19))); // 007e8
        if (ex) v6 = asuint(mul_legacy(asfloat(v23), asfloat(v6))); // 007ec
        if (ex) v18 = asuint(mul_legacy(asfloat(v23), asfloat(v41))); // 007f0
        if (ex) v8 = asuint(mul_legacy(asfloat(v23), asfloat(v8))); // 007f4
        if (ex) v20 = asuint(mul_legacy(asfloat(v6), asfloat(v6))); // 007f8
        if (ex) v20 = asuint(fmad(asfloat(v18), asfloat(v18), asfloat(v20))); // 007fc
        if (ex) v20 = asuint(fmad(asfloat(v8), asfloat(v8), asfloat(v20))); // 00800
        if (ex) v23 = asuint(rsq_(asfloat(v20))); // 00804
        if (ex) v20 = asuint(mul_legacy(asfloat(v18), asfloat(v23))); // 00808
        if (ex) v18 = asuint(mul_legacy(asfloat(v6), asfloat(v23))); // 0080c
        if (ex) v19 = asuint(mul_legacy(asfloat(v8), asfloat(v23))); // 00810
        ex = ex && (0x0u == v39); // 00814
        j_00fe0 = j_00fe0 || (!ex); live = !(!ex); // 00818
    }
    if (live) {
        if (ex) v6 = 0x2400u & v17; // 0081c
        m26 = ex; // 00824
        ex = ex && (0x0u == v6); // 00828
        j_009f0 = j_009f0 || (!ex); live = !(!ex); // 0082c
    }
    if (live) {
        if (ex) v4 = 0x5u & v17; // 00830
        if (ex) v3 = 0x0u; // 00834
        m8 = ex; // 00838
        ex = ex && (0x5u != v4); // 0083c
        j_009ec = j_009ec || (!ex); live = !(!ex); // 00840
    }
    if (live) {
        if (ex) v3 = 0x8001u & v17; // 00844
        if (ex) v4 = 0x3u & v17; // 0084c
        if (ex) v6 = 0x1001u & v17; // 00850
        m2 = ex && (0x8001u == v3); // 00858
        vcc = ex && (0x3u == v4); // 00864
        m0 = ex && (0x1001u == v6); // 00868
        if (ex) v3 = 0x0u; // 00874
        m2 = m2 || vcc; scc = m2; // 00878
        m0 = m0 || m2; scc = m0; // 0087c
        m0 = m0 != true; scc = m0; // 00880
        { bool t = m0; m2 = ex; ex = ex && t; scc = ex; } // 00884
        j_009ec = j_009ec || (!ex); live = !(!ex); // 00888
    }
    if (live) {
        if (ex) v3 = 0xcu & v17; // 0088c
        m10 = ex; // 00890
        ex = ex && (0xcu == v3); // 00894
        if (ex) v3 = 0x10u | v17; // 00898
        vcc = ex && (0.0f < asfloat(v5)); // 0089c
        if (ex) v4 = vcc ? v3 : v17; // 008a0
        ex = m10 && !ex; scc = ex; // 008a4
        j_009e0 = j_009e0 || (!ex); live = !(!ex); // 008a8
    }
    if (live) {
        if (ex) v3 = 0xau & v17; // 008ac
        m12 = ex; // 008b0
        ex = ex && (0xau == v3); // 008b4
        if (ex) v3 = 0x10u | v17; // 008b8
        vcc = ex && (0.0f < asfloat(v5)); // 008bc
        if (ex) v4 = vcc ? v3 : v17; // 008c0
        ex = m12 && !ex; scc = ex; // 008c4
        j_009e0 = j_009e0 || (!ex); live = !(!ex); // 008c8
    }
    if (live) {
        if (ex) v4 = 0x8040u & v17; // 008cc
        if (ex) v3 = 0x0u; // 008d4
        m14 = ex; // 008d8
        ex = ex && (0x8040u != v4); // 008dc
        j_009d4 = j_009d4 || (!ex); live = !(!ex); // 008e4
    }
    if (live) {
        if (ex) v3 = 0x1000u & v17; // 008e8
        m16 = ex; // 008f0
        ex = ex && (0x0u == v3); // 008f4
        j_00984 = j_00984 || (!ex); live = !(!ex); // 008f8
    }
    if (live) {
        if (ex) v3 = 0x10u & v17; // 008fc
        m18 = ex; // 00900
        ex = ex && (0x0u == v3); // 00904
        j_00944 = j_00944 || (!ex); live = !(!ex); // 00908
    }
    if (live) {
        if (ex) v6 = 0x4201u & v17; // 0090c
        if (ex) v3 = 0x0u; // 00914
        if (ex) v4 = v17; // 00918
        m20 = ex; // 0091c
        ex = ex && (0x0u == v6); // 00920
        vcc = ex && (0x0u != v17); // 00924
        m0 = ex && (0.0f < asfloat(v5)); // 00928
        if (ex) v4 = 0x10u | v17; // 00930
        vcc = m0 && vcc; scc = vcc; // 00934
        if (ex) v3 = vcc ? v5 : 0x0u; // 00938
        if (ex) v4 = vcc ? v4 : v17; // 0093c
        ex = m20; // 00940
    }
    live = live || j_00944; // 00944
    if (live) {
        ex = m18 && !ex; scc = ex; // 00944
        j_00980 = j_00980 || (!ex); live = !(!ex); // 00948
    }
    if (live) {
        m0 = ex; // 0094c
        ex = ex && (0x1bu == v27); // 00950
        if (ex) v3 = asuint(mul_legacy(255.0f, asfloat(v5))); // 00954
        if (ex) v3 = uint(asfloat(v3)); // 0095c
        if (ex) v3 = bfe_u32(v3, 0x4u, 0x4u); // 00960
        if (ex) v3 = asuint(float(v3 & 0xffu)); // 00968
        if (ex) v38 = asuint(mul_legacy(0.0666666701f, asfloat(v3))); // 0096c
        ex = m0; // 00974
        if (ex) v4 = v17; // 00978
        if (ex) v3 = v38; // 0097c
    }
    live = live || j_00980; // 00980
    if (live) {
        ex = m18; // 00980
    }
    live = live || j_00984; // 00984
    if (live) {
        ex = m16 && !ex; scc = ex; // 00984
        j_009cc = j_009cc || (!ex); live = !(!ex); // 00988
    }
    if (live) {
        if (ex) v4 = 0x20010u & v17; // 0098c
        if (ex) v3 = 0x0u; // 00994
        m0 = ex; // 00998
        ex = ex && (0x20010u == v4); // 0099c
        if (ex) v3 = asuint(mul_legacy(255.0f, asfloat(v5))); // 009a4
        if (ex) v3 = uint(asfloat(v3)); // 009ac
        if (ex) v3 = bfe_u32(v3, 0x4u, 0x4u); // 009b0
        if (ex) v3 = asuint(float(v3 & 0xffu)); // 009b8
        if (ex) v3 = asuint(mul_legacy(0.0666666701f, asfloat(v3))); // 009bc
        ex = m0; // 009c4
        if (ex) v4 = v17; // 009c8
    }
    live = live || j_009cc; // 009cc
    if (live) {
        ex = m16; // 009cc
        if (ex) v17 = v4; // 009d0
    }
    live = live || j_009d4; // 009d4
    if (live) {
        ex = m14; // 009d4
        if (ex) v4 = v17; // 009d8
        if (ex) v38 = v3; // 009dc
    }
    live = live || j_009e0; // 009e0
    if (live) {
        ex = m10; // 009e0
        if (ex) v17 = v4; // 009e4
        if (ex) v3 = v38; // 009e8
    }
    live = live || j_009ec; // 009ec
    if (live) {
        ex = m8; // 009ec
    }
    live = live || j_009f0; // 009f0
    if (live) {
        ex = m26 && !ex; scc = ex; // 009f0
        j_00fd8 = j_00fd8 || (!ex); live = !(!ex); // 009f4
    }
    if (live) {
        if (ex) v5 = asuint(float(v21)); // 00a10
        if (ex) v6 = asuint(float(v22)); // 00a14
        if (ex) v39 = 0x2000u & v17; // 00a18
        if (ex) v6 = asuint(fmad(asfloat(s64), asfloat(v5), asfloat(v6))); // 00a20
        if (ex) v5 = uint(asfloat(v6)); // 00a24
        if (ex) v6 = v5 >> (0x5u & 31u); // 00a28
        if (ex) v5 = 0x1u << (v5 & 31u); // 00a2c
        if (ex) { float4 t = tex(e_0_480).Load(int3(uint2(v22, v21), 0)); v44 = asuint(t.x); v45 = asuint(t.y); v46 = asuint(t.z); v47 = asuint(t.w); } // 00a38
        m20 = ex; // 00a48
        if (ex) v38 = typed_x(e_0_a0, v6); // 00a4c
        if (ex) { float4 t = tex(e_0_740).Load(int3(uint2(v22, v21), 0)); v40 = asuint(t.x); v41 = asuint(t.y); v42 = asuint(t.z); v43 = asuint(t.w); } // 00a54
        if (ex) v6 = asuint(mul_legacy(255.0f, asfloat(v44))); // 00a64
        if (ex) v8 = asuint(mul_legacy(255.0f, asfloat(v45))); // 00a6c
        if (ex) v23 = asuint(mul_legacy(255.0f, asfloat(v46))); // 00a74
        if (ex) v5 = v5 & v38; // 00a80
        if (ex) v6 = uint(asfloat(v6)); // 00a84
        if (ex) v8 = uint(asfloat(v8)); // 00a88
        if (ex) v23 = uint(asfloat(v23)); // 00a8c
        if (ex) v6 = (v8 << (0x8u & 31u)) | v6; // 00a90
        if (ex) v8 = (v23 << (0x10u & 31u)) | v6; // 00a98
        if (ex) v6 = 0xfffu & v6; // 00aa0
        if (ex) v8 = bfe_u32(v8, 0xcu, 0xcu); // 00aa8
        if (ex) v6 = asuint(float(v6)); // 00ab0
        if (ex) v8 = asuint(float(v8)); // 00ab4
        if (ex) v6 = asuint(fmad(0.000488400517f, asfloat(v6), -1.0f)); // 00ab8
        if (ex) v8 = asuint(fmad(0.000488400517f, asfloat(v8), -1.0f)); // 00ac4
        if (ex) v23 = asuint(fsub(1.0f, abs(asfloat(v6)))); // 00ad0
        vcc = ex && (0.0f <= asfloat(v8)); // 00ad8
        if (ex) v44 = asuint(fsub(asfloat(v23), abs(asfloat(v8)))); // 00adc
        if (ex) v23 = asuint(saturate(pmax(fneg(asfloat(v44)), fneg(asfloat(v44))))); // 00ae4
        if (ex) v38 = vcc ? asuint(fneg(asfloat(v23))) : asuint(asfloat(v23)); // 00aec
        vcc = ex && (0.0f <= asfloat(v6)); // 00af4
        if (ex) v38 = asuint(fadd(asfloat(v38), asfloat(v8))); // 00af8
        if (ex) v23 = vcc ? asuint(fneg(asfloat(v23))) : asuint(asfloat(v23)); // 00afc
        if (ex) v6 = asuint(fadd(asfloat(v23), asfloat(v6))); // 00b04
        if (ex) v23 = asuint(mul_legacy(asfloat(v38), asfloat(v38))); // 00b08
        if (ex) v23 = asuint(fmad(asfloat(v6), asfloat(v6), asfloat(v23))); // 00b0c
        if (ex) v23 = asuint(fmad(asfloat(v44), asfloat(v44), asfloat(v23))); // 00b10
        if (ex) v45 = asuint(rsq_(asfloat(v23))); // 00b14
        if (ex) v23 = asuint(fsub(1.0f, asfloat(v47))); // 00b18
        if (ex) v8 = asuint(mul_legacy(asfloat(v6), asfloat(v45))); // 00b1c
        if (ex) v38 = asuint(mul_legacy(asfloat(v38), asfloat(v45))); // 00b20
        if (ex) v6 = asuint(mul_legacy(asfloat(v45), asfloat(v44))); // 00b24
        ex = ex && (0x0u == v39); // 00b28
        j_00ecc = j_00ecc || (!ex); live = !(!ex); // 00b2c
    }
    if (live) {
        if (ex) v39 = v17 >> (0xau & 31u); // 00b30
        if (ex) v44 = 0x0u; // 00b34
        m22 = ex; // 00b38
        if (ex) v43 = 0x1u & v39; // 00b40
        if (ex) v39 = 0x0u; // 00b44
        ex = ex && (0x1u == v43); // 00b48
        j_00ec4 = j_00ec4 || (!ex); live = !(!ex); // 00b4c
    }
    if (live) {
        if (ex) v35 = asuint(mul_legacy(255.0f, asfloat(v37))); // 00b50
        if (ex) v37 = asuint(mul_legacy(255.0f, asfloat(v41))); // 00b58
        if (ex) v41 = 0x0u; // 00b68
        if (ex) v47 = 0x3f800000u; // 00b6c
        if (ex) v39 = uint(asfloat(v35)); // 00b70
        if (ex) v35 = asuint(mul_legacy(255.0f, asfloat(v40))); // 00b74
        if (ex) v40 = uint(asfloat(v37)); // 00b7c
        if (ex) v44 = v41; // 00b80
        if (ex) v45 = v47; // 00b84
        if (ex) v39 = bfe_u32(v39, 0x6u, 0x1u); // 00b88
        if (ex) v35 = uint(asfloat(v35)); // 00b90
        if (ex) v37 = v40 << (0x8u & 31u); // 00b94
        if (ex) v43 = v41; // 00b98
        if (ex) v48 = v41; // 00b9c
        if (ex) v46 = v41; // 00ba0
        if (ex) v49 = v47; // 00ba4
        if (ex) v37 = (v37 & 0x700u) | v35; // 00ba8
        if (ex) v35 = 0x8u & v40; // 00bb4
        if (ex) v40 = v41; // 00bb8
        if (ex) v50 = v10; // 00bbc
        if (ex) v51 = v12; // 00bc0
        if (ex) v52 = v11; // 00bc4
        vcc = ex && (0x0u == v35); // 00bc8
        m28 = ex; // 00bcc
        if (ex) v35 = vcc ? v42 : 0x0u; // 00bd0
        ex = ex && (0x7ffu != v37); // 00bd4
        j_00d44 = j_00d44 || (!ex); live = !(!ex); // 00bdc
    }
    if (live) {
        if (ex) v50 = v10; // 00be8
        if (ex) v51 = v12; // 00bec
        if (ex) v52 = v11; // 00bf0
        m30 = ex; // 00bf4
        if (ex) { uint2 w = raw_at(e_0_1e0, sh_0_1e0, v37 * STRIDE_0_1e0 + 0u); v53 = view_dword(w, 0u); v54 = view_dword(w, 1u); v55 = view_dword(w, 2u); } // 00bfc
        if (ex) { uint2 w = raw_at(e_0_1e0, sh_0_1e0, v37 * STRIDE_0_1e0 + 12u); v43 = view_dword(w, 0u); v44 = view_dword(w, 1u); v45 = view_dword(w, 2u); } // 00c04
        if (ex) v40 = asuint(mul_legacy(asfloat(v54), asfloat(v44))); // 00c10
        if (ex) v40 = asuint(fmad(asfloat(v53), asfloat(v43), asfloat(v40))); // 00c14
        if (ex) v40 = asuint(fmad(asfloat(v55), asfloat(v45), asfloat(v40))); // 00c18
        if (ex) v41 = asuint(fmad(asfloat(v44), fneg(asfloat(v40)), asfloat(v54))); // 00c1c
        if (ex) v47 = asuint(fmad(asfloat(v43), fneg(asfloat(v40)), asfloat(v53))); // 00c24
        if (ex) v40 = asuint(fmad(asfloat(v45), fneg(asfloat(v40)), asfloat(v55))); // 00c2c
        if (ex) v46 = asuint(mul_legacy(asfloat(v41), asfloat(v41))); // 00c34
        if (ex) v46 = asuint(fmad(asfloat(v47), asfloat(v47), asfloat(v46))); // 00c38
        if (ex) v46 = asuint(fmad(asfloat(v40), asfloat(v40), asfloat(v46))); // 00c3c
        if (ex) v48 = asuint(rsq_(asfloat(v46))); // 00c40
        if (ex) v49 = asuint(mul_legacy(asfloat(v47), asfloat(v48))); // 00c44
        if (ex) v47 = asuint(mul_legacy(asfloat(v45), asfloat(v53))); // 00c48
        if (ex) v46 = asuint(mul_legacy(asfloat(v41), asfloat(v48))); // 00c4c
        if (ex) v41 = asuint(mul_legacy(asfloat(v44), asfloat(v55))); // 00c50
        if (ex) v40 = asuint(mul_legacy(asfloat(v40), asfloat(v48))); // 00c54
        if (ex) v47 = asuint(fmad(asfloat(v43), asfloat(v55), fneg(asfloat(v47)))); // 00c58
        if (ex) v41 = asuint(fmad(asfloat(v45), asfloat(v54), fneg(asfloat(v41)))); // 00c60
        if (ex) v54 = asuint(mul_legacy(asfloat(v43), asfloat(v54))); // 00c68
        if (ex) v48 = asuint(mul_legacy(asfloat(v47), asfloat(v47))); // 00c6c
        if (ex) v53 = asuint(fmad(asfloat(v44), asfloat(v53), fneg(asfloat(v54)))); // 00c70
        if (ex) v48 = asuint(fmad(asfloat(v41), asfloat(v41), asfloat(v48))); // 00c78
        if (ex) v48 = asuint(fmad(asfloat(v53), asfloat(v53), asfloat(v48))); // 00c7c
        if (ex) v54 = asuint(rsq_(asfloat(v48))); // 00c80
        if (ex) v48 = asuint(mul_legacy(asfloat(v41), asfloat(v54))); // 00c84
        if (ex) v47 = asuint(mul_legacy(asfloat(v47), asfloat(v54))); // 00c88
        if (ex) v41 = asuint(mul_legacy(asfloat(v53), asfloat(v54))); // 00c8c
        ex = ex && (1.0f > asfloat(v42)); // 00c90
        j_00d44 = j_00d44 || (!ex); live = !(!ex); // 00c94
    }
    if (live) {
        { uint2 w = cbv_at(e_0_840, 56u); s32 = view_dword(w, 0u); s33 = view_dword(w, 1u); } // 00c98
        s0 = 0x0u; // 00ca8
        s1 = 0xc00000u; // 00cac
        s2 = 0x18500000u; // 00cb4
        s3 = 0x0u; // 00cbc
        if (ex) v42 = asuint(fsub(1.0f, asfloat(v42))); // 00cc0
        if (ex) v50 = asuint(mul_legacy(asfloat(s33), asfloat(v3))); // 00cc8
        if (ex) v51 = asuint(mul_legacy(asfloat(s33), asfloat(v4))); // 00ccc
        if (ex) { float4 t = tex(e_0_2c0).SampleLevel(SAMPLER_00000000_00c00000_18500000_00000000, float2(asfloat(v50), asfloat(v51)), 0.0f); v50 = asuint(t.x); v51 = asuint(t.y); } // 00cd0
        if (ex) v51 = asuint(fmad(asfloat(v51), 2.0f, -1.0f)); // 00ce0
        if (ex) v50 = asuint(fmad(asfloat(v50), 2.0f, -1.0f)); // 00ce8
        if (ex) v51 = asuint(mul_legacy(asfloat(s32), asfloat(v51))); // 00cf0
        if (ex) v50 = asuint(mul_legacy(asfloat(s32), asfloat(v50))); // 00cf4
        if (ex) v52 = asuint(mul_legacy(asfloat(v51), asfloat(v47))); // 00cf8
        if (ex) v53 = asuint(mul_legacy(asfloat(v51), asfloat(v48))); // 00cfc
        if (ex) v51 = asuint(mul_legacy(asfloat(v51), asfloat(v41))); // 00d00
        if (ex) v52 = asuint(fmad(asfloat(v50), asfloat(v46), asfloat(v52))); // 00d04
        if (ex) v53 = asuint(fmad(asfloat(v50), asfloat(v49), asfloat(v53))); // 00d08
        if (ex) v51 = asuint(fmad(asfloat(v50), asfloat(v40), asfloat(v51))); // 00d0c
        if (ex) v54 = asuint(fmad(asfloat(v52), asfloat(v42), asfloat(v12))); // 00d10
        if (ex) v50 = asuint(fmad(asfloat(v53), asfloat(v42), asfloat(v11))); // 00d18
        if (ex) v42 = asuint(fmad(asfloat(v51), asfloat(v42), asfloat(v10))); // 00d20
        if (ex) v52 = asuint(mul_legacy(asfloat(v54), asfloat(v54))); // 00d28
        if (ex) v52 = asuint(fmad(asfloat(v50), asfloat(v50), asfloat(v52))); // 00d2c
        if (ex) v52 = asuint(fmad(asfloat(v42), asfloat(v42), asfloat(v52))); // 00d30
        if (ex) v53 = asuint(rsq_(asfloat(v52))); // 00d34
        if (ex) v52 = asuint(mul_legacy(asfloat(v50), asfloat(v53))); // 00d38
        if (ex) v51 = asuint(mul_legacy(asfloat(v54), asfloat(v53))); // 00d3c
        if (ex) v50 = asuint(mul_legacy(asfloat(v42), asfloat(v53))); // 00d40
    }
    live = live || j_00d44; // 00d44
    if (live) {
        ex = m28; // 00d44
        if (ex) v38 = asuint(fsub(asfloat(v38), asfloat(v51))); // 00d48
        if (ex) v8 = asuint(fsub(asfloat(v8), asfloat(v52))); // 00d4c
        if (ex) v6 = asuint(fsub(asfloat(v6), asfloat(v50))); // 00d50
        vcc = ex && (0x7ffu != v37); // 00d54
        m0 = ex && (0.0196078438f < asfloat(v35)); // 00d5c
        if (ex) v51 = asuint(fmad(asfloat(v38), asfloat(v23), asfloat(v51))); // 00d68
        if (ex) v52 = asuint(fmad(asfloat(v8), asfloat(v23), asfloat(v52))); // 00d6c
        if (ex) v50 = asuint(fmad(asfloat(v6), asfloat(v23), asfloat(v50))); // 00d70
        if (ex) v37 = 0x1u | v17; // 00d74
        m0 = m0 && vcc; scc = m0; // 00d78
        if (ex) v8 = asuint(mul_legacy(asfloat(v51), asfloat(v51))); // 00d7c
        if (ex) v8 = asuint(fmad(asfloat(v52), asfloat(v52), asfloat(v8))); // 00d80
        if (ex) v8 = asuint(fmad(asfloat(v50), asfloat(v50), asfloat(v8))); // 00d84
        if (ex) v6 = asuint(rsq_(asfloat(v8))); // 00d88
        if (ex) v8 = asuint(mul_legacy(asfloat(v6), asfloat(v52))); // 00d8c
        if (ex) v38 = asuint(mul_legacy(asfloat(v6), asfloat(v51))); // 00d90
        if (ex) v6 = asuint(mul_legacy(asfloat(v6), asfloat(v50))); // 00d94
        { bool t = m0; m8 = ex; ex = ex && t; scc = ex; } // 00d98
        j_00eb4 = j_00eb4 || (!ex); live = !(!ex); // 00d9c
    }
    if (live) {
        if (ex) v4 = asuint(fmad(asfloat(v4), 2.0f, -1.0f)); // 00da0
        if (ex) v3 = asuint(fmad(asfloat(v3), 2.0f, -1.0f)); // 00da8
        { uint2 w = cbv_at(e_0_840, 80u); s0 = view_dword(w, 0u); s1 = view_dword(w, 1u); s2 = view_dword(w, 2u); s3 = view_dword(w, 3u); } // 00db4
        if (ex) v37 = 0x805u | v17; // 00dbc
        { uint2 w = cbv_at(e_0_840, 64u); s10 = view_dword(w, 0u); } // 00dc4
        if (ex) v36 = asuint(mul_legacy(asfloat(v4), asfloat(v4))); // 00dcc
        if (ex) v42 = asuint(mul_legacy(asfloat(v46), asfloat(v3))); // 00dd0
        if (ex) v17 = asuint(mul_legacy(asfloat(v49), asfloat(v3))); // 00dd4
        if (ex) v36 = asuint(fmad(asfloat(v3), asfloat(v3), asfloat(v36))); // 00dd8
        if (ex) v42 = asuint(fmad(asfloat(v47), asfloat(v4), asfloat(v42))); // 00ddc
        if (ex) v3 = asuint(mul_legacy(asfloat(v40), asfloat(v3))); // 00de0
        if (ex) v17 = asuint(fmad(asfloat(v48), asfloat(v4), asfloat(v17))); // 00de4
        if (ex) v36 = asuint(sqrt_(asfloat(v36))); // 00de8
        if (ex) v46 = asuint(mul_legacy(asfloat(v42), asfloat(v42))); // 00dec
        if (ex) v3 = asuint(fmad(asfloat(v41), asfloat(v4), asfloat(v3))); // 00df0
        if (ex) v46 = asuint(fmad(asfloat(v17), asfloat(v17), asfloat(v46))); // 00df4
        if (ex) v36 = asuint(saturate(mul_legacy(asfloat(s0), asfloat(v36)))); // 00dfc
        if (ex) v46 = asuint(fmad(asfloat(v3), asfloat(v3), asfloat(v46))); // 00e04
        if (ex) v36 = asuint(log2_(asfloat(v36))); // 00e08
        if (ex) v4 = asuint(rsq_(asfloat(v46))); // 00e0c
        if (ex) v36 = asuint(mul_legacy(asfloat(s2), asfloat(v36))); // 00e10
        if (ex) v17 = asuint(fmad(fneg(asfloat(v17)), asfloat(v4), fneg(asfloat(v43)))); // 00e14
        if (ex) v36 = asuint(exp2_(asfloat(v36))); // 00e1c
        if (ex) v3 = asuint(fmad(fneg(asfloat(v3)), asfloat(v4), fneg(asfloat(v45)))); // 00e20
        if (ex) v40 = asuint(mul_legacy(asfloat(s1), asfloat(v17))); // 00e28
        if (ex) v43 = asuint(fmad(asfloat(s1), asfloat(v17), asfloat(v43))); // 00e2c
        if (ex) v17 = asuint(fmad(fneg(asfloat(v42)), asfloat(v4), fneg(asfloat(v44)))); // 00e30
        if (ex) v4 = asuint(mul_legacy(asfloat(s1), asfloat(v3))); // 00e38
        if (ex) v45 = asuint(fmad(asfloat(s1), asfloat(v3), asfloat(v45))); // 00e3c
        if (ex) v43 = asuint(fmad(fneg(asfloat(v36)), asfloat(v40), asfloat(v43))); // 00e40
        if (ex) v40 = asuint(mul_legacy(asfloat(s1), asfloat(v17))); // 00e48
        if (ex) v44 = asuint(fmad(asfloat(s1), asfloat(v17), asfloat(v44))); // 00e4c
        if (ex) v45 = asuint(fmad(fneg(asfloat(v36)), asfloat(v4), asfloat(v45))); // 00e50
        if (ex) v44 = asuint(fmad(fneg(asfloat(v36)), asfloat(v40), asfloat(v44))); // 00e58
        if (ex) v36 = s10; // 00e60
        if (ex) v17 = asuint(mul_legacy(asfloat(v44), asfloat(v44))); // 00e64
        if (ex) v17 = asuint(fmad(asfloat(v43), asfloat(v43), asfloat(v17))); // 00e68
        if (ex) v17 = asuint(fmad(asfloat(v45), asfloat(v45), asfloat(v17))); // 00e6c
        if (ex) v3 = asuint(rsq_(asfloat(v17))); // 00e70
        if (ex) v17 = asuint(fmad(asfloat(v44), asfloat(v3), fneg(asfloat(v12)))); // 00e74
        if (ex) v4 = asuint(fmad(asfloat(v43), asfloat(v3), fneg(asfloat(v11)))); // 00e7c
        if (ex) v12 = asuint(fmad(asfloat(v17), asfloat(v35), asfloat(v12))); // 00e84
        if (ex) v17 = asuint(fmad(asfloat(v45), asfloat(v3), fneg(asfloat(v10)))); // 00e88
        if (ex) v11 = asuint(fmad(asfloat(v4), asfloat(v35), asfloat(v11))); // 00e90
        if (ex) v4 = asuint(mul_legacy(asfloat(v12), asfloat(v12))); // 00e94
        if (ex) v10 = asuint(fmad(asfloat(v17), asfloat(v35), asfloat(v10))); // 00e98
        if (ex) v4 = asuint(fmad(asfloat(v11), asfloat(v11), asfloat(v4))); // 00e9c
        if (ex) v4 = asuint(fmad(asfloat(v10), asfloat(v10), asfloat(v4))); // 00ea0
        if (ex) v17 = asuint(rsq_(asfloat(v4))); // 00ea4
        if (ex) v11 = asuint(mul_legacy(asfloat(v11), asfloat(v17))); // 00ea8
        if (ex) v12 = asuint(mul_legacy(asfloat(v12), asfloat(v17))); // 00eac
        if (ex) v10 = asuint(mul_legacy(asfloat(v10), asfloat(v17))); // 00eb0
    }
    live = live || j_00eb4; // 00eb4
    if (live) {
        ex = m8; // 00eb4
        if (ex) v17 = v37; // 00eb8
        if (ex) v44 = v23; // 00ebc
        if (ex) v35 = 0x0u; // 00ec0
    }
    live = live || j_00ec4; // 00ec4
    if (live) {
        ex = m22; // 00ec4
        if (ex) v3 = 0x0u; // 00ec8
    }
    live = live || j_00ecc; // 00ecc
    if (live) {
        ex = m20 && !ex; scc = ex; // 00ecc
        j_00f7c = j_00f7c || (!ex); live = !(!ex); // 00ed0
    }
    if (live) {
        if (ex) v3 = asuint(mul_legacy(255.0f, asfloat(v40))); // 00ed8
        vcc = ex && (0x0u != v5); // 00ee0
        if (ex) v17 = 0x10u | v17; // 00ee4
        if (ex) v39 = 0x0u; // 00ee8
        m0 = ex; // 00eec
        if (ex) v4 = uint(asfloat(v3)); // 00ef0
        if (ex) v3 = vcc ? v23 : 0x0u; // 00ef4
        if (ex) v4 = (v4 & 0x80u) | v5; // 00ef8
        ex = ex && (0x0u != v4); // 00f04
        if (ex) v4 = asuint(mul_legacy(255.0f, asfloat(v37))); // 00f08
        if (ex) v4 = uint(asfloat(v4)); // 00f10
        if (ex) v39 = bfe_u32(v4, 0x6u, 0x1u); // 00f14
        ex = m0; // 00f1c
        if (ex) v44 = 0x0u; // 00f20
        { bool t = vcc; m0 = ex; ex = ex && t; scc = ex; } // 00f24
        j_00f70 = j_00f70 || (!ex); live = !(!ex); // 00f28
    }
    if (live) {
        if (ex) v4 = asuint(fsub(asfloat(v38), asfloat(v12))); // 00f2c
        if (ex) v8 = asuint(fsub(asfloat(v8), asfloat(v11))); // 00f30
        if (ex) v6 = asuint(fsub(asfloat(v6), asfloat(v10))); // 00f34
        if (ex) v44 = v23; // 00f38
        if (ex) v4 = asuint(fmad(asfloat(v3), asfloat(v4), asfloat(v12))); // 00f3c
        if (ex) v8 = asuint(fmad(asfloat(v3), asfloat(v8), asfloat(v11))); // 00f44
        if (ex) v3 = asuint(fmad(asfloat(v3), asfloat(v6), asfloat(v10))); // 00f4c
        if (ex) v35 = asuint(mul_legacy(asfloat(v4), asfloat(v4))); // 00f54
        if (ex) v35 = asuint(fmad(asfloat(v8), asfloat(v8), asfloat(v35))); // 00f58
        if (ex) v35 = asuint(fmad(asfloat(v3), asfloat(v3), asfloat(v35))); // 00f5c
        if (ex) v6 = asuint(rsq_(asfloat(v35))); // 00f60
        if (ex) v8 = asuint(mul_legacy(asfloat(v6), asfloat(v8))); // 00f64
        if (ex) v38 = asuint(mul_legacy(asfloat(v6), asfloat(v4))); // 00f68
        if (ex) v6 = asuint(mul_legacy(asfloat(v6), asfloat(v3))); // 00f6c
    }
    live = live || j_00f70; // 00f70
    if (live) {
        ex = m0; // 00f70
        if (ex) v35 = 0x0u; // 00f74
        if (ex) v3 = v43; // 00f78
    }
    live = live || j_00f7c; // 00f7c
    if (live) {
        ex = m20; // 00f7c
        if (ex) v4 = (v17 & 0x400u) | v5; // 00f80
        m0 = ex && (0x0u != v39); // 00f8c
        vcc = ex && (0x0u != v4); // 00f94
        m0 = vcc && m0; scc = m0; // 00f98
        { bool t = m0; m0 = ex; ex = ex && t; scc = ex; } // 00f9c
        j_00fd8 = j_00fd8 || (!ex); live = !(!ex); // 00fa0
    }
    if (live) {
        if (ex) v23 = asuint(fsub(asfloat(v38), asfloat(v12))); // 00fa4
        if (ex) v5 = asuint(fsub(asfloat(v8), asfloat(v11))); // 00fa8
        if (ex) v12 = asuint(fmad(asfloat(v44), asfloat(v23), asfloat(v12))); // 00fac
        if (ex) v23 = asuint(fsub(asfloat(v6), asfloat(v10))); // 00fb0
        if (ex) v11 = asuint(fmad(asfloat(v44), asfloat(v5), asfloat(v11))); // 00fb4
        if (ex) v5 = asuint(mul_legacy(asfloat(v12), asfloat(v12))); // 00fb8
        if (ex) v10 = asuint(fmad(asfloat(v44), asfloat(v23), asfloat(v10))); // 00fbc
        if (ex) v5 = asuint(fmad(asfloat(v11), asfloat(v11), asfloat(v5))); // 00fc0
        if (ex) v5 = asuint(fmad(asfloat(v10), asfloat(v10), asfloat(v5))); // 00fc4
        if (ex) v5 = asuint(rsq_(asfloat(v5))); // 00fc8
        if (ex) v11 = asuint(mul_legacy(asfloat(v5), asfloat(v11))); // 00fcc
        if (ex) v12 = asuint(mul_legacy(asfloat(v5), asfloat(v12))); // 00fd0
        if (ex) v10 = asuint(mul_legacy(asfloat(v5), asfloat(v10))); // 00fd4
    }
    live = live || j_00fd8; // 00fd8
    if (live) {
        ex = m26; // 00fd8
        if (ex) v38 = v3; // 00fdc
    }
    live = live || j_00fe0; // 00fe0
    if (live) {
        ex = m24; // 00fe0
        if (ex) v3 = 0x0u; // 00fe4
        if (ex) v23 = 0x7u & v13; // 00fe8
        if (ex) v6 = 0x0u; // 00fec
        m66 = ex; // 00ff0
        if (ex) v4 = v3; // 00ff4
        if (ex) v5 = v3; // 00ff8
        if (ex) v8 = v3; // 00ffc
        ex = ex && (0x7u != v23); // 01000
        j_07d78 = j_07d78 || (!ex); live = !(!ex); // 01004
    }
    if (live) {
        if (ex) v3 = 0x490u & v17; // 01010
        m68 = ex; // 01018
        ex = ex && (0x0u == v3); // 0101c
        j_046f4 = j_046f4 || (!ex); live = !(!ex); // 01020
    }
    if (live) {
        m74 = ex; // 0102c
        { s0 = c_1_0_272_0; s1 = c_1_0_272_1; s2 = c_1_0_272_2; s3 = c_1_0_272_3; } // 01034
        if (ex) v6 = asuint(mul_legacy(asfloat(s1), asfloat(v12))); // 01040
        if (ex) v3 = asuint(fmad(asfloat(v11), fneg(asfloat(s0)), fneg(asfloat(v6)))); // 01044
        if (ex) v6 = 0x0u; // 0104c
        if (ex) v3 = asuint(fmad(fneg(asfloat(v10)), asfloat(s2), asfloat(v3))); // 01050
        if (ex) v37 = asuint(fadd(0.01f, asfloat(v3))); // 01058
        if (ex) v3 = 0x0u; // 01060
        if (ex) v4 = v3; // 01064
        if (ex) v5 = v3; // 01068
        if (ex) v8 = v3; // 0106c
        ex = ex && (0.0f <= asfloat(v37)); // 01070
        j_046f0 = j_046f0 || (!ex); live = !(!ex); // 01074
    }
    if (live) {
        if (ex) { float4 t = tex(e_0_4a0).Load(int3(uint2(v22, v21), 0)); v3 = asuint(t.x); } // 01084
        { uint2 w = raw_const(e_1_80, sh_1_80, 8u); s8 = view_dword(w, 0u); } // 0109c
        if (ex) v4 = v17 >> (0x6u & 31u); // 010a4
        vcc = ex && (0.0f == asfloat(v36)); // 010a8
        if (ex) v8 = 0x3f800000u; // 010ac
        if (ex) v4 = 0x1u & v4; // 010b0
        { uint2 w = cbv_at(e_1_120, 280u); s20 = view_dword(w, 0u); } // 010b8
        { uint2 w = cbv_at(e_1_120, 48u); s52 = view_dword(w, 0u); s53 = view_dword(w, 1u); s54 = view_dword(w, 2u); s55 = view_dword(w, 3u); } // 010c0
        m0 = ex && (0x1u == v4); // 010cc
        vcc = vcc && m0; scc = vcc; // 010d4
        s2 = s20 >> (0x1u & 31u); scc = s2 != 0u; // 010dc
        s2 = 0x1u & s2; scc = s2 != 0u; // 010e0
        scc = s2 == 0x1u; // 010e4
        m78 = scc ? ex : false; // 010e8
        if (ex) v3 = asuint(fsub(asfloat(v34), asfloat(v3))); // 010f0
        if (ex) v3 = asuint(rcp_(asfloat(v3))); // 010f4
        if (ex) v3 = asuint(mul_legacy(asfloat(s8), asfloat(v3))); // 010f8
        if (ex) v34 = vcc ? v3 : v2; // 010fc
        vcc = ex && !m72; scc = vcc; // 01100
        if (ex) v39 = asuint(fmad(asfloat(v34), asfloat(v28), asfloat(s52))); // 01104
        if (ex) v40 = asuint(fmad(asfloat(v34), asfloat(v25), asfloat(s53))); // 0110c
        if (ex) v41 = asuint(fmad(asfloat(v34), asfloat(v26), asfloat(s54))); // 01114
        j_01250 = j_01250 || (!vcc); live = !(!vcc); // 0111c
    }
    if (live) {
        if (ex) v3 = 0x0u; // 01130
        if (ex) v37 = 0x3f800000u; // 01134
        { uint2 w = raw_const(e_0_120, sh_0_120, 580u); s16 = view_dword(w, 0u); s17 = view_dword(w, 1u); } // 0113c
        { uint2 w = cbv_at(e_1_e0, 528u); s8 = view_dword(w, 0u); s9 = view_dword(w, 1u); s10 = view_dword(w, 2u); s11 = view_dword(w, 3u); s12 = view_dword(w, 4u); s13 = view_dword(w, 5u); s14 = view_dword(w, 6u); s15 = view_dword(w, 7u); } // 01144
        { uint2 w = cbv_at(e_1_e0, 560u); s0 = view_dword(w, 0u); s1 = view_dword(w, 1u); s2 = view_dword(w, 2u); s3 = view_dword(w, 3u); } // 0114c
        if (ex) v4 = asuint(mul_legacy(asfloat(s8), asfloat(v39))); // 01158
        if (ex) v5 = asuint(mul_legacy(asfloat(s12), asfloat(v39))); // 0115c
        if (ex) v6 = asuint(mul_legacy(asfloat(s0), asfloat(v39))); // 01160
        if (ex) v4 = asuint(fmad(asfloat(s9), asfloat(v40), asfloat(v4))); // 01164
        if (ex) v5 = asuint(fmad(asfloat(s13), asfloat(v40), asfloat(v5))); // 01168
        if (ex) v6 = asuint(fmad(asfloat(s1), asfloat(v40), asfloat(v6))); // 0116c
        if (ex) v4 = asuint(fmad(asfloat(s10), asfloat(v41), asfloat(v4))); // 01170
        if (ex) v5 = asuint(fmad(asfloat(s14), asfloat(v41), asfloat(v5))); // 01174
        if (ex) v6 = asuint(fmad(asfloat(s2), asfloat(v41), asfloat(v6))); // 01178
        if (ex) v8 = asuint(fadd(asfloat(s11), asfloat(v4))); // 0117c
        if (ex) v36 = asuint(fadd(asfloat(s15), asfloat(v5))); // 01180
        if (ex) v6 = asuint(fadd(asfloat(s3), asfloat(v6))); // 01184
        if (ex) v4 = asuint(fmad(asfloat(v8), 2.0f, -1.0f)); // 01188
        if (ex) v5 = asuint(fmad(asfloat(v36), 2.0f, -1.0f)); // 01190
        m0 = ex && (abs(asfloat(v4)) <= 1.0f); // 0119c
        m2 = ex && (abs(asfloat(v5)) <= 1.0f); // 011a4
        if (ex) v42 = 0x7fffffffu & v4; // 011ac
        if (ex) v43 = 0x7fffffffu & v5; // 011b4
        if (ex) v4 = v3; // 011bc
        if (ex) v5 = v3; // 011c0
        m0 = m0 && m2; scc = m0; // 011c4
        { bool t = m0; m18 = ex; ex = ex && t; scc = ex; } // 011c8
        j_0121c = j_0121c || (!ex); live = !(!ex); // 011cc
    }
    if (live) {
        if (ex) v3 = 0x3f800000u; // 011d8
        s0 = 0x92u; // 011dc
        s1 = 0xc00000u; // 011e0
        s2 = 0x14500000u; // 011e8
        s3 = 0x0u; // 011f0
        if (ex) { float4 t = tex(e_0_4e0).SampleLevel(SAMPLER_00000092_00c00000_14500000_00000000, float2(asfloat(v8), asfloat(v36)), asfloat(v3)); v3 = asuint(t.x); v4 = asuint(t.y); v5 = asuint(t.z); } // 011f8
        if (ex) v8 = asuint(vmax(asfloat(v42), asfloat(v43))); // 01204
        if (ex) v8 = asuint(fadd(-0.9f, asfloat(v8))); // 01208
        if (ex) v37 = asuint(saturate(mul_legacy(10.0f, asfloat(v8)))); // 01210
    }
    live = live || j_0121c; // 0121c
    if (live) {
        ex = m18; // 0121c
        if (ex) v3 = asuint(fmad(asfloat(v4), asfloat(v6), fneg(asfloat(v3)))); // 01224
        if (ex) v3 = asuint(max_zero(asfloat(v3))); // 0122c
        if (ex) v3 = asuint(vmin(asfloat(v5), asfloat(v3))); // 01230
        if (ex) v3 = asuint(mul_legacy(-1.442695f, asfloat(v3))); // 01234
        if (ex) v3 = asuint(exp2_(asfloat(v3))); // 0123c
        if (ex) v8 = asuint(saturate(fadd(asfloat(v3), asfloat(s17)))); // 01240
        if (ex) v3 = asuint(fsub(asfloat(s16), asfloat(v8))); // 01248
        if (ex) v8 = asuint(fmad(asfloat(v3), asfloat(v37), asfloat(v8))); // 0124c
    }
    live = live || j_01250; // 01250
    if (live) {
        s89 = s20 & 0x2u; scc = s89 != 0u; // 01250
        if (ex) v36 = uint(int(asfloat(v24))); // 01264
        if (ex) v37 = uint(int(asfloat(v29))); // 01268
        if (ex) v4 = 0x0u; // 0126c
        if (ex) v6 = asuint(mul_legacy(asfloat(v34), asfloat(v31))); // 01278
        if (ex) v3 = 0x3fu & v36; // 0127c
        if (ex) v5 = 0x3fu & v37; // 01280
        m0 = ex && (0.0f < asfloat(v38)); // 01284
        vcc = ex && (0x0u == v23); // 0128c
        if (ex) v38 = asuint(mul_legacy(asfloat(v34), asfloat(v32))); // 01290
        if (ex) v32 = asuint(mul_legacy(asfloat(v34), asfloat(v33))); // 01294
        { uint2 w = raw_const(e_0_140, sh_0_140, 1520u); s54 = view_dword(w, 0u); } // 0129c
        if (ex) { float4 t = tex_array(e_0_5e0).Load(int4(uint3(v3, v5, v4), 0)); v3 = asuint(t.x); } // 012a4
        s2 = s54 & 0x3fu; scc = s2 != 0u; // 012b4
        if (ex) v5 = asuint(float(s2 & 0xffu)); // 012b8
        { uint2 w = cbv_at(e_1_e0, 136u); s52 = view_dword(w, 0u); s53 = view_dword(w, 1u); } // 012bc
        { uint2 w = cbv_at(e_1_e0, 452u); s2 = view_dword(w, 0u); } // 012c4
        scc = s2 != 0x0u; // 012d0
        m84 = scc ? ex : false; // 012d4
        scc = s52 != 0x0u; // 012d8
        m82 = scc ? ex : false; // 012dc
        m2 = vcc && m0; scc = m2; // 012e0
        if (ex) v3 = asuint(fmad(0.618034f, asfloat(v5), asfloat(v3))); // 012e8
        if (ex) v24 = asuint(fract_(asfloat(v3))); // 012f0
        if (ex) v3 = asuint(trunc_(asfloat(v24))); // 012f4
        if (ex) v3 = asuint(fsub(asfloat(v24), asfloat(v3))); // 012f8
        if (ex) v29 = asuint(sin_turns(asfloat(v3))); // 012fc
        if (ex) v31 = asuint(cos_turns(asfloat(v3))); // 01300
        if (ex) v3 = v4; // 01304
        { bool t = m2; m2 = ex; ex = ex && t; scc = ex; } // 01308
        j_01360 = j_01360 || (!ex); live = !(!ex); // 0130c
    }
    if (live) {
        if (ex) { uint2 w = raw_at(e_0_260, sh_0_260, v30 * STRIDE_0_260 + 12u); v3 = view_dword(w, 0u); } // 01324
        if (ex) v3 = v3 >> (0x10u & 31u); // 01330
        if (ex) { uint2 w = raw_at(e_0_60, sh_0_60, v3 * STRIDE_0_60 + 24u); v3 = view_dword(w, 0u); } // 01334
        if (ex) v4 = 0x300000u & v3; // 01340
        if (ex) v3 = bfe_u32(v3, 0x14u, 0x1u); // 01348
        vcc = ex && (0x200000u == v4); // 01350
        if (ex) v4 = vcc ? 0x1u : 0x0u; // 01358
    }
    live = live || j_01360; // 01360
    if (live) {
        ex = m2; // 01360
        m2 = ex && (0x0u != v3); // 0136c
        if (ex) v30 = 0x0u; // 01374
        if (ex) v3 = 0x3f800000u; // 01378
        { uint2 w = cbv_at(e_1_e0, 60u); s8 = view_dword(w, 0u); } // 01380
        scc = s8 != 0x0u; // 0138c
        j_02648 = j_02648 || (!scc); live = !(!scc); // 01390
    }
    if (live) {
        if (ex) v5 = asuint(mul_legacy(asfloat(v12), asfloat(v25))); // 0139c
        vcc = ex && (0x6u != v27); // 013a0
        if (ex) v5 = asuint(fmad(asfloat(v11), fneg(asfloat(v28)), fneg(asfloat(v5)))); // 013a4
        if (ex) v5 = asuint(fmad(fneg(asfloat(v10)), asfloat(v26), asfloat(v5))); // 013ac
        if (ex) v3 = asuint(mul_legacy(asfloat(v5), asfloat(v35))); // 013b4
        if (ex) v5 = asuint(mul_legacy(asfloat(s88), -0.5f)); // 013b8
        { s12 = c_1_e0_80_0; s13 = c_1_e0_80_1; s14 = c_1_e0_80_2; s15 = c_1_e0_80_3; s16 = c_1_e0_80_4; s17 = c_1_e0_80_5; s18 = c_1_e0_80_6; s19 = c_1_e0_80_7; } // 013c4
        { uint2 w = cbv_at(e_1_e0, 336u); s56 = view_dword(w, 0u); s57 = view_dword(w, 1u); s58 = view_dword(w, 2u); s59 = view_dword(w, 3u); } // 013cc
        m14 = ex && (0x0u != v4); // 013d8
        if (ex) v4 = asuint(mul_legacy(asfloat(s88), 0.5f)); // 013e0
        if (ex) v3 = asuint(med3_f32(asfloat(v3), asfloat(v5), asfloat(v4))); // 013e8
        if (ex) v4 = asuint(fmul(vmin(abs(asfloat(v35)), asfloat(v4)), 0.5f)); // 013f0
        if (ex) v26 = vcc ? v4 : 0x0u; // 013f8
        vcc = ex && m84; scc = vcc; // 013fc
        if (ex) v26 = asuint(fmad(1.5f, abs(asfloat(v3)), asfloat(v26))); // 01400
        if (ex) v3 = asuint(fmad(fneg(asfloat(s71)), asfloat(v24), 0.5f)); // 0140c
        if (ex) v30 = s16; // 01414
        if (ex) v55 = asuint(mul_legacy(0.25f, asfloat(s59))); // 01418
        if (ex) v4 = asuint(fmad(asfloat(s16), fneg(asfloat(s58)), asfloat(v3))); // 01424
        if (ex) v5 = asuint(fmad(asfloat(s17), fneg(asfloat(s58)), asfloat(v3))); // 0142c
        if (ex) v33 = asuint(fmad(asfloat(s18), fneg(asfloat(s58)), asfloat(v3))); // 01434
        { uint2 w = cbv_at(e_1_e0, 144u); s16 = view_dword(w, 0u); s17 = view_dword(w, 1u); s18 = view_dword(w, 2u); s19 = view_dword(w, 3u); s20 = view_dword(w, 4u); s21 = view_dword(w, 5u); s22 = view_dword(w, 6u); s23 = view_dword(w, 7u); s24 = view_dword(w, 8u); s25 = view_dword(w, 9u); s26 = view_dword(w, 10u); s27 = view_dword(w, 11u); s28 = view_dword(w, 12u); s29 = view_dword(w, 13u); s30 = view_dword(w, 14u); s31 = view_dword(w, 15u); } // 0143c
        { uint2 w = cbv_at(e_1_e0, 208u); s32 = view_dword(w, 0u); s33 = view_dword(w, 1u); s34 = view_dword(w, 2u); s35 = view_dword(w, 3u); s36 = view_dword(w, 4u); s37 = view_dword(w, 5u); s38 = view_dword(w, 6u); s39 = view_dword(w, 7u); s40 = view_dword(w, 8u); s41 = view_dword(w, 9u); s42 = view_dword(w, 10u); s43 = view_dword(w, 11u); s44 = view_dword(w, 12u); s45 = view_dword(w, 13u); s46 = view_dword(w, 14u); s47 = view_dword(w, 15u); } // 01444
        if (ex) v25 = asuint(fmad(asfloat(s16), asfloat(v6), asfloat(s32))); // 01450
        if (ex) v27 = asuint(fmad(asfloat(s17), asfloat(v38), asfloat(s33))); // 01458
        if (ex) v28 = asuint(fmad(asfloat(s18), asfloat(v32), asfloat(s34))); // 01460
        if (ex) v3 = asuint(pmax(abs(asfloat(v25)), abs(asfloat(v27)))); // 01468
        j_01494 = j_01494 || (!vcc); live = !(!vcc); // 01470
    }
    if (live) {
        if (ex) v35 = asuint(fadd(-0.5f, asfloat(v28))); // 01474
        if (ex) v35 = asuint(fadd(-0.4f, abs(asfloat(v35)))); // 01478
        if (ex) v35 = asuint(max_zero(asfloat(v35))); // 01484
        if (ex) v35 = asuint(mul_legacy(5.00000048f, asfloat(v35))); // 01488
        if (ex) v3 = asuint(vmax(asfloat(v35), asfloat(v3))); // 01490
    }
    live = live || j_01494; // 01494
    if (live) {
        if (ex) v46 = 0x8u; // 01494
        m12 = ex; // 01498
        ex = ex && (asfloat(v3) < asfloat(v4)); // 0149c
        j_01518 = j_01518 || (!ex); live = !(!ex); // 014a0
    }
    if (live) {
        if (ex) v4 = 0xffffffffu; // 014ac
        { uint2 w = raw_const(e_0_140, sh_0_140, 1324u); s8 = view_dword(w, 0u); } // 014b4
        scc = s8 != 0x3f800000u; // 014c0
        j_0150c = j_0150c || (!scc); live = !(!scc); // 014c4
    }
    if (live) {
        if (ex) v4 = uint(asfloat(s64)); // 014c8
        if (ex) v4 = v4 * v37; // 014d4
        if (ex) v4 = v4 + v36; // 014dc
        if (ex) v35 = v4 >> (0x5u & 31u); // 014e0
        if (ex) v4 = 0x1u << (v4 & 31u); // 014e4
        if (ex) { uint2 w = raw_at(e_0_220, sh_0_220, v35 * STRIDE_0_220 + 0u); v35 = view_dword(w, 0u); } // 014f0
        if (ex) v4 = v4 & v35; // 014fc
        vcc = ex && (0x0u != v4); // 01500
        if (ex) v4 = vcc ? 0xffffffffu : 0x0u; // 01504
    }
    live = live || j_0150c; // 0150c
    if (live) {
        vcc = ex && (0xffffffffu == v4); // 0150c
        if (ex) v46 = vcc ? 0x9u : 0x8u; // 01510
    }
    live = live || j_01518; // 01518
    if (live) {
        ex = m12; // 01518
        if (ex) v35 = asuint(fmad(asfloat(s20), asfloat(v6), asfloat(s36))); // 0151c
        if (ex) v42 = asuint(fmad(asfloat(s21), asfloat(v38), asfloat(s37))); // 01524
        if (ex) v43 = asuint(fmad(asfloat(s22), asfloat(v32), asfloat(s38))); // 0152c
        vcc = ex && m84; scc = vcc; // 01534
        if (ex) v4 = asuint(pmax(abs(asfloat(v35)), abs(asfloat(v42)))); // 01538
        j_01564 = j_01564 || (!vcc); live = !(!vcc); // 01540
    }
    if (live) {
        if (ex) v44 = asuint(fadd(-0.5f, asfloat(v43))); // 01544
        if (ex) v44 = asuint(fadd(-0.4f, abs(asfloat(v44)))); // 01548
        if (ex) v44 = asuint(max_zero(asfloat(v44))); // 01554
        if (ex) v44 = asuint(mul_legacy(5.00000048f, asfloat(v44))); // 01558
        if (ex) v4 = asuint(vmax(asfloat(v44), asfloat(v4))); // 01560
    }
    live = live || j_01564; // 01564
    if (live) {
        if (ex) v44 = asuint(fmad(asfloat(s25), asfloat(v38), asfloat(s41))); // 01564
        if (ex) v45 = asuint(fmad(asfloat(s24), asfloat(v6), asfloat(s40))); // 0156c
        vcc = ex && (asfloat(v4) < asfloat(v5)); // 01574
        if (ex) v47 = 0x2u | v46; // 01578
        if (ex) v5 = asuint(pmax(abs(asfloat(v45)), abs(asfloat(v44)))); // 0157c
        if (ex) v50 = vcc ? v47 : v46; // 01584
        if (ex) v46 = asuint(fmad(asfloat(s26), asfloat(v32), asfloat(s42))); // 01588
        vcc = ex && m84; scc = vcc; // 01590
        j_015b8 = j_015b8 || (!vcc); live = !(!vcc); // 01594
    }
    if (live) {
        if (ex) v47 = asuint(fadd(-0.5f, asfloat(v46))); // 01598
        if (ex) v47 = asuint(fadd(-0.4f, abs(asfloat(v47)))); // 0159c
        if (ex) v47 = asuint(max_zero(asfloat(v47))); // 015a8
        if (ex) v47 = asuint(mul_legacy(5.00000048f, asfloat(v47))); // 015ac
        if (ex) v5 = asuint(vmax(asfloat(v47), asfloat(v5))); // 015b4
    }
    live = live || j_015b8; // 015b8
    if (live) {
        if (ex) v47 = s46; // 015b8
        if (ex) v48 = asuint(fmad(asfloat(s29), asfloat(v38), asfloat(s45))); // 015bc
        if (ex) v49 = asuint(fmad(asfloat(s28), asfloat(v6), asfloat(s44))); // 015c4
        if (ex) v38 = 0x4u | v50; // 015cc
        vcc = ex && (asfloat(v5) < asfloat(v33)); // 015d0
        if (ex) v47 = asuint(fmad(asfloat(s30), asfloat(v32), asfloat(v47))); // 015d4
        if (ex) v6 = asuint(pmax(abs(asfloat(v49)), abs(asfloat(v48)))); // 015d8
        if (ex) v33 = vcc ? v38 : v50; // 015e0
        vcc = ex && m84; scc = vcc; // 015e4
        j_0160c = j_0160c || (!vcc); live = !(!vcc); // 015e8
    }
    if (live) {
        if (ex) v32 = asuint(fadd(-0.5f, asfloat(v47))); // 015ec
        if (ex) v32 = asuint(fadd(-0.4f, abs(asfloat(v32)))); // 015f0
        if (ex) v32 = asuint(max_zero(asfloat(v32))); // 015fc
        if (ex) v32 = asuint(mul_legacy(5.00000048f, asfloat(v32))); // 01600
        if (ex) v6 = asuint(vmax(asfloat(v32), asfloat(v6))); // 01608
    }
    live = live || j_0160c; // 0160c
    if (live) {
        if (ex) v32 = firstbitlow(v33); // 0161c
        if (ex) v33 = asuint(fadd(-35.0f, asfloat(v34))); // 01620
        if (ex) v52 = asuint(rcp_(asfloat(s56))); // 01630
        if (ex) v38 = 0x9u + v32; // 01634
        if (ex) v51 = asuint(saturate(mul_legacy(-0.05f, asfloat(v33)))); // 01638
        m10 = ex && (0x1u == v32); // 01644
        m12 = ex && (0x2u == v32); // 0164c
        if (ex) v50 = asuint(float(int(v32))); // 01654
        vcc = ex && (0x3u == v32); // 01658
        if (ex) v28 = m10 ? v43 : v28; // 0165c
        if (ex) v25 = m10 ? v35 : v25; // 01664
        if (ex) v27 = m10 ? v42 : v27; // 0166c
        if (ex) v35 = asuint(fadd(0.5f, asfloat(v50))); // 01674
        if (ex) v42 = m12 ? v46 : v28; // 01678
        { s32 = c_1_0_272_0; s33 = c_1_0_272_1; s34 = c_1_0_272_2; s35 = c_1_0_272_3; } // 01684
        if (ex) { uint2 w = cbv_at_index(e_1_e0, v38 * STRIDE_1_e0 + 8u); v33 = view_dword(w, 0u); } // 0168c
        { uint2 w = cbv_at(e_1_e0, 272u); s20 = view_dword(w, 0u); s21 = view_dword(w, 1u); s22 = view_dword(w, 2u); s23 = view_dword(w, 3u); s24 = view_dword(w, 4u); s25 = view_dword(w, 5u); s26 = view_dword(w, 6u); s27 = view_dword(w, 7u); } // 01694
        if (ex) v25 = m12 ? v45 : v25; // 0169c
        { uint2 w = cbv_at(e_1_120, 292u); s35 = view_dword(w, 0u); } // 016a8
        { uint2 w = cbv_at(e_1_e0, 304u); s28 = view_dword(w, 0u); s29 = view_dword(w, 1u); s30 = view_dword(w, 2u); s31 = view_dword(w, 3u); } // 016b0
        if (ex) v27 = m12 ? v44 : v27; // 016b8
        m16 = ex && (0x0u == v32); // 016c4
        if (ex) v32 = asuint(fadd(asfloat(v50), asfloat(v50))); // 016cc
        if (ex) v25 = vcc ? v49 : v25; // 016d0
        if (ex) v38 = v24; // 016d4
        if (ex) v43 = vcc ? v48 : v27; // 016d8
        if (ex) v27 = vcc ? v47 : v42; // 016dc
        if (ex) v32 = asuint(fmad(asfloat(v32), asfloat(v51), 1.0f)); // 016e0
        if (ex) v25 = asuint(fadd(0.5f, asfloat(v25))); // 016e8
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v43))); // 016ec
        if (ex) v46 = asuint(rcp_(asfloat(v32))); // 016f0
        if (ex) v28 = asuint(mul_legacy(asfloat(s33), asfloat(v12))); // 016f4
        if (ex) v44 = s25; // 016f8
        if (ex) v45 = s21; // 016fc
        scc = s35 != 0x0u; // 01704
        if (ex) v28 = asuint(fmad(asfloat(s32), asfloat(v11), asfloat(v28))); // 01708
        if (ex) v42 = s29; // 0170c
        if (ex) v44 = m10 ? v44 : s24; // 01710
        if (ex) v45 = m10 ? v45 : s20; // 01718
        if (ex) v43 = asuint(mul_legacy(asfloat(v46), asfloat(v26))); // 01720
        if (ex) v28 = asuint(fmad(asfloat(s34), asfloat(v10), asfloat(v28))); // 01724
        if (ex) v32 = m10 ? v42 : s28; // 01728
        if (ex) v42 = m12 ? s26 : v44; // 01730
        if (ex) v44 = m12 ? s22 : v45; // 01738
        if (ex) v26 = asuint(mul_legacy(0.25f, asfloat(v35))); // 01740
        if (ex) v45 = asuint(saturate(fadd(asfloat(v28), 1.0f))); // 01748
        if (ex) v47 = m12 ? s30 : v32; // 01750
        if (ex) v42 = vcc ? s27 : v42; // 01758
        if (ex) v32 = vcc ? s23 : v44; // 01760
        m8 = ex && (0.0f < asfloat(v28)); // 01768
        if (ex) v44 = asuint(mul_legacy(asfloat(v45), asfloat(v52))); // 01770
        if (ex) v45 = vcc ? s31 : v47; // 01774
        m40 = scc ? ex : false; // 0177c
        m14 = m14 && m8; scc = m14; // 01780
        if (ex) v42 = asuint(fmad(asfloat(v44), asfloat(v42), asfloat(v32))); // 01784
        m14 = m16 && m14; scc = m14; // 0178c
        if (ex) v35 = asuint(vmin(asfloat(v42), asfloat(v45))); // 01790
        if (ex) v42 = v32; // 01794
        if (ex) v27 = asuint(fmad(fneg(asfloat(v43)), asfloat(v33), asfloat(v27))); // 0179c
        { bool t = m14; m14 = ex; ex = ex && t; scc = ex; } // 017a4
        if (ex) v28 = asuint(fsub(1.0f, abs(asfloat(v28)))); // 017a8
        if (ex) v28 = asuint(fmad(7.0f, asfloat(v28), 2.0f)); // 017b0
        if (ex) v38 = asuint(fadd(asfloat(v28), asfloat(v24))); // 017bc
        if (ex) v42 = asuint(mul_legacy(asfloat(v28), asfloat(v32))); // 017c0
        ex = m14; // 017c4
        if (ex) v27 = asuint(fsub(asfloat(v27), asfloat(v42))); // 017d8
        if (ex) v28 = asuint(fsub(1.0f, asfloat(v8))); // 017dc
        if (ex) v27 = asuint(fmad(fneg(asfloat(v35)), asfloat(v38), asfloat(v27))); // 017e0
        if (ex) v28 = asuint(saturate(mul_legacy(1.33333337f, asfloat(v28)))); // 017e8
        { uint2 w = cbv_at(e_1_100, 192u); s16 = view_dword(w, 0u); s17 = view_dword(w, 1u); s18 = view_dword(w, 2u); s19 = view_dword(w, 3u); } // 017f8
        { uint2 w = cbv_at(e_0_860, 1852u); s42 = view_dword(w, 0u); } // 01800
        { uint2 w = cbv_at(e_0_860, 1856u); s28 = view_dword(w, 0u); s29 = view_dword(w, 1u); s30 = view_dword(w, 2u); s31 = view_dword(w, 3u); } // 01808
        if (ex) v35 = asuint(fsub(asfloat(v41), asfloat(s18))); // 01814
        s18 = s42 & 0x3u; scc = s18 != 0u; // 01818
        scc = s18 != 0x0u; // 0181c
        m14 = ex && (asfloat(s31) > asfloat(v35)); // 01820
        m18 = scc ? ex : false; // 01828
        m14 = m14 && m18; scc = m14; // 0182c
        { bool t = m14; m14 = ex; ex = ex && t; scc = ex; } // 01830
        j_01b08 = j_01b08 || (!ex); live = !(!ex); // 01834
    }
    if (live) {
        if (ex) v41 = s30; // 01840
        if (ex) v43 = s29; // 01844
        if (ex) v45 = s28; // 01848
        s18 = s42 & 0x8u; scc = s18 != 0u; // 0184c
        scc = s18 != 0x0u; // 01850
        { uint2 w = cbv_at(e_0_860, 1840u); s32 = view_dword(w, 0u); s33 = view_dword(w, 1u); s34 = view_dword(w, 2u); s35 = view_dword(w, 3u); } // 01858
        if (ex) v38 = s34; // 01864
        if (ex) v42 = s33; // 01868
        if (ex) v44 = s32; // 0186c
        j_01a2c = j_01a2c || (!scc); live = !(!scc); // 01870
    }
    if (live) {
        if (ex) v42 = asuint(fsub(asfloat(v39), asfloat(s16))); // 01874
        if (ex) v43 = asuint(fsub(asfloat(v40), asfloat(s17))); // 01878
        s44 = 0x92u; // 01884
        s45 = 0xc00000u; // 01888
        s46 = 0x14500000u; // 01890
        s47 = 0x0u; // 01898
        { uint2 w = cbv_at(e_0_8a0, 0u); s16 = view_dword(w, 0u); s17 = view_dword(w, 1u); s18 = view_dword(w, 2u); s19 = view_dword(w, 3u); s20 = view_dword(w, 4u); s21 = view_dword(w, 5u); s22 = view_dword(w, 6u); s23 = view_dword(w, 7u); } // 018a0
        if (ex) v40 = asuint(mul_legacy(asfloat(s22), 0.5f)); // 018ac
        if (ex) v41 = asuint(mul_legacy(asfloat(s23), 0.5f)); // 018b4
        if (ex) v44 = asuint(fmad(-0.5f, asfloat(s22), asfloat(v42))); // 018bc
        if (ex) v45 = asuint(fmad(-0.5f, asfloat(s23), asfloat(v43))); // 018c4
        if (ex) v38 = asuint(rcp_(asfloat(s22))); // 018cc
        if (ex) v44 = asuint(fsub(asfloat(v44), asfloat(s20))); // 018d0
        if (ex) v45 = asuint(fsub(asfloat(v45), asfloat(s21))); // 018d4
        if (ex) v40 = asuint(rcp_(asfloat(v40))); // 018d8
        if (ex) v41 = asuint(rcp_(asfloat(v41))); // 018dc
        if (ex) v40 = asuint(saturate(mul_legacy(abs(asfloat(v44)), asfloat(v40)))); // 018e0
        if (ex) v39 = asuint(rcp_(asfloat(s23))); // 018e8
        if (ex) v41 = asuint(saturate(mul_legacy(abs(asfloat(v45)), asfloat(v41)))); // 018ec
        if (ex) v45 = asuint(rcp_(asfloat(s18))); // 018f4
        if (ex) v46 = asuint(vmax(asfloat(v40), asfloat(v41))); // 018f8
        if (ex) v40 = asuint(fsub(asfloat(v42), asfloat(s20))); // 018fc
        if (ex) v41 = asuint(fsub(asfloat(v43), asfloat(s21))); // 01900
        if (ex) v44 = asuint(rcp_(asfloat(s19))); // 0190c
        if (ex) v42 = asuint(fsub(asfloat(v42), asfloat(s16))); // 01910
        if (ex) v47 = asuint(mul_legacy(asfloat(v40), asfloat(v38))); // 01914
        if (ex) v48 = asuint(fmad(fneg(asfloat(v41)), asfloat(v39), 1.0f)); // 01918
        if (ex) v43 = asuint(fsub(asfloat(v43), asfloat(s17))); // 01920
        if (ex) v49 = asuint(mul_legacy(asfloat(v42), asfloat(v45))); // 01924
        if (ex) v46 = asuint(fadd(-0.8f, asfloat(v46))); // 01928
        if (ex) v50 = asuint(fmad(fneg(asfloat(v43)), asfloat(v44), 1.0f)); // 01930
        if (ex) v46 = asuint(saturate(mul_legacy(5.00000048f, asfloat(v46)))); // 01938
        if (ex) v51 = asuint(fadd(fmul(-2.0f, asfloat(v46)), 3.0f)); // 01944
        if (ex) v46 = asuint(mul_legacy(asfloat(v46), asfloat(v46))); // 0194c
        if (ex) { float4 t = tex(e_0_4c0).SampleLevel(SAMPLER_00000092_00c00000_14500000_00000000, float2(asfloat(v47), asfloat(v48)), 0.0f); v38 = asuint(t.x); v39 = asuint(t.y); v40 = asuint(t.z); v41 = asuint(t.w); } // 01954
        if (ex) v46 = asuint(mul_legacy(asfloat(v46), asfloat(v51))); // 0196c
        if (ex) { float4 t = tex(e_0_380).SampleLevel(SAMPLER_00000092_00c00000_14500000_00000000, float2(asfloat(v49), asfloat(v50)), 0.0f); v42 = asuint(t.x); v43 = asuint(t.y); v44 = asuint(t.z); v45 = asuint(t.w); } // 01974
        if (ex) v42 = asuint(fsub(asfloat(v42), asfloat(v38))); // 01990
        if (ex) v43 = asuint(fsub(asfloat(v43), asfloat(v39))); // 01994
        if (ex) v44 = asuint(fsub(asfloat(v44), asfloat(v40))); // 01998
        if (ex) v45 = asuint(fsub(asfloat(v45), asfloat(v41))); // 0199c
        if (ex) v51 = asuint(fmad(asfloat(v46), asfloat(v42), asfloat(v38))); // 019a0
        if (ex) v52 = asuint(fmad(asfloat(v46), asfloat(v43), asfloat(v39))); // 019a8
        if (ex) v53 = asuint(fmad(asfloat(v46), asfloat(v44), asfloat(v40))); // 019b0
        if (ex) v54 = asuint(fmad(asfloat(v46), asfloat(v45), asfloat(v41))); // 019b8
        if (ex) { float4 t = tex(e_0_720).SampleLevel(SAMPLER_00000092_00c00000_14500000_00000000, float2(asfloat(v47), asfloat(v48)), 0.0f); v38 = asuint(t.x); v39 = asuint(t.y); v40 = asuint(t.z); v41 = asuint(t.w); } // 019c4
        if (ex) { float4 t = tex(e_0_340).SampleLevel(SAMPLER_00000092_00c00000_14500000_00000000, float2(asfloat(v49), asfloat(v50)), 0.0f); v42 = asuint(t.x); v43 = asuint(t.y); v44 = asuint(t.z); v45 = asuint(t.w); } // 019e0
        if (ex) v43 = asuint(fsub(asfloat(v43), asfloat(v39))); // 019f0
        if (ex) v44 = asuint(fsub(asfloat(v44), asfloat(v40))); // 019f4
        if (ex) v45 = asuint(fsub(asfloat(v45), asfloat(v41))); // 019f8
        if (ex) v42 = asuint(fsub(asfloat(v42), asfloat(v38))); // 019fc
        if (ex) v39 = asuint(fmad(asfloat(v46), asfloat(v43), asfloat(v39))); // 01a00
        if (ex) v40 = asuint(fmad(asfloat(v46), asfloat(v44), asfloat(v40))); // 01a04
        if (ex) v41 = asuint(fmad(asfloat(v46), asfloat(v45), asfloat(v41))); // 01a08
        if (ex) v47 = asuint(fmad(asfloat(v46), asfloat(v42), asfloat(v38))); // 01a0c
        if (ex) v44 = asuint(mul_legacy(asfloat(v51), asfloat(v54))); // 01a14
        if (ex) v42 = asuint(mul_legacy(asfloat(v52), asfloat(v54))); // 01a18
        if (ex) v38 = asuint(mul_legacy(asfloat(v53), asfloat(v54))); // 01a1c
        if (ex) v43 = asuint(mul_legacy(asfloat(v39), asfloat(v41))); // 01a20
        if (ex) v45 = asuint(mul_legacy(asfloat(v47), asfloat(v41))); // 01a24
        if (ex) v41 = asuint(mul_legacy(asfloat(v40), asfloat(v41))); // 01a28
    }
    live = live || j_01a2c; // 01a2c
    if (live) {
        s16 = s42 & 0x28u; scc = s16 != 0u; // 01a2c
        scc = s16 == 0x28u; // 01a30
        j_01a50 = j_01a50 || (!scc); live = !(!scc); // 01a34
    }
    if (live) {
        if (ex) v44 = asuint(mul_legacy(asfloat(s32), asfloat(v44))); // 01a38
        if (ex) v42 = asuint(mul_legacy(asfloat(s33), asfloat(v42))); // 01a3c
        if (ex) v38 = asuint(mul_legacy(asfloat(s34), asfloat(v38))); // 01a40
        if (ex) v45 = asuint(mul_legacy(asfloat(s28), asfloat(v45))); // 01a44
        if (ex) v43 = asuint(mul_legacy(asfloat(s29), asfloat(v43))); // 01a48
        if (ex) v41 = asuint(mul_legacy(asfloat(s30), asfloat(v41))); // 01a4c
    }
    live = live || j_01a50; // 01a50
    if (live) {
        s16 = s42 & 0x10u; scc = s16 != 0u; // 01a50
        scc = s16 != 0x0u; // 01a54
        j_01aa4 = j_01aa4 || (!scc); live = !(!scc); // 01a58
    }
    if (live) {
        { uint2 w = cbv_at(e_0_860, 1792u); s16 = view_dword(w, 0u); s17 = view_dword(w, 1u); s18 = view_dword(w, 2u); s19 = view_dword(w, 3u); s20 = view_dword(w, 4u); s21 = view_dword(w, 5u); s22 = view_dword(w, 6u); s23 = view_dword(w, 7u); } // 01a68
        if (ex) v39 = asuint(fsub(asfloat(s16), asfloat(v44))); // 01a74
        if (ex) v40 = asuint(fsub(asfloat(s17), asfloat(v42))); // 01a78
        if (ex) v46 = asuint(fsub(asfloat(s18), asfloat(v38))); // 01a7c
        if (ex) v47 = asuint(fsub(asfloat(s20), asfloat(v45))); // 01a80
        if (ex) v48 = asuint(fsub(asfloat(s21), asfloat(v43))); // 01a84
        if (ex) v49 = asuint(fsub(asfloat(s22), asfloat(v41))); // 01a88
        if (ex) v44 = asuint(fmad(asfloat(s19), asfloat(v39), asfloat(v44))); // 01a8c
        if (ex) v42 = asuint(fmad(asfloat(s19), asfloat(v40), asfloat(v42))); // 01a90
        if (ex) v38 = asuint(fmad(asfloat(s19), asfloat(v46), asfloat(v38))); // 01a94
        if (ex) v45 = asuint(fmad(asfloat(s19), asfloat(v47), asfloat(v45))); // 01a98
        if (ex) v43 = asuint(fmad(asfloat(s19), asfloat(v48), asfloat(v43))); // 01a9c
        if (ex) v41 = asuint(fmad(asfloat(s19), asfloat(v49), asfloat(v41))); // 01aa0
    }
    live = live || j_01aa4; // 01aa4
    if (live) {
        if (ex) v39 = asuint(pmax(0.0001f, fneg(asfloat(s70)))); // 01aac
        if (ex) v40 = asuint(vmax(asfloat(v45), asfloat(v44))); // 01ab8
        if (ex) v42 = asuint(vmax(asfloat(v43), asfloat(v42))); // 01abc
        if (ex) v38 = asuint(vmax(asfloat(v41), asfloat(v38))); // 01ac0
        if (ex) v35 = asuint(fsub(asfloat(s31), asfloat(v35))); // 01ac4
        if (ex) v39 = asuint(rcp_(asfloat(v39))); // 01ac8
        if (ex) v40 = asuint(fadd(asfloat(v42), asfloat(v40))); // 01acc
        if (ex) v38 = asuint(fadd(asfloat(v40), asfloat(v38))); // 01ad0
        if (ex) v35 = asuint(mul_legacy(asfloat(v35), asfloat(v39))); // 01ad4
        if (ex) v38 = asuint(mul_legacy(-1.442695f, asfloat(v38))); // 01ad8
        { uint2 w = cbv_at(e_1_e0, 76u); s16 = view_dword(w, 0u); } // 01ae4
        if (ex) v35 = asuint(max_zero(asfloat(v35))); // 01aec
        if (ex) v35 = asuint(mul_legacy(asfloat(v38), asfloat(v35))); // 01af0
        if (ex) v35 = asuint(mul_legacy(asfloat(s16), asfloat(v35))); // 01af8
        if (ex) v35 = asuint(exp2_(asfloat(v35))); // 01afc
        if (ex) v35 = asuint(fsub(1.0f, asfloat(v35))); // 01b00
        if (ex) v28 = asuint(vmax(asfloat(v28), asfloat(v35))); // 01b04
    }
    live = live || j_01b08; // 01b08
    if (live) {
        ex = m14; // 01b08
        { s16 = c_1_e0_80_0; s17 = c_1_e0_80_1; s18 = c_1_e0_80_2; s19 = c_1_e0_80_3; s20 = c_1_e0_80_4; s21 = c_1_e0_80_5; s22 = c_1_e0_80_6; s23 = c_1_e0_80_7; } // 01b14
        if (ex) v28 = asuint(saturate(pmax(asfloat(v28), asfloat(v28)))); // 01b1c
        if (ex) v39 = 0x8u & v13; // 01b24
        { uint2 w = cbv_at(e_1_e0, 112u); s24 = view_dword(w, 0u); s25 = view_dword(w, 1u); s26 = view_dword(w, 2u); s27 = view_dword(w, 3u); } // 01b2c
        if (ex) v30 = m10 ? s21 : v30; // 01b34
        if (ex) v28 = asuint(fmad(asfloat(s17), asfloat(v28), asfloat(s16))); // 01b3c
        if (ex) v30 = m12 ? s22 : v30; // 01b44
        if (ex) v38 = vcc ? s23 : v30; // 01b4c
        if (ex) v30 = s24; // 01b58
        if (ex) v30 = m10 ? s25 : v30; // 01b5c
        m10 = ex; // 01b64
        if (ex) v30 = m12 ? s26 : v30; // 01b68
        if (ex) v30 = vcc ? s27 : v30; // 01b70
        if (ex) v35 = asuint(mul_legacy(asfloat(v28), asfloat(v30))); // 01b78
        if (ex) v28 = 0x3f800000u; // 01b7c
        ex = ex && (0x0u == v39); // 01b80
        j_01ba4 = j_01ba4 || (!ex); live = !(!ex); // 01b84
    }
    if (live) {
        if (ex) { float4 t = tex(e_0_760).Load(int3(uint2(v36, v37), 0)); v28 = asuint(t.x); } // 01b98
    }
    live = live || j_01ba4; // 01ba4
    if (live) {
        ex = m10; // 01ba4
        if (ex) v30 = 0x0u; // 01ba8
        m10 = ex; // 01bac
        ex = ex && (0.0f < asfloat(v28)); // 01bb4
        j_01be0 = j_01be0 || (!ex); live = !(!ex); // 01bb8
    }
    if (live) {
        { s12 = c_1_e0_80_0; s13 = c_1_e0_80_1; s14 = c_1_e0_80_2; s15 = c_1_e0_80_3; s16 = c_1_e0_80_4; s17 = c_1_e0_80_5; s18 = c_1_e0_80_6; s19 = c_1_e0_80_7; } // 01bbc
        if (ex) v30 = asuint(fadd(asfloat(s14), -1.0f)); // 01bc8
        if (ex) v30 = asuint(fmad(asfloat(v30), asfloat(v28), 1.0f)); // 01bd0
        if (ex) v38 = asuint(mul_legacy(asfloat(v30), asfloat(v38))); // 01bd8
        if (ex) v30 = v28; // 01bdc
    }
    live = live || j_01be0; // 01be0
    if (live) {
        ex = m10; // 01be0
        s20 = 0x92u; // 01bec
        s21 = 0xc00000u; // 01bf0
        s22 = 0x14000000u; // 01bf8
        s23 = 0x0u; // 01bfc
        m10 = ex && (2.0f > asfloat(v38)); // 01c00
        m10 = vcc || m10; scc = m10; // 01c08
        vcc = ex && m40; scc = vcc; // 01c0c
        if (ex) v39 = m10 ? 0x1u : 0x0u; // 01c10
        if (ex) { float4 t = tex(e_0_420).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v25), asfloat(v26)), 0.0f); v28 = asuint(t.x); } // 01c1c
        j_01ca4 = j_01ca4 || (!vcc); live = !(!vcc); // 01c28
    }
    if (live) {
        if (ex) v36 = 0xffffffffu; // 01c2c
        m10 = m10 != true; scc = m10; // 01c30
        { bool t = m10; m24 = ex; ex = ex && t; scc = ex; } // 01c34
        j_01c94 = j_01c94 || (!ex); live = !(!ex); // 01c38
    }
    if (live) {
        s20 = 0x92u; // 01c44
        s21 = 0xc00000u; // 01c48
        s22 = 0x14000000u; // 01c50
        s23 = 0x0u; // 01c54
        if (ex) { float4 t = tex(e_0_520).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v25), asfloat(v26)), 0.0f); v36 = asuint(t.x); v37 = asuint(t.y); } // 01c5c
        if (ex) v36 = asuint(fsub(asfloat(v27), asfloat(v36))); // 01c6c
        if (ex) v33 = asuint(fmad(0.5f, asfloat(v33), asfloat(v37))); // 01c70
        if (ex) v36 = asuint(mul_legacy(asfloat(v36), asfloat(v35))); // 01c78
        vcc = ex && (asfloat(v27) > asfloat(v33)); // 01c7c
        m10 = ex && (!(2.0f < asfloat(v36))); // 01c80
        m10 = m10 || vcc; scc = m10; // 01c88
        if (ex) v36 = m10 ? 0xffffffffu : 0x0u; // 01c8c
    }
    live = live || j_01c94; // 01c94
    if (live) {
        ex = m24; // 01c94
        vcc = ex && (0xffffffffu == v36); // 01c98
        if (ex) v39 = vcc ? 0x1u : 0x0u; // 01c9c
    }
    live = live || j_01ca4; // 01ca4
    if (live) {
        if (ex) v33 = asuint(fadd(asfloat(v29), asfloat(v29))); // 01cb0
        if (ex) v36 = asuint(mul_legacy(0.5f, asfloat(v31))); // 01cb4
        if (ex) v37 = asuint(mul_legacy(0.25f, asfloat(v29))); // 01cb8
        if (ex) v41 = asuint(mul_legacy(0.5f, asfloat(v29))); // 01cc0
        if (ex) v42 = asuint(mul_legacy(-0.125f, asfloat(v31))); // 01cc4
        if (ex) v33 = asuint(fmad(asfloat(s58), asfloat(v33), asfloat(v25))); // 01ccc
        if (ex) v36 = asuint(fmad(asfloat(s59), asfloat(v36), asfloat(v26))); // 01cd4
        if (ex) v40 = asuint(fmad(asfloat(s58), fneg(asfloat(v31)), asfloat(v25))); // 01cdc
        if (ex) v37 = asuint(fmad(asfloat(s59), asfloat(v37), asfloat(v26))); // 01ce4
        s20 = 0x3092u; // 01cec
        s21 = 0xc00000u; // 01cf0
        s22 = 0x18500000u; // 01cf8
        s23 = 0x0u; // 01d00
        if (ex) v41 = asuint(fmad(asfloat(s58), asfloat(v41), asfloat(v25))); // 01d04
        if (ex) v42 = asuint(fmad(asfloat(s59), asfloat(v42), asfloat(v26))); // 01d0c
        m44 = ex; // 01d14
        if (ex) { float4 t = float4(tex(e_0_360).SampleCmpLevelZero(SAMPLER_00003092_00c00000_18500000_00000000, float2(asfloat(v33), asfloat(v36)), asfloat(v27)), 0.0f, 0.0f, 0.0f); v33 = asuint(t.x); } // 01d1c
        if (ex) { float4 t = float4(tex(e_0_360).SampleCmpLevelZero(SAMPLER_00003092_00c00000_18500000_00000000, float2(asfloat(v40), asfloat(v37)), asfloat(v27)), 0.0f, 0.0f, 0.0f); v36 = asuint(t.x); } // 01d28
        if (ex) { float4 t = float4(tex(e_0_360).SampleCmpLevelZero(SAMPLER_00003092_00c00000_18500000_00000000, float2(asfloat(v41), asfloat(v42)), asfloat(v27)), 0.0f, 0.0f, 0.0f); v37 = asuint(t.x); } // 01d34
        if (ex) v33 = asuint(fadd(asfloat(v33), asfloat(v36))); // 01d44
        if (ex) v36 = asuint(fadd(asfloat(v33), asfloat(v37))); // 01d4c
        if (ex) v37 = 0x0u; // 01d50
        if (ex) v33 = asuint(mul_legacy(0.333333343f, asfloat(v36))); // 01d54
        ex = ex && (0x0u == v39); // 01d5c
        j_02568 = j_02568 || (!ex); live = !(!ex); // 01d60
    }
    if (live) {
        vcc = ex && (0.0001f <= asfloat(v33)); // 01d64
        if (ex) v39 = 0x0u; // 01d6c
        m10 = m8 != true; scc = m10; // 01d70
        m10 = m10 || vcc; scc = m10; // 01d74
        { bool t = m10; m46 = ex; ex = ex && t; scc = ex; } // 01d78
        j_0255c = j_0255c || (!ex); live = !(!ex); // 01d7c
    }
    if (live) {
        if (ex) v37 = asuint(fmul(fmad(asfloat(v30), 0.5f, 0.5f), 2.0f)); // 01d80
        if (ex) v29 = asuint(mul_legacy(asfloat(v38), asfloat(v29))); // 01d88
        if (ex) v39 = asuint(rcp_(asfloat(v38))); // 01d8c
        if (ex) v31 = asuint(mul_legacy(asfloat(v38), asfloat(v31))); // 01d90
        if (ex) v37 = asuint(mul_legacy(asfloat(v38), asfloat(v37))); // 01d9c
        if (ex) v38 = asuint(mul_legacy(asfloat(s58), asfloat(v29))); // 01da0
        if (ex) v29 = asuint(mul_legacy(asfloat(v29), asfloat(v55))); // 01da4
        if (ex) v42 = v25; // 01da8
        s40 = 0x92u; // 01dac
        if (ex) v32 = asuint(mul_legacy(asfloat(v37), asfloat(v32))); // 01db0
        if (ex) v37 = asuint(mul_legacy(asfloat(s58), asfloat(v31))); // 01db4
        if (ex) v40 = asuint(mul_legacy(0.965925813f, asfloat(v38))); // 01db8
        if (ex) v31 = asuint(mul_legacy(asfloat(v31), asfloat(v55))); // 01dc0
        s41 = 0xc00000u; // 01dc4
        s42 = 0x14000000u; // 01dcc
        s43 = 0x0u; // 01dd0
        if (ex) v40 = asuint(fmad(0.258819073f, asfloat(v37), fneg(asfloat(v40)))); // 01dd4
        if (ex) v41 = asuint(mul_legacy(0.965925813f, asfloat(v31))); // 01de0
        if (ex) v43 = asuint(mul_legacy(0.70710665f, asfloat(v29))); // 01de8
        if (ex) v44 = v25; // 01df0
        if (ex) v42 = asuint(fmad(0.0441941731f, asfloat(v40), asfloat(v42))); // 01df4
        if (ex) v41 = asuint(fmad(0.258819073f, asfloat(v29), asfloat(v41))); // 01dfc
        if (ex) v40 = v26; // 01e04
        if (ex) v43 = asuint(fmad(-0.707106888f, asfloat(v31), fneg(asfloat(v43)))); // 01e08
        if (ex) v40 = asuint(fmad(0.0441941731f, asfloat(v41), asfloat(v40))); // 01e14
        if (ex) v41 = v27; // 01e1c
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v42), asfloat(v40)), 0.0f); v40 = asuint(t.x); } // 01e24
        if (ex) v42 = asuint(mul_legacy(0.70710665f, asfloat(v37))); // 01e30
        if (ex) v41 = asuint(fmad(-0.0441941731f, asfloat(v32), asfloat(v41))); // 01e38
        if (ex) v42 = asuint(fmad(0.707106888f, asfloat(v38), fneg(asfloat(v42)))); // 01e40
        if (ex) v44 = asuint(fmad(0.0950907245f, asfloat(v42), asfloat(v44))); // 01e4c
        if (ex) v42 = v26; // 01e54
        if (ex) v42 = asuint(fmad(0.0950907245f, asfloat(v43), asfloat(v42))); // 01e58
        if (ex) v43 = v27; // 01e60
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v44), asfloat(v42)), 0.0f); v42 = asuint(t.x); } // 01e64
        if (ex) v43 = asuint(fmad(-0.0950907245f, asfloat(v32), asfloat(v43))); // 01e70
        if (ex) v44 = v25; // 01e78
        vcc = ex && (asfloat(v41) > asfloat(v40)); // 01e80
        if (ex) v41 = vcc ? 0x3f74afb1u : 0x0u; // 01e84
        if (ex) v40 = asuint(mul_legacy(asfloat(v41), asfloat(v40))); // 01e90
        m10 = ex && (asfloat(v43) > asfloat(v42)); // 01e98
        if (ex) v43 = m10 ? 0x3f67a822u : 0x0u; // 01ea0
        if (ex) v40 = asuint(fmad(asfloat(v43), asfloat(v42), asfloat(v40))); // 01eac
        if (ex) v42 = asuint(mul_legacy(0.258819163f, asfloat(v38))); // 01eb0
        if (ex) v41 = asuint(fadd(asfloat(v43), asfloat(v41))); // 01eb8
        if (ex) v43 = asuint(mul_legacy(0.258819163f, asfloat(v31))); // 01ebc
        if (ex) v42 = asuint(fmad(0.965925813f, asfloat(v37), fneg(asfloat(v42)))); // 01ec4
        if (ex) v43 = asuint(fmad(0.965925813f, asfloat(v29), asfloat(v43))); // 01ed0
        if (ex) v44 = asuint(fmad(0.157518f, asfloat(v42), asfloat(v44))); // 01ed8
        if (ex) v42 = v26; // 01ee0
        if (ex) v42 = asuint(fmad(0.157518f, asfloat(v43), asfloat(v42))); // 01ee4
        if (ex) v43 = v27; // 01eec
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v44), asfloat(v42)), 0.0f); v42 = asuint(t.x); } // 01ef0
        if (ex) v43 = asuint(fmad(-0.157518f, asfloat(v32), asfloat(v43))); // 01efc
        if (ex) v44 = v25; // 01f04
        m12 = ex && (asfloat(v43) > asfloat(v42)); // 01f0c
        if (ex) v43 = m12 ? 0x3f57ace6u : 0x0u; // 01f14
        if (ex) v40 = asuint(fmad(asfloat(v43), asfloat(v42), asfloat(v40))); // 01f20
        if (ex) v42 = asuint(mul_legacy(0.965925694f, asfloat(v37))); // 01f24
        if (ex) v41 = asuint(fadd(asfloat(v41), asfloat(v43))); // 01f2c
        if (ex) v43 = asuint(mul_legacy(0.965925694f, asfloat(v29))); // 01f30
        if (ex) v42 = asuint(fmad(-0.258819431f, asfloat(v38), fneg(asfloat(v42)))); // 01f38
        if (ex) v43 = asuint(fmad(0.258819431f, asfloat(v31), fneg(asfloat(v43)))); // 01f44
        if (ex) v44 = asuint(fmad(0.229639664f, asfloat(v42), asfloat(v44))); // 01f50
        if (ex) v42 = v26; // 01f58
        if (ex) v42 = asuint(fmad(0.229639664f, asfloat(v43), asfloat(v42))); // 01f5c
        if (ex) v43 = v27; // 01f64
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v44), asfloat(v42)), 0.0f); v42 = asuint(t.x); } // 01f68
        if (ex) v43 = asuint(fmad(-0.229639664f, asfloat(v32), asfloat(v43))); // 01f74
        if (ex) v44 = v25; // 01f7c
        m14 = ex && (asfloat(v43) > asfloat(v42)); // 01f84
        if (ex) v43 = m14 ? 0x3f453656u : 0x0u; // 01f8c
        if (ex) v40 = asuint(fmad(asfloat(v43), asfloat(v42), asfloat(v40))); // 01f98
        if (ex) v42 = asuint(mul_legacy(0.707106769f, asfloat(v38))); // 01f9c
        if (ex) v41 = asuint(fadd(asfloat(v41), asfloat(v43))); // 01fa4
        if (ex) v43 = asuint(mul_legacy(0.707106769f, asfloat(v31))); // 01fa8
        if (ex) v42 = asuint(fmad(0.707106829f, asfloat(v37), asfloat(v42))); // 01fb0
        if (ex) v43 = asuint(fmad(0.707106829f, asfloat(v29), fneg(asfloat(v43)))); // 01fb8
        if (ex) v44 = asuint(fmad(0.310293138f, asfloat(v42), asfloat(v44))); // 01fc4
        if (ex) v42 = v26; // 01fcc
        if (ex) v42 = asuint(fmad(0.310293138f, asfloat(v43), asfloat(v42))); // 01fd0
        if (ex) v43 = v27; // 01fd8
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v44), asfloat(v42)), 0.0f); v42 = asuint(t.x); } // 01fdc
        if (ex) v43 = asuint(fmad(-0.310293138f, asfloat(v32), asfloat(v43))); // 01fe8
        if (ex) v44 = v25; // 01ff0
        m16 = ex && (asfloat(v43) > asfloat(v42)); // 01ff8
        if (ex) v43 = m16 ? 0x3f3090a1u : 0x0u; // 02000
        if (ex) v40 = asuint(fmad(asfloat(v43), asfloat(v42), asfloat(v40))); // 0200c
        if (ex) v42 = asuint(mul_legacy(0.258819491f, asfloat(v37))); // 02010
        if (ex) v41 = asuint(fadd(asfloat(v41), asfloat(v43))); // 02018
        if (ex) v43 = asuint(mul_legacy(0.258819491f, asfloat(v29))); // 0201c
        if (ex) v42 = asuint(fmad(-0.965925694f, asfloat(v38), fneg(asfloat(v42)))); // 02024
        if (ex) v43 = asuint(fmad(0.965925694f, asfloat(v31), fneg(asfloat(v43)))); // 02030
        if (ex) v44 = asuint(fmad(0.398655891f, asfloat(v42), asfloat(v44))); // 0203c
        if (ex) v42 = v26; // 02044
        if (ex) v42 = asuint(fmad(0.398655891f, asfloat(v43), asfloat(v42))); // 02048
        if (ex) v43 = v27; // 02050
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v44), asfloat(v42)), 0.0f); v42 = asuint(t.x); } // 02054
        if (ex) v43 = asuint(fmad(-0.398655891f, asfloat(v32), asfloat(v43))); // 02060
        if (ex) v44 = v25; // 02068
        m18 = ex && (asfloat(v43) > asfloat(v42)); // 02070
        if (ex) v43 = m18 ? 0x3f19f1b0u : 0x0u; // 02078
        if (ex) v40 = asuint(fmad(asfloat(v43), asfloat(v42), asfloat(v40))); // 02084
        if (ex) v42 = asuint(mul_legacy(0.258817255f, asfloat(v37))); // 02088
        if (ex) v41 = asuint(fadd(asfloat(v41), asfloat(v43))); // 02090
        if (ex) v43 = asuint(mul_legacy(0.258817255f, asfloat(v29))); // 02094
        if (ex) v42 = asuint(fmad(0.96592629f, asfloat(v38), fneg(asfloat(v42)))); // 0209c
        if (ex) v43 = asuint(fmad(-0.96592629f, asfloat(v31), fneg(asfloat(v43)))); // 020a8
        if (ex) v44 = asuint(fmad(0.494105875f, asfloat(v42), asfloat(v44))); // 020b4
        if (ex) v42 = v26; // 020bc
        if (ex) v42 = asuint(fmad(0.494105875f, asfloat(v43), asfloat(v42))); // 020c0
        if (ex) v43 = v27; // 020c8
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v44), asfloat(v42)), 0.0f); v42 = asuint(t.x); } // 020cc
        if (ex) v43 = asuint(fmad(-0.494105875f, asfloat(v32), asfloat(v43))); // 020d8
        if (ex) v44 = v25; // 020e0
        m20 = ex && (asfloat(v43) > asfloat(v42)); // 020e8
        if (ex) v43 = m20 ? 0x3f018247u : 0x0u; // 020f0
        if (ex) v40 = asuint(fmad(asfloat(v43), asfloat(v42), asfloat(v40))); // 020fc
        if (ex) v42 = asuint(mul_legacy(0.707107067f, asfloat(v38))); // 02100
        if (ex) v41 = asuint(fadd(asfloat(v41), asfloat(v43))); // 02108
        if (ex) v43 = asuint(mul_legacy(0.707107067f, asfloat(v31))); // 0210c
        if (ex) v42 = asuint(fmad(0.707106531f, asfloat(v37), fneg(asfloat(v42)))); // 02114
        if (ex) v43 = asuint(fmad(0.707106531f, asfloat(v29), asfloat(v43))); // 02120
        if (ex) v44 = asuint(fmad(0.596151292f, asfloat(v42), asfloat(v44))); // 02128
        if (ex) v42 = v26; // 02130
        if (ex) v42 = asuint(fmad(0.596151292f, asfloat(v43), asfloat(v42))); // 02134
        if (ex) v43 = v27; // 0213c
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v44), asfloat(v42)), 0.0f); v42 = asuint(t.x); } // 02140
        if (ex) v43 = asuint(fmad(-0.596151292f, asfloat(v32), asfloat(v43))); // 0214c
        if (ex) v44 = v25; // 02154
        m22 = ex && (asfloat(v43) > asfloat(v42)); // 0215c
        if (ex) v43 = m22 ? 0x3ecec542u : 0x0u; // 02164
        if (ex) v40 = asuint(fmad(asfloat(v43), asfloat(v42), asfloat(v40))); // 02170
        if (ex) v42 = asuint(mul_legacy(0.965925634f, asfloat(v37))); // 02174
        if (ex) v41 = asuint(fadd(asfloat(v41), asfloat(v43))); // 0217c
        if (ex) v43 = asuint(mul_legacy(0.965925634f, asfloat(v29))); // 02180
        if (ex) v42 = asuint(fmad(0.258819818f, asfloat(v38), fneg(asfloat(v42)))); // 02188
        if (ex) v43 = asuint(fmad(-0.258819818f, asfloat(v31), fneg(asfloat(v43)))); // 02194
        if (ex) v44 = asuint(fmad(0.704390585f, asfloat(v42), asfloat(v44))); // 021a0
        if (ex) v42 = v26; // 021a8
        if (ex) v42 = asuint(fmad(0.704390585f, asfloat(v43), asfloat(v42))); // 021ac
        if (ex) v43 = v27; // 021b4
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v44), asfloat(v42)), 0.0f); v42 = asuint(t.x); } // 021b8
        if (ex) v43 = asuint(fmad(-0.704390585f, asfloat(v32), asfloat(v43))); // 021c4
        if (ex) v44 = v25; // 021cc
        m24 = ex && (asfloat(v43) > asfloat(v42)); // 021d4
        if (ex) v43 = m24 ? 0x3e975a1eu : 0x0u; // 021dc
        if (ex) v40 = asuint(fmad(asfloat(v43), asfloat(v42), asfloat(v40))); // 021e8
        if (ex) v42 = asuint(mul_legacy(0.258816f, asfloat(v38))); // 021ec
        if (ex) v41 = asuint(fadd(asfloat(v41), asfloat(v43))); // 021f4
        if (ex) v43 = asuint(mul_legacy(0.258816f, asfloat(v31))); // 021f8
        if (ex) v42 = asuint(fmad(0.965926647f, asfloat(v37), asfloat(v42))); // 02200
        if (ex) v43 = asuint(fmad(0.965926647f, asfloat(v29), fneg(asfloat(v43)))); // 02208
        if (ex) v44 = asuint(fmad(0.818487585f, asfloat(v42), asfloat(v44))); // 02214
        if (ex) v42 = v26; // 0221c
        if (ex) v42 = asuint(fmad(0.818487585f, asfloat(v43), asfloat(v42))); // 02220
        if (ex) v43 = v27; // 02228
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v44), asfloat(v42)), 0.0f); v42 = asuint(t.x); } // 0222c
        if (ex) v43 = asuint(fmad(-0.818487585f, asfloat(v32), asfloat(v43))); // 02238
        if (ex) v44 = v25; // 02240
        m26 = ex && (asfloat(v43) > asfloat(v42)); // 02248
        if (ex) v43 = m26 ? 0x3e39de64u : 0x0u; // 02250
        if (ex) v40 = asuint(fmad(asfloat(v43), asfloat(v42), asfloat(v40))); // 0225c
        if (ex) v42 = asuint(mul_legacy(0.707107961f, asfloat(v37))); // 02260
        if (ex) v41 = asuint(fadd(asfloat(v41), asfloat(v43))); // 02268
        if (ex) v43 = asuint(mul_legacy(0.707107961f, asfloat(v29))); // 0226c
        if (ex) v42 = asuint(fmad(-0.707105637f, asfloat(v38), fneg(asfloat(v42)))); // 02274
        if (ex) v38 = asuint(mul_legacy(0.965925753f, asfloat(v38))); // 02280
        if (ex) v43 = asuint(fmad(0.707105637f, asfloat(v31), fneg(asfloat(v43)))); // 02288
        if (ex) v31 = asuint(mul_legacy(0.965925753f, asfloat(v31))); // 02294
        if (ex) v44 = asuint(fmad(0.938155591f, asfloat(v42), asfloat(v44))); // 0229c
        if (ex) v42 = v26; // 022a4
        if (ex) v38 = asuint(fmad(0.258819222f, asfloat(v37), asfloat(v38))); // 022a8
        if (ex) v29 = asuint(fmad(0.258819222f, asfloat(v29), fneg(asfloat(v31)))); // 022b0
        if (ex) v31 = v25; // 022bc
        if (ex) v37 = v26; // 022c0
        if (ex) v42 = asuint(fmad(0.938155591f, asfloat(v43), asfloat(v42))); // 022c4
        if (ex) v43 = v27; // 022cc
        if (ex) v31 = asuint(fmad(1.06314647f, asfloat(v38), asfloat(v31))); // 022d0
        if (ex) v37 = asuint(fmad(1.06314647f, asfloat(v29), asfloat(v37))); // 022d8
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v44), asfloat(v42)), 0.0f); v42 = asuint(t.x); } // 022e0
        if (ex) v43 = asuint(fmad(-0.938155591f, asfloat(v32), asfloat(v43))); // 022ec
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v31), asfloat(v37)), 0.0f); v29 = asuint(t.x); } // 022f4
        if (ex) v31 = v27; // 02300
        if (ex) v31 = asuint(fmad(-1.06314647f, asfloat(v32), asfloat(v31))); // 02304
        m28 = ex && (asfloat(v43) > asfloat(v42)); // 02310
        m30 = ex && (asfloat(v31) > asfloat(v29)); // 0231c
        if (ex) v43 = m28 ? 0x3d7d5090u : 0x0u; // 02324
        if (ex) v31 = m30 ? 0xbd8152f0u : 0x0u; // 02330
        if (ex) v40 = asuint(fmad(asfloat(v43), asfloat(v42), asfloat(v40))); // 0233c
        if (ex) v41 = asuint(fadd(asfloat(v41), asfloat(v43))); // 02340
        if (ex) v40 = asuint(fmad(asfloat(v31), asfloat(v29), asfloat(v40))); // 02344
        if (ex) v29 = asuint(fadd(asfloat(v41), asfloat(v31))); // 02348
        if (ex) v31 = asuint(pmax(0.000010f, asfloat(v29))); // 0234c
        m32 = ex && ((0.0f < asfloat(v29)) || (0.0f > asfloat(v29))); // 02354
        if (ex) v31 = asuint(rcp_(asfloat(v31))); // 0235c
        if (ex) v31 = asuint(fmad(asfloat(v31), fneg(asfloat(v40)), asfloat(v27))); // 02360
        if (ex) v31 = asuint(mul_legacy(asfloat(v31), asfloat(v35))); // 02368
        if (ex) v35 = asuint(mul_legacy(0.000325520843f, asfloat(v36))); // 0236c
        if (ex) v29 = m32 ? v31 : 0x0u; // 02374
        if (ex) v35 = m8 ? 0x3a800000u : v35; // 0237c
        if (ex) v29 = asuint(saturate(mul_legacy(asfloat(v29), asfloat(v39)))); // 02388
        if (ex) v29 = asuint(pmax(0.031250f, asfloat(v29))); // 02390
        if (ex) v31 = asuint(mul_legacy(asfloat(v29), asfloat(v29))); // 02398
        if (ex) v29 = asuint(saturate(mul_legacy(3.0f, asfloat(v29)))); // 0239c
        if (ex) v36 = asuint(pmin(0.00195312488f, asfloat(v31))); // 023a8
        if (ex) v32 = asuint(rcp_(asfloat(v31))); // 023b0
        if (ex) v29 = asuint(mul_legacy(asfloat(v29), asfloat(v30))); // 023b4
        if (ex) v36 = asuint(saturate(fadd(-0.0009765625f, asfloat(v36)))); // 023b8
        if (ex) v36 = vcc ? 0x0u : v36; // 023c4
        if (ex) v35 = asuint(fadd(asfloat(v36), asfloat(v35))); // 023cc
        if (ex) v36 = asuint(pmin(0.00904224627f, asfloat(v31))); // 023d0
        if (ex) v36 = asuint(saturate(fadd(-0.00195312488f, asfloat(v36)))); // 023d8
        if (ex) v36 = m10 ? 0x0u : v36; // 023e4
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v36))); // 023ec
        if (ex) v36 = asuint(pmin(0.0248119198f, asfloat(v31))); // 023f0
        if (ex) v36 = asuint(saturate(fadd(-0.00904224627f, asfloat(v36)))); // 023f8
        if (ex) v36 = m12 ? 0x0u : v36; // 02404
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v36))); // 0240c
        if (ex) v36 = asuint(pmin(0.052734375f, asfloat(v31))); // 02410
        if (ex) v36 = asuint(saturate(fadd(-0.0248119198f, asfloat(v36)))); // 02418
        if (ex) v36 = m14 ? 0x0u : v36; // 02424
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v36))); // 0242c
        if (ex) v36 = asuint(pmin(0.0962818339f, asfloat(v31))); // 02430
        if (ex) v36 = asuint(saturate(fadd(-0.052734375f, asfloat(v36)))); // 02438
        if (ex) v36 = m16 ? 0x0u : v36; // 02444
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v36))); // 0244c
        if (ex) v36 = asuint(pmin(0.158926517f, asfloat(v31))); // 02450
        if (ex) v36 = asuint(saturate(fadd(-0.0962818339f, asfloat(v36)))); // 02458
        if (ex) v36 = m18 ? 0x0u : v36; // 02464
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v36))); // 0246c
        if (ex) v36 = asuint(pmin(0.24414061f, asfloat(v31))); // 02470
        if (ex) v36 = asuint(saturate(fadd(-0.158926517f, asfloat(v36)))); // 02478
        if (ex) v36 = m20 ? 0x0u : v36; // 02484
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v36))); // 0248c
        if (ex) v36 = asuint(pmin(0.35539636f, asfloat(v31))); // 02490
        if (ex) v36 = asuint(saturate(fadd(-0.24414061f, asfloat(v36)))); // 02498
        if (ex) v36 = m22 ? 0x0u : v36; // 024a4
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v36))); // 024ac
        if (ex) v36 = asuint(pmin(0.49616611f, asfloat(v31))); // 024b0
        if (ex) v36 = asuint(saturate(fadd(-0.35539636f, asfloat(v36)))); // 024b8
        if (ex) v36 = m24 ? 0x0u : v36; // 024c4
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v36))); // 024cc
        if (ex) v36 = asuint(pmin(0.669921935f, asfloat(v31))); // 024d0
        if (ex) v36 = asuint(saturate(fadd(-0.49616611f, asfloat(v36)))); // 024d8
        if (ex) v36 = m26 ? 0x0u : v36; // 024e4
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v36))); // 024ec
        if (ex) v36 = asuint(pmin(0.880135894f, asfloat(v31))); // 024f0
        if (ex) v31 = asuint(pmin(1.13028038f, asfloat(v31))); // 024f8
        if (ex) v36 = asuint(saturate(fadd(-0.669921935f, asfloat(v36)))); // 02500
        if (ex) v31 = asuint(saturate(fadd(-0.880135894f, asfloat(v31)))); // 0250c
        if (ex) v36 = m28 ? 0x0u : v36; // 02518
        if (ex) v31 = m30 ? 0x0u : v31; // 02520
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v36))); // 02528
        if (ex) v31 = asuint(fadd(asfloat(v35), asfloat(v31))); // 0252c
        if (ex) v31 = asuint(mul_legacy(asfloat(v31), asfloat(v32))); // 02530
        if (ex) v32 = asuint(mul_legacy(asfloat(v31), asfloat(v33))); // 02534
        if (ex) v31 = m8 ? v32 : v31; // 02538
        if (ex) v39 = asuint(mul_legacy(asfloat(v31), asfloat(v31))); // 02540
        if (ex) v30 = asuint(fmad(asfloat(v31), -2.0f, 3.0f)); // 02544
        if (ex) v30 = asuint(fmad(asfloat(v39), asfloat(v30), fneg(asfloat(v39)))); // 02550
        if (ex) v39 = asuint(fmad(asfloat(v29), asfloat(v30), asfloat(v39))); // 02558
    }
    live = live || j_0255c; // 0255c
    if (live) {
        ex = m46; // 0255c
        if (ex) v37 = 0x1u; // 02560
        if (ex) v33 = v39; // 02564
    }
    live = live || j_02568; // 02568
    if (live) {
        ex = m44; // 02568
        if (ex) v29 = 0x3f800000u; // 0256c
        m20 = ex; // 02570
        if (ex) v30 = v29; // 02574
        if (ex) v31 = v29; // 02578
        ex = ex && (asfloat(v28) < asfloat(v27)); // 0257c
        j_025b4 = j_025b4 || (!ex); live = !(!ex); // 02580
    }
    if (live) {
        s16 = 0x92u; // 0258c
        s17 = 0xc00000u; // 02590
        s18 = 0x14500000u; // 02598
        s19 = 0x0u; // 025a0
        if (ex) { float4 t = tex(e_0_3e0).SampleLevel(SAMPLER_00000092_00c00000_14500000_00000000, float2(asfloat(v25), asfloat(v26)), 0.0f); v29 = asuint(t.x); v30 = asuint(t.y); v31 = asuint(t.z); } // 025a8
    }
    live = live || j_025b4; // 025b4
    if (live) {
        ex = m20; // 025b4
        if (ex) v25 = 0x3f800000u; // 025b8
        if (ex) v26 = 0x0u; // 025bc
        vcc = ex && m82; scc = vcc; // 025c0
        j_02614 = j_02614 || (!vcc); live = !(!vcc); // 025c4
    }
    if (live) {
        if (ex) v3 = asuint(vmin(vmin(asfloat(v3), asfloat(v4)), asfloat(v5))); // 025c8
        if (ex) v4 = uint(int(asfloat(s53))); // 025d0
        if (ex) v3 = asuint(pmin(1.0f, asfloat(v3))); // 025d4
        s8 = v4; // v_readfirstlane: this lane // 025d8
        if (ex) v4 = asuint(vmin(asfloat(v3), asfloat(v6))); // 025dc
        scc = s8 == 0x3u; // 025e0
        m8 = scc ? ex : false; // 025e4
        if (ex) v3 = m8 ? v3 : v4; // 025e8
        s8 = 0x41855556u; // 025f0
        if (ex) v4 = asuint(saturate(fmad(asfloat(v3), asfloat(s8), -7.0f))); // 025f8
        if (ex) v25 = asuint(saturate(fmad(asfloat(v3), asfloat(s8), -6.0f))); // 02604
        if (ex) v26 = asuint(mul_legacy(asfloat(v4), asfloat(v4))); // 02610
    }
    live = live || j_02614; // 02614
    if (live) {
        if (ex) v6 = asuint(saturate(fadd(asfloat(v26), asfloat(v33)))); // 02614
        if (ex) v27 = asuint(saturate(fadd(asfloat(v26), 1.0f))); // 0261c
        if (ex) v4 = asuint(saturate(fadd(asfloat(v26), asfloat(v30)))); // 02628
        if (ex) v3 = asuint(saturate(fadd(asfloat(v26), asfloat(v29)))); // 02630
        if (ex) v5 = asuint(saturate(fadd(asfloat(v26), asfloat(v31)))); // 02638
        if (ex) v30 = asuint(mul_legacy(asfloat(v27), asfloat(v6))); // 02640
        j_02658 = j_02658 || (true); live = !(true); // 02644
    }
    live = live || j_02648; // 02648
    if (live) {
        if (ex) v25 = v30; // 02648
        if (ex) v5 = v3; // 0264c
        if (ex) v4 = v3; // 02650
        if (ex) v37 = 0x0u; // 02654
    }
    live = live || j_02658; // 02658
    if (live) {
        vcc = ex && (0x0u != v37); // 02658
        if (ex) v6 = vcc ? 0xffffffffu : 0x0u; // 0265c
        { bool t = m2; m2 = ex; ex = ex && t; scc = ex; } // 02664
        j_026b4 = j_026b4 || (!ex); live = !(!ex); // 02668
    }
    if (live) {
        { s8 = c_1_0_272_0; s9 = c_1_0_272_1; s10 = c_1_0_272_2; s11 = c_1_0_272_3; } // 02678
        if (ex) v26 = asuint(mul_legacy(asfloat(s9), asfloat(v12))); // 02684
        if (ex) v26 = asuint(fmad(asfloat(s8), asfloat(v11), asfloat(v26))); // 02688
        if (ex) v26 = asuint(fmad(asfloat(s10), asfloat(v10), asfloat(v26))); // 0268c
        if (ex) v26 = asuint(saturate(mul_legacy(5.0f, asfloat(v26)))); // 02690
        if (ex) v27 = asuint(fadd(fmul(-2.0f, asfloat(v26)), 3.0f)); // 0269c
        if (ex) v26 = asuint(mul_legacy(asfloat(v26), asfloat(v26))); // 026a4
        if (ex) v26 = asuint(saturate(fmad(fneg(asfloat(v26)), asfloat(v27), 1.0f))); // 026a8
        if (ex) v30 = asuint(mul_legacy(asfloat(v26), asfloat(v30))); // 026b0
    }
    live = live || j_026b4; // 026b4
    if (live) {
        ex = m2; // 026b4
        if (ex) v8 = asuint(mul_legacy(asfloat(v30), asfloat(v8))); // 026b8
        vcc = ex && (0.0001f < asfloat(v30)); // 026bc
        m24 = ex; // 026c4
        if (ex) v8 = vcc ? v8 : v30; // 026c8
        ex = ex && (0.0001f < asfloat(v8)); // 026cc
        j_046b4 = j_046b4 || (!ex); live = !(!ex); // 026d4
    }
    if (live) {
        if (ex) v25 = asuint(fsub(1.0f, asfloat(v25))); // 026d8
        vcc = ex && !m76; scc = vcc; // 026dc
        j_02a6c = j_02a6c || (!vcc); live = !(!vcc); // 026e0
    }
    if (live) {
        if (ex) v26 = m78 ? 0x0u : v25; // 026ec
        scc = s89 == 0x0u; // 026f4
        j_02a74 = j_02a74 || (!scc); live = !(!scc); // 026f8
    }
    if (live) {
        { uint2 w = raw_const(e_0_140, sh_0_140, 1532u); s2 = view_dword(w, 0u); s3 = view_dword(w, 1u); } // 02708
        if (ex) v27 = s2 + v22; // 02714
        if (ex) v28 = s3 + v21; // 02718
        m2 = ex; // 0271c
        if (ex) v27 = asuint(float(v27)); // 02720
        if (ex) v28 = asuint(float(v28)); // 02724
        if (ex) v27 = asuint(mul_legacy(0.333333343f, asfloat(v27))); // 02728
        if (ex) v28 = asuint(mul_legacy(0.333333343f, asfloat(v28))); // 02730
        if (ex) v29 = asuint(fract_(asfloat(v27))); // 02738
        vcc = ex && (asfloat(v27) >= fneg(asfloat(v27))); // 0273c
        if (ex) v27 = vcc ? asuint(asfloat(v29)) : asuint(fneg(asfloat(v29))); // 02744
        if (ex) v29 = asuint(fract_(asfloat(v28))); // 0274c
        vcc = ex && (asfloat(v28) >= fneg(asfloat(v28))); // 02750
        if (ex) v27 = asuint(mul_legacy(3.0f, asfloat(v27))); // 02758
        if (ex) v28 = vcc ? asuint(asfloat(v29)) : asuint(fneg(asfloat(v29))); // 02760
        if (ex) v27 = asuint(fmad(9.0f, asfloat(v28), asfloat(v27))); // 02768
        if (ex) v27 = uint(int(asfloat(v27))); // 02770
        if (ex) v27 = s54 + v27; // 02774
        if (ex) v28 = mul_hi_u32(0x38e38e39u, v27); // 02778
        if (ex) v28 = v28 >> (0x1u & 31u); // 02784
        if (ex) v28 = (v28 << (0x3u & 31u)) + v28; // 02788
        if (ex) v28 = v27 - v28; // 02790
        if (ex) v27 = 0x3f666666u; // 02794
        ex = ex && (0x0u != v28); // 0279c
        if (ex) v27 = (v28 << (0x2u & 31u)) + 0x1cu; // 027a0
        if (ex) v27 = 0x1cu & v27; // 027a8
        if (ex) v27 = bfe_u32(0x18476352u, v27, 0x4u); // 027ac
        if (ex) v27 = asuint(float(v27 & 0xffu)); // 027b8
        if (ex) v27 = asuint(mul_legacy(0.1f, asfloat(v27))); // 027bc
        ex = m2; // 027c4
        if (ex) v28 = asuint(mul_legacy(0.5f, asfloat(v27))); // 027c8
        if (ex) v29 = asuint(float(v22)); // 027cc
        if (ex) v22 = v22 >> (0x1u & 31u); // 027d8
        if (ex) v28 = asuint(trunc_(asfloat(v28))); // 027dc
        if (ex) v31 = v29; // 027e0
        if (ex) v33 = v29; // 027e4
        if (ex) v27 = asuint(fmad(asfloat(v27), 0.5f, fneg(asfloat(v28)))); // 027e8
        if (ex) v28 = asuint(float(v21)); // 027f0
        if (ex) v21 = v21 >> (0x1u & 31u); // 027f4
        if (ex) v30 = asuint(sin_turns(asfloat(v27))); // 027f8
        if (ex) v32 = v28; // 027fc
        if (ex) v35 = v28; // 02800
        if (ex) v27 = asuint(cos_turns(asfloat(v27))); // 02804
        if (ex) v33 = asuint(fmad(1.05f, asfloat(v30), asfloat(v33))); // 02808
        if (ex) v32 = asuint(fmad(1.05f, asfloat(v30), asfloat(v32))); // 02810
        if (ex) v28 = asuint(fmad(-1.05f, asfloat(v30), asfloat(v28))); // 02818
        if (ex) v35 = asuint(fmad(1.05f, asfloat(v27), asfloat(v35))); // 02820
        if (ex) v31 = asuint(fmad(-1.05f, asfloat(v27), asfloat(v31))); // 02828
        if (ex) v29 = asuint(fmad(1.05f, asfloat(v27), asfloat(v29))); // 02830
        if (ex) v30 = uint(asfloat(v32)); // 02838
        if (ex) v28 = uint(asfloat(v28)); // 0283c
        if (ex) v32 = uint(asfloat(v35)); // 02840
        if (ex) v27 = uint(asfloat(v31)); // 02844
        if (ex) v31 = uint(asfloat(v33)); // 02848
        if (ex) v29 = uint(asfloat(v29)); // 0284c
        if (ex) v30 = v30 >> (0x1u & 31u); // 02850
        if (ex) v32 = v32 >> (0x1u & 31u); // 02854
        if (ex) v27 = v27 >> (0x1u & 31u); // 02858
        if (ex) v31 = v31 >> (0x1u & 31u); // 0285c
        if (ex) v28 = v28 >> (0x1u & 31u); // 02860
        if (ex) v29 = v29 >> (0x1u & 31u); // 02864
        if (ex) { float4 t = tex(e_0_6a0).Load(int3(uint2(v27, v30), 0)); v33 = asuint(t.x); } // 0286c
        if (ex) { float4 t = tex(e_0_6a0).Load(int3(uint2(v31, v32), 0)); v35 = asuint(t.x); } // 02878
        if (ex) { float4 t = tex(e_0_6a0).Load(int3(uint2(v29, v28), 0)); v36 = asuint(t.x); } // 02884
        if (ex) { float4 t = tex(e_0_6a0).Load(int3(uint2(v27, v28), 0)); v37 = asuint(t.x); } // 02890
        if (ex) { float4 t = tex(e_0_6e0).Load(int3(uint2(v31, v32), 0)); v31 = asuint(t.x); } // 0289c
        if (ex) { float4 t = tex(e_0_6e0).Load(int3(uint2(v27, v30), 0)); v30 = asuint(t.x); } // 028a8
        if (ex) { float4 t = tex(e_0_6e0).Load(int3(uint2(v29, v28), 0)); v29 = asuint(t.x); } // 028b4
        if (ex) { float4 t = tex(e_0_6e0).Load(int3(uint2(v27, v28), 0)); v27 = asuint(t.x); } // 028c0
        if (ex) { float4 t = tex(e_0_6e0).Load(int3(uint2(v22, v21), 0)); v21 = asuint(t.x); } // 028cc
        if (ex) v28 = asuint(rcp_(abs(asfloat(v33)))); // 028dc
        if (ex) v22 = asuint(rcp_(abs(asfloat(v35)))); // 028e8
        if (ex) v35 = asuint(float(v31 & 0xffu)); // 028f4
        if (ex) v31 = bfe_u32(v31, 0xdu, 0x1u); // 028f8
        if (ex) v38 = bfe_u32(v27, 0xdu, 0x1u); // 02904
        if (ex) v27 = asuint(float(v27 & 0xffu)); // 0290c
        if (ex) v32 = asuint(rcp_(abs(asfloat(v36)))); // 02910
        if (ex) v28 = asuint(fmad(fneg(abs(asfloat(v34))), asfloat(v28), 1.0f)); // 02918
        if (ex) v36 = bfe_u32(v30, 0xdu, 0x1u); // 02920
        if (ex) v31 = asuint(float(v31 & 0xffu)); // 02928
        if (ex) v27 = asuint(mul_legacy(0.00392156886f, asfloat(v27))); // 0292c
        if (ex) v33 = asuint(rcp_(abs(asfloat(v37)))); // 02934
        if (ex) v22 = asuint(fmad(fneg(abs(asfloat(v34))), asfloat(v22), 1.0f)); // 0293c
        m8 = ex && (0.075f > abs(asfloat(v28))); // 02944
        if (ex) v28 = asuint(mul_legacy(0.00392156886f, asfloat(v35))); // 02950
        if (ex) v37 = bfe_u32(v29, 0xdu, 0x1u); // 02958
        if (ex) v36 = asuint(float(v36 & 0xffu)); // 02960
        m2 = ex && (0.075f > abs(asfloat(v22))); // 02964
        if (ex) v22 = asuint(float(v30 & 0xffu)); // 02970
        if (ex) v30 = asuint(fmad(fneg(abs(asfloat(v34))), asfloat(v32), 1.0f)); // 02974
        if (ex) v32 = m8 ? 0x3f800000u : 0x0u; // 0297c
        if (ex) v29 = asuint(float(v29 & 0xffu)); // 02984
        if (ex) v35 = m2 ? 0x3f800000u : 0x0u; // 02988
        if (ex) v22 = asuint(mul_legacy(0.00392156886f, asfloat(v22))); // 02990
        m2 = ex && (0.075f > abs(asfloat(v30))); // 02998
        if (ex) v30 = asuint(fmad(fneg(abs(asfloat(v34))), asfloat(v33), 1.0f)); // 029a4
        if (ex) v28 = asuint(mul_legacy(asfloat(v28), asfloat(v28))); // 029ac
        if (ex) v33 = asuint(fadd(asfloat(v32), asfloat(v35))); // 029b0
        if (ex) v31 = asuint(fadd(asfloat(v36), asfloat(v31))); // 029b4
        if (ex) v34 = m2 ? 0x3f800000u : 0x0u; // 029b8
        m2 = ex && (0.075f > abs(asfloat(v30))); // 029c0
        if (ex) v36 = asuint(float(v37 & 0xffu)); // 029cc
        if (ex) v29 = asuint(mul_legacy(0.00392156886f, asfloat(v29))); // 029d0
        if (ex) v28 = asuint(mul_legacy(asfloat(v28), asfloat(v35))); // 029d8
        if (ex) v22 = asuint(mul_legacy(asfloat(v22), asfloat(v22))); // 029dc
        if (ex) v30 = m2 ? 0x3f800000u : 0x0u; // 029e0
        if (ex) v33 = asuint(fadd(asfloat(v33), asfloat(v34))); // 029e8
        if (ex) v35 = v21 >> (0xdu & 31u); // 029f0
        if (ex) v37 = asuint(float(v38 & 0xffu)); // 029f4
        if (ex) v31 = asuint(fadd(asfloat(v31), asfloat(v36))); // 029f8
        if (ex) v21 = asuint(float(v21 & 0xffu)); // 029fc
        if (ex) v28 = asuint(fmad(asfloat(v22), asfloat(v32), asfloat(v28))); // 02a00
        if (ex) v22 = asuint(fadd(asfloat(v33), asfloat(v30))); // 02a04
        if (ex) v29 = asuint(mul_legacy(asfloat(v29), asfloat(v29))); // 02a08
        if (ex) v32 = 0x1u & v35; // 02a0c
        if (ex) v31 = asuint(fadd(asfloat(v31), asfloat(v37))); // 02a10
        if (ex) v21 = asuint(mul_legacy(0.00392156886f, asfloat(v21))); // 02a14
        if (ex) v27 = asuint(mul_legacy(asfloat(v27), asfloat(v27))); // 02a1c
        if (ex) v28 = asuint(fmad(asfloat(v29), asfloat(v34), asfloat(v28))); // 02a20
        if (ex) v33 = asuint(rcp_(asfloat(v22))); // 02a24
        vcc = ex && (0x1u == v32); // 02a28
        m2 = ex && (0.0f < asfloat(v31)); // 02a2c
        if (ex) v21 = asuint(mul_legacy(asfloat(v21), asfloat(v21))); // 02a34
        if (ex) v28 = asuint(fmad(asfloat(v27), asfloat(v30), asfloat(v28))); // 02a38
        vcc = vcc || m2; scc = vcc; // 02a3c
        m2 = ex && (0.0f == asfloat(v22)); // 02a40
        if (ex) v21 = vcc ? 0x0u : v21; // 02a48
        if (ex) v27 = asuint(mul_legacy(asfloat(v28), asfloat(v33))); // 02a50
        if (ex) v21 = m2 ? v21 : v27; // 02a54
        if (ex) v22 = asuint(saturate(fadd(asfloat(v21), asfloat(v26)))); // 02a5c
        if (ex) v26 = vcc ? v21 : v22; // 02a64
        j_02aa0 = j_02aa0 || (true); live = !(true); // 02a68
    }
    live = live || j_02a6c; // 02a6c
    if (live) {
        if (ex) v21 = v8; // 02a6c
        j_02ab0 = j_02ab0 || (true); live = !(true); // 02a70
    }
    live = live || j_02a74; // 02a74
    if (live) {
        if (ex) { float4 t = tex(e_0_6e0).Load(int3(uint2(v22, v21), 0)); v21 = asuint(t.x); } // 02a78
        if (ex) v21 = asuint(float(v21 & 0xffu)); // 02a88
        if (ex) v21 = asuint(mul_legacy(0.00392156886f, asfloat(v21))); // 02a8c
        if (ex) v26 = asuint(saturate(fmad(asfloat(v21), asfloat(v21), asfloat(v26)))); // 02a94
    }
    live = live || j_02aa0; // 02aa0
    if (live) {
        if (ex) v22 = asuint(mul_legacy(asfloat(v26), asfloat(v8))); // 02aa0
        if (ex) v21 = asuint(mul_legacy(asfloat(v26), asfloat(v8))); // 02aa4
        if (ex) v8 = v22; // 02aa8
    }
    live = live || j_02ab0; // 02ab0
    if (live) {
        vcc = ex && (0.0001f < asfloat(v8)); // 02ab0
        m2 = ex && (0.0001f < asfloat(v21)); // 02ab8
        m2 = vcc || m2; scc = m2; // 02ac4
        { bool t = m2; m26 = ex; ex = ex && t; scc = ex; } // 02ac8
        j_046b4 = j_046b4 || (!ex); live = !(!ex); // 02acc
    }
    if (live) {
        if (ex) v21 = v13 >> (0x3u & 31u); // 02ae0
        if (ex) v22 = 0x3u & v13; // 02ae4
        if (ex) v25 = asuint(saturate(fadd(fmul(asfloat(v25), -2.0f), 1.0f))); // 02ae8
        if (ex) v26 = asuint(mul_legacy(asfloat(v11), asfloat(v2))); // 02af0
        if (ex) v21 = 0x1u & v21; // 02af4
        vcc = ex && (0x1u == v22); // 02af8
        m2 = ex && (0.0f == asfloat(v25)); // 02afc
        if (ex) v22 = asuint(mul_legacy(asfloat(v10), asfloat(v2))); // 02b04
        { uint2 w = cbv_at(e_1_120, 96u); s16 = view_dword(w, 0u); s17 = view_dword(w, 1u); s18 = view_dword(w, 2u); s19 = view_dword(w, 3u); } // 02b0c
        { uint2 w = cbv_at(e_1_120, 296u); s20 = view_dword(w, 0u); } // 02b14
        { s12 = c_1_0_272_0; s13 = c_1_0_272_1; s14 = c_1_0_272_2; s15 = c_1_0_272_3; } // 02b1c
        m8 = ex && (0x1u == v21); // 02b28
        if (ex) v21 = asuint(mul_legacy(asfloat(v12), asfloat(v2))); // 02b30
        m10 = vcc || m8; scc = m10; // 02b34
        vcc = m10 && m2; scc = vcc; // 02b38
        if (ex) v16 = asuint(fmad(asfloat(s19), asfloat(v26), asfloat(v16))); // 02b40
        if (ex) v14 = asuint(fmad(asfloat(s19), asfloat(v21), asfloat(v14))); // 02b44
        if (ex) v15 = asuint(fmad(asfloat(s19), asfloat(v22), asfloat(v15))); // 02b48
        scc = s20 != 0x0u; // 02b4c
        m28 = scc ? ex : false; // 02b50
        { bool t = vcc; m10 = ex; ex = ex && t; scc = ex; } // 02b54
        j_02b78 = j_02b78 || (!ex); live = !(!ex); // 02b58
    }
    if (live) {
        { uint2 w = cbv_at(e_1_120, 184u); s15 = view_dword(w, 0u); } // 02b68
        if (ex) v21 = s15; // 02b74
    }
    live = live || j_02b78; // 02b78
    if (live) {
        ex = m10 && !ex; scc = ex; // 02b78
        j_02ba0 = j_02ba0 || (!ex); live = !(!ex); // 02b7c
    }
    if (live) {
        { uint2 w = cbv_at(e_1_120, 116u); s15 = view_dword(w, 0u); } // 02b8c
        if (ex) v21 = asuint(fmad(asfloat(s15), asfloat(v25), asfloat(s17))); // 02b98
    }
    live = live || j_02ba0; // 02ba0
    if (live) {
        ex = m10; // 02ba0
        if (ex) v26 = s16; // 02ba4
        if (ex) v27 = s18; // 02ba8
        { bool t = vcc; m10 = ex; ex = ex && t; scc = ex; } // 02bac
        j_02bd0 = j_02bd0 || (!ex); live = !(!ex); // 02bb0
    }
    if (live) {
        { uint2 w = cbv_at(e_1_120, 152u); s15 = view_dword(w, 0u); } // 02bc0
        if (ex) v27 = s15; // 02bcc
    }
    live = live || j_02bd0; // 02bd0
    if (live) {
        ex = m10 && !ex; scc = ex; // 02bd0
        j_02bf4 = j_02bf4 || (!ex); live = !(!ex); // 02bd4
    }
    if (live) {
        { uint2 w = cbv_at(e_1_120, 120u); s15 = view_dword(w, 0u); } // 02be4
        if (ex) v27 = asuint(fmad(asfloat(s15), asfloat(v25), asfloat(v27))); // 02bf0
    }
    live = live || j_02bf4; // 02bf4
    if (live) {
        ex = m10; // 02bf4
        { uint2 w = cbv_at(e_1_120, 240u); s16 = view_dword(w, 0u); s17 = view_dword(w, 1u); s18 = view_dword(w, 2u); s19 = view_dword(w, 3u); } // 02c04
        { bool t = vcc; m10 = ex; ex = ex && t; scc = ex; } // 02c0c
        j_02c1c = j_02c1c || (!ex); live = !(!ex); // 02c10
    }
    if (live) {
        if (ex) v22 = s18; // 02c18
    }
    live = live || j_02c1c; // 02c1c
    if (live) {
        ex = m10 && !ex; scc = ex; // 02c1c
        j_02c30 = j_02c30 || (!ex); live = !(!ex); // 02c20
    }
    if (live) {
        if (ex) v22 = asuint(fmad(asfloat(s17), asfloat(v25), asfloat(s16))); // 02c28
    }
    live = live || j_02c30; // 02c30
    if (live) {
        ex = m10; // 02c30
        { bool t = vcc; m10 = ex; ex = ex && t; scc = ex; } // 02c34
        j_02c5c = j_02c5c || (!ex); live = !(!ex); // 02c38
    }
    if (live) {
        { uint2 w = cbv_at(e_1_120, 180u); s15 = view_dword(w, 0u); } // 02c4c
        if (ex) v28 = s15; // 02c58
    }
    live = live || j_02c5c; // 02c5c
    if (live) {
        ex = m10 && !ex; scc = ex; // 02c5c
        j_02c88 = j_02c88 || (!ex); live = !(!ex); // 02c60
    }
    if (live) {
        { uint2 w = cbv_at(e_1_120, 112u); s15 = view_dword(w, 0u); } // 02c74
        if (ex) v28 = asuint(fmad(asfloat(s15), asfloat(v25), asfloat(v26))); // 02c80
    }
    live = live || j_02c88; // 02c88
    if (live) {
        ex = m10; // 02c88
        m10 = m2 != true; scc = m10; // 02c8c
        { bool t = m10; m10 = ex; ex = ex && t; scc = ex; } // 02c90
        j_02cf8 = j_02cf8 || (!ex); live = !(!ex); // 02c94
    }
    if (live) {
        { uint2 w = cbv_at(e_1_120, 256u); s16 = view_dword(w, 0u); s17 = view_dword(w, 1u); s18 = view_dword(w, 2u); s19 = view_dword(w, 3u); } // 02ca4
        { uint2 w = cbv_at(e_1_120, 272u); s15 = view_dword(w, 0u); } // 02cac
        if (ex) v26 = asuint(fsub(asfloat(s17), asfloat(s16))); // 02cb8
        if (ex) v29 = asuint(fsub(asfloat(v2), asfloat(s16))); // 02cc0
        if (ex) v30 = asuint(fsub(asfloat(s18), asfloat(v22))); // 02cc4
        if (ex) v31 = asuint(fsub(asfloat(s19), asfloat(v28))); // 02cc8
        if (ex) v32 = asuint(fsub(asfloat(s15), asfloat(v27))); // 02ccc
        if (ex) v26 = asuint(rcp_(asfloat(v26))); // 02cd0
        if (ex) v26 = asuint(saturate(mul_legacy(asfloat(v29), asfloat(v26)))); // 02cd4
        if (ex) v29 = asuint(mul_legacy(asfloat(v26), asfloat(v26))); // 02cdc
        if (ex) v26 = asuint(fadd(fmul(-2.0f, asfloat(v26)), 3.0f)); // 02ce0
        if (ex) v26 = asuint(mul_legacy(asfloat(v29), asfloat(v26))); // 02ce8
        if (ex) v27 = asuint(fmad(asfloat(v32), asfloat(v26), asfloat(v27))); // 02cec
        if (ex) v28 = asuint(fmad(asfloat(v31), asfloat(v26), asfloat(v28))); // 02cf0
        if (ex) v22 = asuint(fmad(asfloat(v26), asfloat(v30), asfloat(v22))); // 02cf4
    }
    live = live || j_02cf8; // 02cf8
    if (live) {
        ex = m10; // 02cf8
        if (ex) v26 = 0x3f666666u; // 02cfc
        m8 = m8 != true; scc = m8; // 02d04
        { bool t = m8; m16 = ex; ex = ex && t; scc = ex; } // 02d0c
        j_02d30 = j_02d30 || (!ex); live = !(!ex); // 02d10
    }
    if (live) {
        { uint2 w = cbv_at(e_1_120, 276u); s8 = view_dword(w, 0u); } // 02d20
        if (ex) v26 = s8; // 02d2c
    }
    live = live || j_02d30; // 02d30
    if (live) {
        ex = m16; // 02d30
        if (ex) v13 = v13 >> (0x6u & 31u); // 02d34
        if (ex) v13 = 0x1u & v13; // 02d38
        m8 = ex && (0x1u == v13); // 02d3c
        m8 = m8 || vcc; scc = m8; // 02d44
        { bool t = m8; m16 = ex; ex = ex && t; scc = ex; } // 02d48
        j_02d8c = j_02d8c || (!ex); live = !(!ex); // 02d4c
    }
    if (live) {
        if (ex) v13 = asuint(mul_legacy(asfloat(v18), asfloat(v12))); // 02d50
        s8 = 0x3ba3d70au; // 02d54
        if (ex) v29 = asuint(fmad(0.005f, asfloat(v24), asfloat(s8))); // 02d5c
        if (ex) v13 = asuint(fmad(asfloat(v20), asfloat(v11), asfloat(v13))); // 02d68
        if (ex) v13 = asuint(fmad(asfloat(v19), asfloat(v10), asfloat(v13))); // 02d6c
        if (ex) v13 = asuint(mul_legacy(asfloat(v13), asfloat(v13))); // 02d70
        if (ex) v13 = asuint(saturate(fmad(fneg(asfloat(v13)), asfloat(v13), 1.0f))); // 02d74
        if (ex) v13 = asuint(mul_legacy(asfloat(v13), asfloat(v29))); // 02d7c
        if (ex) v16 = asuint(fmad(asfloat(v13), asfloat(v20), asfloat(v16))); // 02d80
        if (ex) v14 = asuint(fmad(asfloat(v13), asfloat(v18), asfloat(v14))); // 02d84
        if (ex) v15 = asuint(fmad(asfloat(v13), asfloat(v19), asfloat(v15))); // 02d88
    }
    live = live || j_02d8c; // 02d8c
    if (live) {
        ex = m16 && !ex; scc = ex; // 02d8c
        j_02df4 = j_02df4 || (!ex); live = !(!ex); // 02d90
    }
    if (live) {
        if (ex) v13 = 0xc20u & v17; // 02d94
        m10 = ex && (0x5u != v23); // 02d9c
        m8 = ex && (0x0u == v13); // 02da4
        m0 = m0 && m8; scc = m0; // 02dac
        m0 = m0 && m10; scc = m0; // 02db0
        { bool t = m0; m0 = ex; ex = ex && t; scc = ex; } // 02db4
        if (ex) v13 = asuint(mul_legacy(asfloat(v18), asfloat(v12))); // 02db8
        s8 = 0x3ba3d70au; // 02dbc
        if (ex) v17 = asuint(fmad(0.005f, asfloat(v24), asfloat(s8))); // 02dc4
        if (ex) v13 = asuint(fmad(asfloat(v20), asfloat(v11), asfloat(v13))); // 02dd0
        if (ex) v13 = asuint(fmad(asfloat(v19), asfloat(v10), asfloat(v13))); // 02dd4
        if (ex) v13 = asuint(mul_legacy(asfloat(v13), asfloat(v13))); // 02dd8
        if (ex) v13 = asuint(saturate(fmad(fneg(asfloat(v13)), asfloat(v13), 1.0f))); // 02ddc
        if (ex) v13 = asuint(mul_legacy(asfloat(v13), asfloat(v17))); // 02de4
        if (ex) v16 = asuint(fmad(asfloat(v13), asfloat(v20), asfloat(v16))); // 02de8
        if (ex) v14 = asuint(fmad(asfloat(v13), asfloat(v18), asfloat(v14))); // 02dec
        if (ex) v15 = asuint(fmad(asfloat(v13), asfloat(v19), asfloat(v15))); // 02df0
    }
    live = live || j_02df4; // 02df4
    if (live) {
        ex = m16; // 02df4
        if (ex) v13 = 0x3ecccccdu; // 02e00
        if (ex) v13 = vcc ? v13 : 0x40200000u; // 02e08
        if (ex) v13 = asuint(vmax(asfloat(v2), asfloat(v13))); // 02e10
        if (ex) v17 = asuint(mul_legacy(asfloat(v13), asfloat(v28))); // 02e14
        if (ex) v13 = asuint(sqrt_(asfloat(v27))); // 02e18
        { uint2 w = cbv_at(e_1_120, 252u); s8 = view_dword(w, 0u); } // 02e20
        { bool t = m2; m2 = ex; ex = ex && t; scc = ex; } // 02e28
        j_02e4c = j_02e4c || (!ex); live = !(!ex); // 02e2c
    }
    if (live) {
        if (ex) v18 = 0x3e4ccccdu; // 02e30
        if (ex) v18 = vcc ? v18 : 0x41000000u; // 02e38
        if (ex) v19 = asuint(vmin(asfloat(v18), asfloat(v17))); // 02e40
        if (ex) v18 = s8; // 02e48
    }
    live = live || j_02e4c; // 02e4c
    if (live) {
        ex = m2 && !ex; scc = ex; // 02e4c
        j_02e90 = j_02e90 || (!ex); live = !(!ex); // 02e50
    }
    if (live) {
        if (ex) v18 = asuint(fmad(0.65f, asfloat(v25), 1.0f)); // 02e54
        s0 = s8 & 0xffffffefu; scc = s0 != 0u; // 02e64
        if (ex) v19 = s0; // 02e6c
        m0 = ex && (asfloat(v25) > asfloat(v24)); // 02e70
        if (ex) v20 = asuint(fmad(asfloat(v17), asfloat(v18), -8.0f)); // 02e78
        if (ex) v18 = m0 ? v19 : s8; // 02e80
        if (ex) v19 = asuint(fmad(asfloat(v20), asfloat(v25), 8.0f)); // 02e88
    }
    live = live || j_02e90; // 02e90
    if (live) {
        ex = m2; // 02e90
        if (ex) v20 = asuint(mul_legacy(asfloat(s13), asfloat(v12))); // 02e94
        if (ex) v12 = asuint(mul_legacy(asfloat(s12), asfloat(v19))); // 02e98
        if (ex) v17 = asuint(mul_legacy(asfloat(s13), asfloat(v19))); // 02e9c
        if (ex) v19 = asuint(mul_legacy(asfloat(s14), asfloat(v19))); // 02ea0
        m8 = vcc != true; scc = m8; // 02ea8
        if (ex) v20 = asuint(fmad(asfloat(s12), asfloat(v11), asfloat(v20))); // 02eac
        if (ex) v11 = 0xfffffffdu + v23; // 02eb0
        if (ex) v20 = asuint(fmad(asfloat(s14), asfloat(v10), asfloat(v20))); // 02eb4
        m0 = ex && (0x1u < v11); // 02eb8
        if (ex) v11 = 0x3c4ccccdu; // 02ec0
        m2 = ex && (-0.0f > asfloat(v20)); // 02ec8
        m0 = m0 && m8; scc = m0; // 02ed4
        if (ex) v10 = m2 ? 0x3f800000u : 0x0u; // 02ed8
        { bool t = m0; m8 = ex; ex = ex && t; scc = ex; } // 02ee0
        j_02f04 = j_02f04 || (!ex); live = !(!ex); // 02ee4
    }
    if (live) {
        { uint2 w = cbv_at(e_1_120, 156u); s0 = view_dword(w, 0u); } // 02ef4
        if (ex) v11 = s0; // 02f00
    }
    live = live || j_02f04; // 02f04
    if (live) {
        ex = m8; // 02f04
        if (ex) v20 = 0x3f933333u; // 02f18
        if (ex) v25 = asuint(fsub(asfloat(v16), asfloat(v12))); // 02f20
        if (ex) v17 = asuint(fsub(asfloat(v14), asfloat(v17))); // 02f24
        if (ex) v29 = m28 ? 0x40000000u : 0x3f800000u; // 02f28
        if (ex) v19 = asuint(fsub(asfloat(v15), asfloat(v19))); // 02f30
        if (ex) v12 = vcc ? v20 : 0x3fa00000u; // 02f34
        if (ex) v23 = 0x40c00000u; // 02f3c
        if (ex) v28 = v18 >> (0x2u & 31u); // 02f44
        if (ex) v30 = v18 >> (0x9u & 31u); // 02f48
        if (ex) v23 = vcc ? v23 : 0x42000000u; // 02f4c
        if (ex) v30 = 0x1u & v30; // 02f54
        if (ex) v23 = asuint(rcp_(asfloat(v23))); // 02f58
        { uint2 w = cbv_at(e_1_100, 360u); s30 = view_dword(w, 0u); s31 = view_dword(w, 1u); } // 02f60
        { uint2 w = cbv_at(e_1_120, 496u); s8 = view_dword(w, 0u); s9 = view_dword(w, 1u); s10 = view_dword(w, 2u); s11 = view_dword(w, 3u); s12 = view_dword(w, 4u); s13 = view_dword(w, 5u); s14 = view_dword(w, 6u); s15 = view_dword(w, 7u); s16 = view_dword(w, 8u); s17 = view_dword(w, 9u); s18 = view_dword(w, 10u); s19 = view_dword(w, 11u); s20 = view_dword(w, 12u); s21 = view_dword(w, 13u); s22 = view_dword(w, 14u); s23 = view_dword(w, 15u); } // 02f68
        { uint2 w = cbv_at(e_1_100, 376u); s28 = view_dword(w, 0u); s29 = view_dword(w, 1u); } // 02f70
        if (ex) v33 = asuint(mul_legacy(asfloat(s31), asfloat(v16))); // 02f7c
        if (ex) v20 = asuint(mul_legacy(asfloat(s11), asfloat(v25))); // 02f80
        if (ex) v27 = asuint(mul_legacy(asfloat(s9), asfloat(v25))); // 02f84
        if (ex) v31 = asuint(mul_legacy(asfloat(s8), asfloat(v25))); // 02f88
        { uint2 w = cbv_at(e_1_100, 392u); s8 = view_dword(w, 0u); s9 = view_dword(w, 1u); } // 02f8c
        { uint2 w = cbv_at(e_1_100, 408u); s0 = view_dword(w, 0u); s1 = view_dword(w, 1u); } // 02f94
        if (ex) v20 = asuint(fmad(asfloat(s15), asfloat(v17), asfloat(v20))); // 02f9c
        if (ex) v27 = asuint(fmad(asfloat(s13), asfloat(v17), asfloat(v27))); // 02fa0
        if (ex) v31 = asuint(fmad(asfloat(s12), asfloat(v17), asfloat(v31))); // 02fa4
        if (ex) v35 = asuint(mul_legacy(asfloat(s10), asfloat(v25))); // 02fa8
        if (ex) v33 = asuint(fmad(asfloat(s29), asfloat(v14), asfloat(v33))); // 02fac
        if (ex) v20 = asuint(fmad(asfloat(s19), asfloat(v19), asfloat(v20))); // 02fb0
        if (ex) v27 = asuint(fmad(asfloat(s17), asfloat(v19), asfloat(v27))); // 02fb4
        if (ex) v31 = asuint(fmad(asfloat(s16), asfloat(v19), asfloat(v31))); // 02fb8
        if (ex) v16 = asuint(mul_legacy(asfloat(s30), asfloat(v16))); // 02fbc
        if (ex) v35 = asuint(fmad(asfloat(s14), asfloat(v17), asfloat(v35))); // 02fc0
        if (ex) v20 = asuint(fadd(asfloat(s23), asfloat(v20))); // 02fc4
        if (ex) v27 = asuint(fsub(fneg(asfloat(s21)), asfloat(v27))); // 02fc8
        if (ex) v31 = asuint(fadd(asfloat(s20), asfloat(v31))); // 02fd0
        if (ex) v16 = asuint(fmad(asfloat(s28), asfloat(v14), asfloat(v16))); // 02fd4
        if (ex) v35 = asuint(fmad(asfloat(s18), asfloat(v19), asfloat(v35))); // 02fd8
        if (ex) v32 = asuint(rcp_(asfloat(v20))); // 02fdc
        if (ex) v34 = asuint(fmul(fadd(asfloat(v27), asfloat(v20)), 0.5f)); // 02fe0
        if (ex) v20 = asuint(fmul(fadd(asfloat(v31), asfloat(v20)), 0.5f)); // 02fe8
        if (ex) v33 = asuint(fmad(asfloat(s9), asfloat(v15), asfloat(v33))); // 02ff4
        if (ex) v16 = asuint(fmad(asfloat(s8), asfloat(v15), asfloat(v16))); // 02ff8
        if (ex) v15 = asuint(fadd(asfloat(s22), asfloat(v35))); // 02ffc
        if (ex) v17 = asuint(fadd(asfloat(s1), asfloat(v33))); // 03000
        if (ex) v33 = asuint(fadd(asfloat(s0), asfloat(v16))); // 03004
        if (ex) v25 = asuint(fmad(asfloat(v34), asfloat(v32), fneg(asfloat(v9)))); // 03008
        if (ex) v14 = asuint(fmad(asfloat(v20), asfloat(v32), fneg(asfloat(v7)))); // 03010
        if (ex) v16 = 0xffffffffu; // 03018
        if (ex) v19 = asuint(rcp_(asfloat(v17))); // 0301c
        if (ex) v17 = 0x1u & v28; // 03020
        if (ex) v25 = asuint(mul_legacy(asfloat(v25), asfloat(v23))); // 03024
        if (ex) v27 = asuint(mul_legacy(asfloat(v14), asfloat(v23))); // 03028
        if (ex) v28 = asuint(mul_legacy(asfloat(v15), asfloat(v32))); // 0302c
        if (ex) v20 = asuint(mul_legacy(asfloat(v20), asfloat(v32))); // 03030
        vcc = ex && (0x1u == v17); // 03034
        if (ex) v14 = asuint(mul_legacy(asfloat(s65), asfloat(v25))); // 03038
        if (ex) v31 = asuint(mul_legacy(asfloat(s64), asfloat(v27))); // 0303c
        m0 = ex; // 03040
        if (ex) v17 = asuint(fmad(asfloat(v19), fneg(asfloat(v33)), asfloat(v28))); // 03044
        if (ex) v15 = vcc ? v22 : v21; // 0304c
        if (ex) v14 = asuint(mul_legacy(asfloat(v14), asfloat(v14))); // 03050
        if (ex) v22 = asuint(mul_legacy(asfloat(v17), asfloat(v23))); // 03054
        if (ex) v17 = vcc ? v26 : v13; // 03058
        if (ex) v14 = asuint(fmad(asfloat(v31), asfloat(v31), asfloat(v14))); // 0305c
        if (ex) v26 = asuint(mul_legacy(asfloat(v33), asfloat(v19))); // 03060
        if (ex) v31 = asuint(mul_legacy(asfloat(v27), asfloat(v29))); // 03064
        if (ex) v33 = asuint(mul_legacy(asfloat(v25), asfloat(v29))); // 03068
        if (ex) v29 = asuint(mul_legacy(asfloat(v22), asfloat(v29))); // 0306c
        if (ex) v14 = asuint(rsq_(asfloat(v14))); // 03070
        if (ex) v19 = asuint(mul_legacy(asfloat(v34), asfloat(v32))); // 03074
        if (ex) v7 = asuint(fmad(asfloat(v31), asfloat(v14), asfloat(v7))); // 03078
        if (ex) v9 = asuint(fmad(asfloat(v33), asfloat(v14), asfloat(v9))); // 0307c
        if (ex) v26 = asuint(fmad(asfloat(v29), asfloat(v14), asfloat(v26))); // 03080
        if (ex) v14 = 0x3f800000u; // 03084
        ex = ex && (0x1u == v30); // 03088
        if (ex) v14 = asuint(fsub(asfloat(v28), asfloat(v26))); // 0308c
        if (ex) v16 = asuint(fsub(asfloat(v26), asfloat(v14))); // 03090
        if (ex) v14 = asuint(vmax(abs(asfloat(v14)), asfloat(v16))); // 03094
        if (ex) v16 = 0x0u; // 0309c
        ex = m0; // 030a0
        if (ex) v29 = asuint(fmad(asfloat(v27), asfloat(v24), asfloat(v7))); // 030ac
        if (ex) v30 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v9))); // 030b4
        if (ex) v31 = 0x20u & v18; // 030bc
        if (ex) v28 = asuint(fmad(asfloat(v22), asfloat(v24), asfloat(v26))); // 030c0
        m28 = ex; // 030c8
        { uint2 w = cbv_at(e_0_880, 536u); s0 = view_dword(w, 0u); } // 030d0
        s1 = 0xc00000u; // 030d8
        s2 = 0x14000000u; // 030e0
        s3 = 0x0u; // 030e4
        s0 = s0 << (0x5u & 31u); scc = s0 != 0u; // 030ec
        heap0 = s0; // the heap view at that byte offset // 030f0
        s0 = 0x1b6u; // 030f8
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v29), asfloat(v30)), 0.0f); v29 = asuint(t.x); } // 03100
        vcc = ex && (0.0f > asfloat(v29)); // 03110
        if (ex) v30 = 0x7fffffffu & v29; // 03114
        if (ex) v29 = vcc ? v13 : v17; // 0311c
        ex = ex && (0x0u == v31); // 03120
        j_03c38 = j_03c38 || (!ex); live = !(!ex); // 03124
    }
    if (live) {
        m2 = ex; // 03128
        ex = ex && (0xffffffffu == v16); // 0312c
        j_03174 = j_03174 || (!ex); live = !(!ex); // 03130
    }
    if (live) {
        if (ex) v19 = asuint(fadd(asfloat(s55), 1.0f)); // 03134
        if (ex) v20 = vcc ? v15 : v21; // 0313c
        m16 = ex; // 03140
        if (ex) v31 = asuint(fsub(asfloat(v19), asfloat(v30))); // 03144
        if (ex) v32 = asuint(fsub(asfloat(v19), asfloat(v28))); // 03148
        if (ex) v19 = 0x3f800000u; // 0314c
        if (ex) v20 = asuint(mul_legacy(asfloat(v20), asfloat(v31))); // 03150
        ex = ex && (asfloat(v32) < asfloat(v20)); // 03154
        m0 = ex && (asfloat(v30) < asfloat(v28)); // 03158
        if (ex) v19 = m0 ? 0x0u : 0xbf800000u; // 03160
        if (ex) v19 = asuint(fmad(asfloat(v19), asfloat(v29), 1.0f)); // 03168
        ex = m16; // 03170
    }
    live = live || j_03174; // 03174
    if (live) {
        ex = m2 && !ex; scc = ex; // 03174
        if (ex) v28 = asuint(fmad(asfloat(v14), asfloat(v23), asfloat(v28))); // 03178
        if (ex) v19 = asuint(mul_legacy(asfloat(v14), asfloat(v23))); // 0317c
        if (ex) v20 = asuint(fsub(asfloat(v28), asfloat(v30))); // 03180
        if (ex) v28 = asuint(fsub(1.0f, asfloat(v29))); // 03184
        m0 = ex && (abs(asfloat(v20)) < asfloat(v19)); // 03188
        if (ex) v19 = m0 ? v28 : 0x3f800000u; // 03190
        ex = m2; // 03198
        if (ex) v20 = asuint(fadd(asfloat(v7), asfloat(v27))); // 0319c
        if (ex) v29 = asuint(mul_legacy(asfloat(v27), asfloat(v12))); // 031a0
        if (ex) v28 = asuint(fadd(asfloat(v9), asfloat(v25))); // 031a4
        if (ex) v30 = asuint(mul_legacy(asfloat(v25), asfloat(v12))); // 031a8
        s0 = 0x1b6u; // 031ac
        s1 = 0xc00000u; // 031b0
        if (ex) v7 = asuint(fmad(asfloat(v29), asfloat(v24), asfloat(v20))); // 031b8
        s2 = 0x14000000u; // 031c0
        if (ex) v9 = asuint(fmad(asfloat(v30), asfloat(v24), asfloat(v28))); // 031c4
        s3 = 0x0u; // 031cc
        if (ex) v27 = asuint(fadd(asfloat(v26), asfloat(v22))); // 031d0
        if (ex) v31 = asuint(mul_legacy(asfloat(v22), asfloat(v12))); // 031d4
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v7), asfloat(v9)), 0.0f); v25 = asuint(t.x); } // 031d8
        if (ex) v7 = asuint(mul_legacy(asfloat(v23), asfloat(v12))); // 031e4
        m2 = ex; // 031e8
        if (ex) v9 = asuint(fmad(asfloat(v31), asfloat(v24), asfloat(v27))); // 031ec
        m0 = ex && (0.0f > asfloat(v25)); // 031f8
        if (ex) v23 = 0x7fffffffu & v25; // 03200
        if (ex) v22 = m0 ? v13 : v17; // 03208
        ex = ex && (0xffffffffu == v16); // 03210
        j_0325c = j_0325c || (!ex); live = !(!ex); // 03214
    }
    if (live) {
        if (ex) v25 = asuint(fadd(asfloat(s55), 1.0f)); // 03218
        if (ex) v26 = m0 ? v15 : v21; // 03220
        m16 = ex; // 03228
        if (ex) v32 = asuint(fsub(asfloat(v25), asfloat(v23))); // 0322c
        if (ex) v25 = asuint(fsub(asfloat(v25), asfloat(v9))); // 03230
        if (ex) v26 = asuint(mul_legacy(asfloat(v26), asfloat(v32))); // 03234
        if (ex) v32 = 0x3f800000u; // 03238
        ex = ex && (asfloat(v25) < asfloat(v26)); // 0323c
        m0 = ex && (asfloat(v23) < asfloat(v9)); // 03240
        if (ex) v9 = m0 ? 0x0u : 0xbf800000u; // 03248
        if (ex) v32 = asuint(fmad(asfloat(v9), asfloat(v22), 1.0f)); // 03250
        ex = m16; // 03258
    }
    live = live || j_0325c; // 0325c
    if (live) {
        ex = m2 && !ex; scc = ex; // 0325c
        if (ex) v9 = asuint(fmad(asfloat(v14), asfloat(v7), asfloat(v9))); // 03260
        if (ex) v25 = asuint(mul_legacy(asfloat(v14), asfloat(v7))); // 03264
        if (ex) v22 = asuint(fsub(1.0f, asfloat(v22))); // 03268
        if (ex) v23 = asuint(fsub(asfloat(v9), asfloat(v23))); // 0326c
        m0 = ex && (abs(asfloat(v23)) < asfloat(v25)); // 03270
        if (ex) v32 = m0 ? v22 : 0x3f800000u; // 03278
        ex = m2; // 03280
        if (ex) v22 = asuint(fadd(asfloat(v28), asfloat(v30))); // 03284
        if (ex) v26 = asuint(mul_legacy(asfloat(v30), asfloat(v12))); // 03288
        if (ex) v9 = asuint(fadd(asfloat(v20), asfloat(v29))); // 0328c
        if (ex) v25 = asuint(mul_legacy(asfloat(v29), asfloat(v12))); // 03290
        s0 = 0x1b6u; // 03294
        s1 = 0xc00000u; // 03298
        if (ex) v23 = asuint(fmad(asfloat(v26), asfloat(v24), asfloat(v22))); // 032a0
        s2 = 0x14000000u; // 032a8
        if (ex) v20 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v9))); // 032ac
        s3 = 0x0u; // 032b4
        if (ex) v28 = asuint(mul_legacy(asfloat(v7), asfloat(v12))); // 032b8
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v20), asfloat(v23)), 0.0f); v29 = asuint(t.x); } // 032bc
        if (ex) v23 = asuint(fadd(asfloat(v27), asfloat(v31))); // 032c8
        if (ex) v27 = asuint(mul_legacy(asfloat(v31), asfloat(v12))); // 032cc
        if (ex) v20 = asuint(mul_legacy(asfloat(v32), asfloat(v19))); // 032d0
        m2 = ex; // 032d4
        if (ex) v19 = asuint(fmad(asfloat(v27), asfloat(v24), asfloat(v23))); // 032d8
        m0 = ex && (0.0f > asfloat(v29)); // 032e4
        if (ex) v30 = 0x7fffffffu & v29; // 032ec
        if (ex) v29 = m0 ? v13 : v17; // 032f4
        ex = ex && (0xffffffffu == v16); // 032fc
        j_03348 = j_03348 || (!ex); live = !(!ex); // 03300
    }
    if (live) {
        if (ex) v7 = asuint(fadd(asfloat(s55), 1.0f)); // 03304
        if (ex) v31 = m0 ? v15 : v21; // 0330c
        m16 = ex; // 03314
        if (ex) v32 = asuint(fsub(asfloat(v7), asfloat(v30))); // 03318
        if (ex) v33 = asuint(fsub(asfloat(v7), asfloat(v19))); // 0331c
        if (ex) v7 = 0x3f800000u; // 03320
        if (ex) v31 = asuint(mul_legacy(asfloat(v31), asfloat(v32))); // 03324
        ex = ex && (asfloat(v33) < asfloat(v31)); // 03328
        m0 = ex && (asfloat(v30) < asfloat(v19)); // 0332c
        if (ex) v7 = m0 ? 0x0u : 0xbf800000u; // 03334
        if (ex) v7 = asuint(fmad(asfloat(v7), asfloat(v29), 1.0f)); // 0333c
        ex = m16; // 03344
    }
    live = live || j_03348; // 03348
    if (live) {
        ex = m2 && !ex; scc = ex; // 03348
        if (ex) v19 = asuint(fmad(asfloat(v14), asfloat(v28), asfloat(v19))); // 0334c
        if (ex) v7 = asuint(mul_legacy(asfloat(v14), asfloat(v28))); // 03350
        if (ex) v29 = asuint(fsub(1.0f, asfloat(v29))); // 03354
        if (ex) v19 = asuint(fsub(asfloat(v19), asfloat(v30))); // 03358
        m0 = ex && (abs(asfloat(v19)) < asfloat(v7)); // 0335c
        if (ex) v7 = m0 ? v29 : 0x3f800000u; // 03364
        ex = m2; // 0336c
        if (ex) v29 = asuint(fadd(asfloat(v9), asfloat(v25))); // 03370
        if (ex) v30 = asuint(fadd(asfloat(v22), asfloat(v26))); // 03374
        if (ex) v25 = asuint(mul_legacy(asfloat(v25), asfloat(v12))); // 03378
        if (ex) v26 = asuint(mul_legacy(asfloat(v26), asfloat(v12))); // 0337c
        s0 = 0x1b6u; // 03380
        s1 = 0xc00000u; // 03384
        s2 = 0x14000000u; // 0338c
        if (ex) v9 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v29))); // 03390
        if (ex) v19 = asuint(fmad(asfloat(v26), asfloat(v24), asfloat(v30))); // 03398
        s3 = 0x0u; // 033a0
        if (ex) v7 = asuint(mul_legacy(asfloat(v20), asfloat(v7))); // 033a4
        if (ex) v20 = asuint(mul_legacy(asfloat(v28), asfloat(v12))); // 033a8
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v9), asfloat(v19)), 0.0f); v31 = asuint(t.x); } // 033ac
        if (ex) v9 = asuint(fadd(asfloat(v23), asfloat(v27))); // 033b8
        if (ex) v19 = asuint(mul_legacy(asfloat(v27), asfloat(v12))); // 033bc
        m2 = ex; // 033c0
        if (ex) v22 = asuint(fmad(asfloat(v19), asfloat(v24), asfloat(v9))); // 033c4
        m0 = ex && (0.0f > asfloat(v31)); // 033d0
        if (ex) v28 = 0x7fffffffu & v31; // 033d8
        if (ex) v23 = m0 ? v13 : v17; // 033e0
        ex = ex && (0xffffffffu == v16); // 033e8
        j_03434 = j_03434 || (!ex); live = !(!ex); // 033ec
    }
    if (live) {
        if (ex) v27 = asuint(fadd(asfloat(s55), 1.0f)); // 033f0
        if (ex) v31 = m0 ? v15 : v21; // 033f8
        m16 = ex; // 03400
        if (ex) v32 = asuint(fsub(asfloat(v27), asfloat(v28))); // 03404
        if (ex) v33 = asuint(fsub(asfloat(v27), asfloat(v22))); // 03408
        if (ex) v27 = 0x3f800000u; // 0340c
        if (ex) v31 = asuint(mul_legacy(asfloat(v31), asfloat(v32))); // 03410
        ex = ex && (asfloat(v33) < asfloat(v31)); // 03414
        m0 = ex && (asfloat(v28) < asfloat(v22)); // 03418
        if (ex) v22 = m0 ? 0x0u : 0xbf800000u; // 03420
        if (ex) v27 = asuint(fmad(asfloat(v22), asfloat(v23), 1.0f)); // 03428
        ex = m16; // 03430
    }
    live = live || j_03434; // 03434
    if (live) {
        ex = m2 && !ex; scc = ex; // 03434
        if (ex) v22 = asuint(fmad(asfloat(v14), asfloat(v20), asfloat(v22))); // 03438
        if (ex) v27 = asuint(mul_legacy(asfloat(v14), asfloat(v20))); // 0343c
        if (ex) v23 = asuint(fsub(1.0f, asfloat(v23))); // 03440
        if (ex) v22 = asuint(fsub(asfloat(v22), asfloat(v28))); // 03444
        m0 = ex && (abs(asfloat(v22)) < asfloat(v27)); // 03448
        if (ex) v27 = m0 ? v23 : 0x3f800000u; // 03450
        ex = m2; // 03458
        if (ex) v22 = asuint(fadd(asfloat(v29), asfloat(v25))); // 0345c
        if (ex) v23 = asuint(fadd(asfloat(v30), asfloat(v26))); // 03460
        if (ex) v25 = asuint(mul_legacy(asfloat(v25), asfloat(v12))); // 03464
        if (ex) v26 = asuint(mul_legacy(asfloat(v26), asfloat(v12))); // 03468
        s0 = 0x1b6u; // 0346c
        s1 = 0xc00000u; // 03470
        s2 = 0x14000000u; // 03478
        if (ex) v28 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v22))); // 0347c
        if (ex) v29 = asuint(fmad(asfloat(v26), asfloat(v24), asfloat(v23))); // 03484
        s3 = 0x0u; // 0348c
        if (ex) v18 = 0x10u & v18; // 03490
        if (ex) v9 = asuint(fadd(asfloat(v9), asfloat(v19))); // 03494
        if (ex) v7 = asuint(mul_legacy(asfloat(v7), asfloat(v27))); // 03498
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v28), asfloat(v29)), 0.0f); v29 = asuint(t.x); } // 0349c
        m0 = ex && (0x0u == v18); // 034a8
        if (ex) v18 = asuint(mul_legacy(asfloat(v19), asfloat(v12))); // 034b0
        if (ex) v19 = asuint(mul_legacy(asfloat(v20), asfloat(v12))); // 034b4
        m2 = ex && (0.0f > asfloat(v29)); // 034bc
        if (ex) v29 = 0x7fffffffu & v29; // 034c4
        m16 = m0 || m2; scc = m16; // 034cc
        if (ex) v28 = m16 ? 0x3f800000u : 0x0u; // 034d0
        m16 = ex; // 034d8
        if (ex) v30 = asuint(mul_legacy(asfloat(v28), asfloat(v17))); // 034dc
        if (ex) v28 = asuint(fmad(asfloat(v18), asfloat(v24), asfloat(v9))); // 034e0
        if (ex) v20 = m2 ? v13 : v30; // 034e8
        ex = ex && (0xffffffffu == v16); // 034f0
        j_0353c = j_0353c || (!ex); live = !(!ex); // 034f4
    }
    if (live) {
        if (ex) v27 = asuint(fadd(asfloat(s55), 1.0f)); // 034f8
        if (ex) v30 = m2 ? v15 : v21; // 03500
        m18 = ex; // 03508
        if (ex) v31 = asuint(fsub(asfloat(v27), asfloat(v29))); // 0350c
        if (ex) v32 = asuint(fsub(asfloat(v27), asfloat(v28))); // 03510
        if (ex) v27 = 0x3f800000u; // 03514
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 03518
        ex = ex && (asfloat(v32) < asfloat(v30)); // 0351c
        m2 = ex && (asfloat(v29) < asfloat(v28)); // 03520
        if (ex) v27 = m2 ? 0x0u : 0xbf800000u; // 03528
        if (ex) v27 = asuint(fmad(asfloat(v20), asfloat(v27), 1.0f)); // 03530
        ex = m18; // 03538
    }
    live = live || j_0353c; // 0353c
    if (live) {
        ex = m16 && !ex; scc = ex; // 0353c
        if (ex) v28 = asuint(fmad(asfloat(v14), asfloat(v19), asfloat(v28))); // 03540
        if (ex) v27 = asuint(mul_legacy(asfloat(v14), asfloat(v19))); // 03544
        if (ex) v20 = asuint(fsub(1.0f, asfloat(v20))); // 03548
        if (ex) v28 = asuint(fsub(asfloat(v28), asfloat(v29))); // 0354c
        m2 = ex && (abs(asfloat(v28)) < asfloat(v27)); // 03550
        if (ex) v27 = m2 ? v20 : 0x3f800000u; // 03558
        ex = m16; // 03560
        if (ex) v20 = asuint(fadd(asfloat(v22), asfloat(v25))); // 03564
        if (ex) v22 = asuint(fadd(asfloat(v23), asfloat(v26))); // 03568
        if (ex) v23 = asuint(mul_legacy(asfloat(v25), asfloat(v12))); // 0356c
        if (ex) v25 = asuint(mul_legacy(asfloat(v26), asfloat(v12))); // 03570
        s16 = 0x1b6u; // 03574
        s17 = 0xc00000u; // 03578
        s18 = 0x14000000u; // 03580
        if (ex) v26 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v20))); // 03584
        if (ex) v28 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v22))); // 0358c
        s19 = 0x0u; // 03594
        if (ex) v9 = asuint(fadd(asfloat(v9), asfloat(v18))); // 03598
        if (ex) v18 = asuint(mul_legacy(asfloat(v18), asfloat(v12))); // 0359c
        if (ex) v7 = asuint(mul_legacy(asfloat(v7), asfloat(v27))); // 035a0
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v26), asfloat(v28)), 0.0f); v26 = asuint(t.x); } // 035a4
        if (ex) v19 = asuint(mul_legacy(asfloat(v19), asfloat(v12))); // 035b0
        if (ex) v27 = asuint(fmad(asfloat(v18), asfloat(v24), asfloat(v9))); // 035b4
        m2 = ex && (0.0f > asfloat(v26)); // 035c0
        if (ex) v29 = 0x7fffffffu & v26; // 035c8
        m16 = m0 || m2; scc = m16; // 035d0
        if (ex) v28 = m16 ? 0x3f800000u : 0x0u; // 035d4
        m16 = ex; // 035dc
        if (ex) v28 = asuint(mul_legacy(asfloat(v28), asfloat(v17))); // 035e0
        if (ex) v28 = m2 ? v13 : v28; // 035e4
        ex = ex && (0xffffffffu == v16); // 035ec
        j_03638 = j_03638 || (!ex); live = !(!ex); // 035f0
    }
    if (live) {
        if (ex) v26 = asuint(fadd(asfloat(s55), 1.0f)); // 035f4
        if (ex) v30 = m2 ? v15 : v21; // 035fc
        m18 = ex; // 03604
        if (ex) v31 = asuint(fsub(asfloat(v26), asfloat(v29))); // 03608
        if (ex) v32 = asuint(fsub(asfloat(v26), asfloat(v27))); // 0360c
        if (ex) v26 = 0x3f800000u; // 03610
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 03614
        ex = ex && (asfloat(v32) < asfloat(v30)); // 03618
        m2 = ex && (asfloat(v29) < asfloat(v27)); // 0361c
        if (ex) v26 = m2 ? 0x0u : 0xbf800000u; // 03624
        if (ex) v26 = asuint(fmad(asfloat(v28), asfloat(v26), 1.0f)); // 0362c
        ex = m18; // 03634
    }
    live = live || j_03638; // 03638
    if (live) {
        ex = m16 && !ex; scc = ex; // 03638
        if (ex) v27 = asuint(fmad(asfloat(v14), asfloat(v19), asfloat(v27))); // 0363c
        if (ex) v26 = asuint(mul_legacy(asfloat(v14), asfloat(v19))); // 03640
        if (ex) v28 = asuint(fsub(1.0f, asfloat(v28))); // 03644
        if (ex) v27 = asuint(fsub(asfloat(v27), asfloat(v29))); // 03648
        m2 = ex && (abs(asfloat(v27)) < asfloat(v26)); // 0364c
        if (ex) v26 = m2 ? v28 : 0x3f800000u; // 03654
        ex = m16; // 0365c
        if (ex) v20 = asuint(fadd(asfloat(v20), asfloat(v23))); // 03660
        if (ex) v22 = asuint(fadd(asfloat(v22), asfloat(v25))); // 03664
        if (ex) v23 = asuint(mul_legacy(asfloat(v23), asfloat(v12))); // 03668
        if (ex) v25 = asuint(mul_legacy(asfloat(v25), asfloat(v12))); // 0366c
        s16 = 0x1b6u; // 03670
        s17 = 0xc00000u; // 03674
        s18 = 0x14000000u; // 0367c
        if (ex) v27 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v20))); // 03680
        if (ex) v28 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v22))); // 03688
        s19 = 0x0u; // 03690
        if (ex) v9 = asuint(fadd(asfloat(v9), asfloat(v18))); // 03694
        if (ex) v18 = asuint(mul_legacy(asfloat(v18), asfloat(v12))); // 03698
        if (ex) v7 = asuint(mul_legacy(asfloat(v7), asfloat(v26))); // 0369c
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v27), asfloat(v28)), 0.0f); v28 = asuint(t.x); } // 036a0
        if (ex) v19 = asuint(mul_legacy(asfloat(v19), asfloat(v12))); // 036ac
        m2 = ex && (0.0f > asfloat(v28)); // 036b4
        if (ex) v29 = 0x7fffffffu & v28; // 036bc
        m16 = m0 || m2; scc = m16; // 036c4
        if (ex) v27 = m16 ? 0x3f800000u : 0x0u; // 036c8
        m16 = ex; // 036d0
        if (ex) v30 = asuint(mul_legacy(asfloat(v27), asfloat(v17))); // 036d4
        if (ex) v27 = asuint(fmad(asfloat(v18), asfloat(v24), asfloat(v9))); // 036d8
        if (ex) v28 = m2 ? v13 : v30; // 036e0
        ex = ex && (0xffffffffu == v16); // 036e8
        j_03734 = j_03734 || (!ex); live = !(!ex); // 036ec
    }
    if (live) {
        if (ex) v26 = asuint(fadd(asfloat(s55), 1.0f)); // 036f0
        if (ex) v30 = m2 ? v15 : v21; // 036f8
        m18 = ex; // 03700
        if (ex) v31 = asuint(fsub(asfloat(v26), asfloat(v29))); // 03704
        if (ex) v32 = asuint(fsub(asfloat(v26), asfloat(v27))); // 03708
        if (ex) v26 = 0x3f800000u; // 0370c
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 03710
        ex = ex && (asfloat(v32) < asfloat(v30)); // 03714
        m2 = ex && (asfloat(v29) < asfloat(v27)); // 03718
        if (ex) v26 = m2 ? 0x0u : 0xbf800000u; // 03720
        if (ex) v26 = asuint(fmad(asfloat(v28), asfloat(v26), 1.0f)); // 03728
        ex = m18; // 03730
    }
    live = live || j_03734; // 03734
    if (live) {
        ex = m16 && !ex; scc = ex; // 03734
        if (ex) v27 = asuint(fmad(asfloat(v14), asfloat(v19), asfloat(v27))); // 03738
        if (ex) v26 = asuint(mul_legacy(asfloat(v14), asfloat(v19))); // 0373c
        if (ex) v28 = asuint(fsub(1.0f, asfloat(v28))); // 03740
        if (ex) v27 = asuint(fsub(asfloat(v27), asfloat(v29))); // 03744
        m2 = ex && (abs(asfloat(v27)) < asfloat(v26)); // 03748
        if (ex) v26 = m2 ? v28 : 0x3f800000u; // 03750
        ex = m16; // 03758
        if (ex) v20 = asuint(fadd(asfloat(v20), asfloat(v23))); // 0375c
        if (ex) v22 = asuint(fadd(asfloat(v22), asfloat(v25))); // 03760
        if (ex) v23 = asuint(mul_legacy(asfloat(v23), asfloat(v12))); // 03764
        if (ex) v25 = asuint(mul_legacy(asfloat(v25), asfloat(v12))); // 03768
        s16 = 0x1b6u; // 0376c
        s17 = 0xc00000u; // 03770
        s18 = 0x14000000u; // 03778
        if (ex) v27 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v20))); // 0377c
        if (ex) v28 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v22))); // 03784
        s19 = 0x0u; // 0378c
        if (ex) v9 = asuint(fadd(asfloat(v9), asfloat(v18))); // 03790
        if (ex) v18 = asuint(mul_legacy(asfloat(v18), asfloat(v12))); // 03794
        if (ex) v7 = asuint(mul_legacy(asfloat(v7), asfloat(v26))); // 03798
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v27), asfloat(v28)), 0.0f); v28 = asuint(t.x); } // 0379c
        if (ex) v19 = asuint(mul_legacy(asfloat(v19), asfloat(v12))); // 037a8
        m2 = ex && (0.0f > asfloat(v28)); // 037b0
        if (ex) v29 = 0x7fffffffu & v28; // 037b8
        m16 = m0 || m2; scc = m16; // 037c0
        if (ex) v27 = m16 ? 0x3f800000u : 0x0u; // 037c4
        m16 = ex; // 037cc
        if (ex) v30 = asuint(mul_legacy(asfloat(v27), asfloat(v17))); // 037d0
        if (ex) v27 = asuint(fmad(asfloat(v18), asfloat(v24), asfloat(v9))); // 037d4
        if (ex) v28 = m2 ? v13 : v30; // 037dc
        ex = ex && (0xffffffffu == v16); // 037e4
        j_03830 = j_03830 || (!ex); live = !(!ex); // 037e8
    }
    if (live) {
        if (ex) v26 = asuint(fadd(asfloat(s55), 1.0f)); // 037ec
        if (ex) v30 = m2 ? v15 : v21; // 037f4
        m18 = ex; // 037fc
        if (ex) v31 = asuint(fsub(asfloat(v26), asfloat(v29))); // 03800
        if (ex) v32 = asuint(fsub(asfloat(v26), asfloat(v27))); // 03804
        if (ex) v26 = 0x3f800000u; // 03808
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 0380c
        ex = ex && (asfloat(v32) < asfloat(v30)); // 03810
        m2 = ex && (asfloat(v29) < asfloat(v27)); // 03814
        if (ex) v26 = m2 ? 0x0u : 0xbf800000u; // 0381c
        if (ex) v26 = asuint(fmad(asfloat(v28), asfloat(v26), 1.0f)); // 03824
        ex = m18; // 0382c
    }
    live = live || j_03830; // 03830
    if (live) {
        ex = m16 && !ex; scc = ex; // 03830
        if (ex) v27 = asuint(fmad(asfloat(v14), asfloat(v19), asfloat(v27))); // 03834
        if (ex) v26 = asuint(mul_legacy(asfloat(v14), asfloat(v19))); // 03838
        if (ex) v28 = asuint(fsub(1.0f, asfloat(v28))); // 0383c
        if (ex) v27 = asuint(fsub(asfloat(v27), asfloat(v29))); // 03840
        m2 = ex && (abs(asfloat(v27)) < asfloat(v26)); // 03844
        if (ex) v26 = m2 ? v28 : 0x3f800000u; // 0384c
        ex = m16; // 03854
        if (ex) v20 = asuint(fadd(asfloat(v20), asfloat(v23))); // 03858
        if (ex) v22 = asuint(fadd(asfloat(v22), asfloat(v25))); // 0385c
        if (ex) v23 = asuint(mul_legacy(asfloat(v23), asfloat(v12))); // 03860
        if (ex) v25 = asuint(mul_legacy(asfloat(v25), asfloat(v12))); // 03864
        s16 = 0x1b6u; // 03868
        s17 = 0xc00000u; // 0386c
        s18 = 0x14000000u; // 03874
        if (ex) v27 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v20))); // 03878
        if (ex) v28 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v22))); // 03880
        s19 = 0x0u; // 03888
        if (ex) v9 = asuint(fadd(asfloat(v9), asfloat(v18))); // 0388c
        if (ex) v18 = asuint(mul_legacy(asfloat(v18), asfloat(v12))); // 03890
        if (ex) v7 = asuint(mul_legacy(asfloat(v7), asfloat(v26))); // 03894
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v27), asfloat(v28)), 0.0f); v28 = asuint(t.x); } // 03898
        if (ex) v19 = asuint(mul_legacy(asfloat(v19), asfloat(v12))); // 038a4
        m2 = ex && (0.0f > asfloat(v28)); // 038ac
        if (ex) v29 = 0x7fffffffu & v28; // 038b4
        m16 = m0 || m2; scc = m16; // 038bc
        if (ex) v27 = m16 ? 0x3f800000u : 0x0u; // 038c0
        m16 = ex; // 038c8
        if (ex) v30 = asuint(mul_legacy(asfloat(v27), asfloat(v17))); // 038cc
        if (ex) v27 = asuint(fmad(asfloat(v18), asfloat(v24), asfloat(v9))); // 038d0
        if (ex) v26 = m2 ? v13 : v30; // 038d8
        ex = ex && (0xffffffffu == v16); // 038e0
        j_0392c = j_0392c || (!ex); live = !(!ex); // 038e4
    }
    if (live) {
        if (ex) v28 = asuint(fadd(asfloat(s55), 1.0f)); // 038e8
        if (ex) v30 = m2 ? v15 : v21; // 038f0
        m18 = ex; // 038f8
        if (ex) v31 = asuint(fsub(asfloat(v28), asfloat(v29))); // 038fc
        if (ex) v32 = asuint(fsub(asfloat(v28), asfloat(v27))); // 03900
        if (ex) v28 = 0x3f800000u; // 03904
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 03908
        ex = ex && (asfloat(v32) < asfloat(v30)); // 0390c
        m2 = ex && (asfloat(v29) < asfloat(v27)); // 03910
        if (ex) v27 = m2 ? 0x0u : 0xbf800000u; // 03918
        if (ex) v28 = asuint(fmad(asfloat(v26), asfloat(v27), 1.0f)); // 03920
        ex = m18; // 03928
    }
    live = live || j_0392c; // 0392c
    if (live) {
        ex = m16 && !ex; scc = ex; // 0392c
        if (ex) v27 = asuint(fmad(asfloat(v14), asfloat(v19), asfloat(v27))); // 03930
        if (ex) v28 = asuint(mul_legacy(asfloat(v14), asfloat(v19))); // 03934
        if (ex) v26 = asuint(fsub(1.0f, asfloat(v26))); // 03938
        if (ex) v27 = asuint(fsub(asfloat(v27), asfloat(v29))); // 0393c
        m2 = ex && (abs(asfloat(v27)) < asfloat(v28)); // 03940
        if (ex) v28 = m2 ? v26 : 0x3f800000u; // 03948
        ex = m16; // 03950
        if (ex) v22 = asuint(fadd(asfloat(v22), asfloat(v25))); // 03954
        if (ex) v25 = asuint(mul_legacy(asfloat(v25), asfloat(v12))); // 03958
        if (ex) v20 = asuint(fadd(asfloat(v20), asfloat(v23))); // 0395c
        if (ex) v26 = asuint(mul_legacy(asfloat(v23), asfloat(v12))); // 03960
        s16 = 0x1b6u; // 03964
        s17 = 0xc00000u; // 03968
        if (ex) v27 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v22))); // 03970
        s18 = 0x14000000u; // 03978
        if (ex) v23 = asuint(fmad(asfloat(v26), asfloat(v24), asfloat(v20))); // 0397c
        s19 = 0x0u; // 03984
        if (ex) v7 = asuint(mul_legacy(asfloat(v7), asfloat(v28))); // 03988
        if (ex) v28 = asuint(mul_legacy(asfloat(v19), asfloat(v12))); // 0398c
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v23), asfloat(v27)), 0.0f); v29 = asuint(t.x); } // 03990
        if (ex) v23 = asuint(fadd(asfloat(v9), asfloat(v18))); // 0399c
        if (ex) v27 = asuint(mul_legacy(asfloat(v18), asfloat(v12))); // 039a0
        if (ex) v19 = asuint(fmad(asfloat(v27), asfloat(v24), asfloat(v23))); // 039a4
        m2 = ex && (0.0f > asfloat(v29)); // 039b0
        if (ex) v18 = 0x7fffffffu & v29; // 039b8
        m16 = m0 || m2; scc = m16; // 039c0
        if (ex) v30 = m16 ? 0x3f800000u : 0x0u; // 039c4
        m16 = ex; // 039cc
        if (ex) v9 = asuint(mul_legacy(asfloat(v30), asfloat(v17))); // 039d0
        if (ex) v9 = m2 ? v13 : v9; // 039d4
        ex = ex && (0xffffffffu == v16); // 039dc
        j_03a28 = j_03a28 || (!ex); live = !(!ex); // 039e0
    }
    if (live) {
        if (ex) v29 = asuint(fadd(asfloat(s55), 1.0f)); // 039e4
        if (ex) v30 = m2 ? v15 : v21; // 039ec
        m18 = ex; // 039f4
        if (ex) v31 = asuint(fsub(asfloat(v29), asfloat(v18))); // 039f8
        if (ex) v32 = asuint(fsub(asfloat(v29), asfloat(v19))); // 039fc
        if (ex) v29 = 0x3f800000u; // 03a00
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 03a04
        ex = ex && (asfloat(v32) < asfloat(v30)); // 03a08
        m2 = ex && (asfloat(v18) < asfloat(v19)); // 03a0c
        if (ex) v18 = m2 ? 0x0u : 0xbf800000u; // 03a14
        if (ex) v29 = asuint(fmad(asfloat(v9), asfloat(v18), 1.0f)); // 03a1c
        ex = m18; // 03a24
    }
    live = live || j_03a28; // 03a28
    if (live) {
        ex = m16 && !ex; scc = ex; // 03a28
        if (ex) v19 = asuint(fmad(asfloat(v14), asfloat(v28), asfloat(v19))); // 03a2c
        if (ex) v29 = asuint(mul_legacy(asfloat(v14), asfloat(v28))); // 03a30
        if (ex) v9 = asuint(fsub(1.0f, asfloat(v9))); // 03a34
        if (ex) v18 = asuint(fsub(asfloat(v19), asfloat(v18))); // 03a38
        m2 = ex && (abs(asfloat(v18)) < asfloat(v29)); // 03a3c
        if (ex) v29 = m2 ? v9 : 0x3f800000u; // 03a44
        ex = m16; // 03a4c
        if (ex) v18 = asuint(fadd(asfloat(v20), asfloat(v26))); // 03a50
        if (ex) v9 = asuint(fadd(asfloat(v22), asfloat(v25))); // 03a54
        if (ex) v19 = asuint(mul_legacy(asfloat(v25), asfloat(v12))); // 03a58
        if (ex) v20 = asuint(mul_legacy(asfloat(v26), asfloat(v12))); // 03a5c
        s16 = 0x1b6u; // 03a60
        s17 = 0xc00000u; // 03a64
        s18 = 0x14000000u; // 03a6c
        if (ex) v25 = asuint(fmad(asfloat(v19), asfloat(v24), asfloat(v9))); // 03a70
        if (ex) v22 = asuint(fmad(asfloat(v20), asfloat(v24), asfloat(v18))); // 03a78
        s19 = 0x0u; // 03a80
        if (ex) v23 = asuint(fadd(asfloat(v23), asfloat(v27))); // 03a84
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v22), asfloat(v25)), 0.0f); v30 = asuint(t.x); } // 03a88
        if (ex) v25 = asuint(mul_legacy(asfloat(v27), asfloat(v12))); // 03a94
        if (ex) v26 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v23))); // 03a98
        m2 = ex && (0.0f > asfloat(v30)); // 03aa4
        m16 = m0 || m2; scc = m16; // 03aac
        if (ex) v22 = m16 ? 0x3f800000u : 0x0u; // 03ab0
        m16 = ex; // 03ab8
        if (ex) v27 = asuint(mul_legacy(asfloat(v22), asfloat(v17))); // 03abc
        if (ex) v22 = asuint(mul_legacy(asfloat(v7), asfloat(v29))); // 03ac0
        if (ex) v7 = asuint(mul_legacy(asfloat(v28), asfloat(v12))); // 03ac4
        if (ex) v28 = 0x7fffffffu & v30; // 03ac8
        if (ex) v27 = m2 ? v13 : v27; // 03ad0
        ex = ex && (0xffffffffu == v16); // 03ad8
        j_03b24 = j_03b24 || (!ex); live = !(!ex); // 03adc
    }
    if (live) {
        if (ex) v29 = asuint(fadd(asfloat(s55), 1.0f)); // 03ae0
        if (ex) v30 = m2 ? v15 : v21; // 03ae8
        m18 = ex; // 03af0
        if (ex) v31 = asuint(fsub(asfloat(v29), asfloat(v28))); // 03af4
        if (ex) v32 = asuint(fsub(asfloat(v29), asfloat(v26))); // 03af8
        if (ex) v29 = 0x3f800000u; // 03afc
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 03b00
        ex = ex && (asfloat(v32) < asfloat(v30)); // 03b04
        m2 = ex && (asfloat(v28) < asfloat(v26)); // 03b08
        if (ex) v26 = m2 ? 0x0u : 0xbf800000u; // 03b10
        if (ex) v29 = asuint(fmad(asfloat(v27), asfloat(v26), 1.0f)); // 03b18
        ex = m18; // 03b20
    }
    live = live || j_03b24; // 03b24
    if (live) {
        ex = m16 && !ex; scc = ex; // 03b24
        if (ex) v26 = asuint(fmad(asfloat(v14), asfloat(v7), asfloat(v26))); // 03b28
        if (ex) v29 = asuint(mul_legacy(asfloat(v14), asfloat(v7))); // 03b2c
        if (ex) v27 = asuint(fsub(1.0f, asfloat(v27))); // 03b30
        if (ex) v26 = asuint(fsub(asfloat(v26), asfloat(v28))); // 03b34
        m2 = ex && (abs(asfloat(v26)) < asfloat(v29)); // 03b38
        if (ex) v29 = m2 ? v27 : 0x3f800000u; // 03b40
        ex = m16; // 03b48
        if (ex) v24 = asuint(mul_legacy(asfloat(v12), asfloat(v24))); // 03b4c
        s16 = 0x1b6u; // 03b50
        s17 = 0xc00000u; // 03b54
        s18 = 0x14000000u; // 03b5c
        s19 = 0x0u; // 03b60
        if (ex) v19 = asuint(fmad(asfloat(v24), asfloat(v19), asfloat(v19))); // 03b64
        if (ex) v20 = asuint(fmad(asfloat(v24), asfloat(v20), asfloat(v20))); // 03b68
        if (ex) v25 = asuint(fmad(asfloat(v24), asfloat(v25), asfloat(v25))); // 03b6c
        if (ex) v22 = asuint(mul_legacy(asfloat(v22), asfloat(v29))); // 03b70
        if (ex) v19 = asuint(fadd(asfloat(v19), asfloat(v9))); // 03b74
        if (ex) v18 = asuint(fadd(asfloat(v20), asfloat(v18))); // 03b78
        if (ex) v9 = asuint(fadd(asfloat(v25), asfloat(v23))); // 03b7c
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v18), asfloat(v19)), 0.0f); v18 = asuint(t.x); } // 03b80
        m16 = ex; // 03b8c
        m2 = ex && (0.0f > asfloat(v18)); // 03b94
        if (ex) v18 = 0x7fffffffu & v18; // 03b9c
        m0 = m0 || m2; scc = m0; // 03ba4
        if (ex) v19 = m0 ? 0x3f800000u : 0x0u; // 03ba8
        if (ex) v19 = asuint(mul_legacy(asfloat(v19), asfloat(v17))); // 03bb0
        if (ex) v13 = m2 ? v13 : v19; // 03bb4
        ex = ex && (0xffffffffu == v16); // 03bbc
        j_03c08 = j_03c08 || (!ex); live = !(!ex); // 03bc0
    }
    if (live) {
        if (ex) v7 = asuint(fadd(asfloat(s55), 1.0f)); // 03bc4
        if (ex) v15 = m2 ? v15 : v21; // 03bcc
        m2 = ex; // 03bd4
        if (ex) v16 = asuint(fsub(asfloat(v7), asfloat(v18))); // 03bd8
        if (ex) v17 = asuint(fsub(asfloat(v7), asfloat(v9))); // 03bdc
        if (ex) v7 = 0x3f800000u; // 03be0
        if (ex) v15 = asuint(mul_legacy(asfloat(v15), asfloat(v16))); // 03be4
        ex = ex && (asfloat(v17) < asfloat(v15)); // 03be8
        m0 = ex && (asfloat(v18) < asfloat(v9)); // 03bec
        if (ex) v7 = m0 ? 0x0u : 0xbf800000u; // 03bf4
        if (ex) v7 = asuint(fmad(asfloat(v13), asfloat(v7), 1.0f)); // 03bfc
        ex = m2; // 03c04
    }
    live = live || j_03c08; // 03c08
    if (live) {
        ex = m16 && !ex; scc = ex; // 03c08
        if (ex) v7 = asuint(mul_legacy(asfloat(v7), asfloat(v12))); // 03c0c
        if (ex) v12 = asuint(fsub(1.0f, asfloat(v13))); // 03c10
        if (ex) v9 = asuint(fmad(asfloat(v14), asfloat(v7), asfloat(v9))); // 03c14
        if (ex) v7 = asuint(mul_legacy(asfloat(v14), asfloat(v7))); // 03c18
        if (ex) v9 = asuint(fsub(asfloat(v9), asfloat(v18))); // 03c1c
        m0 = ex && (abs(asfloat(v9)) < asfloat(v7)); // 03c20
        if (ex) v7 = m0 ? v12 : 0x3f800000u; // 03c28
        ex = m16; // 03c30
        if (ex) v7 = asuint(mul_legacy(asfloat(v22), asfloat(v7))); // 03c34
    }
    live = live || j_03c38; // 03c38
    if (live) {
        ex = m28 && !ex; scc = ex; // 03c38
        j_0468c = j_0468c || (!ex); live = !(!ex); // 03c3c
    }
    if (live) {
        m0 = ex; // 03c40
        ex = ex && (0xffffffffu == v16); // 03c44
        j_03c88 = j_03c88 || (!ex); live = !(!ex); // 03c48
    }
    if (live) {
        if (ex) v18 = asuint(fadd(asfloat(s55), 1.0f)); // 03c4c
        if (ex) v31 = vcc ? v15 : v21; // 03c54
        m2 = ex; // 03c58
        if (ex) v32 = asuint(fsub(asfloat(v18), asfloat(v30))); // 03c5c
        if (ex) v33 = asuint(fsub(asfloat(v18), asfloat(v28))); // 03c60
        if (ex) v18 = 0x3f800000u; // 03c64
        if (ex) v31 = asuint(mul_legacy(asfloat(v31), asfloat(v32))); // 03c68
        ex = ex && (asfloat(v33) < asfloat(v31)); // 03c6c
        vcc = ex && (asfloat(v30) < asfloat(v28)); // 03c70
        if (ex) v18 = vcc ? 0x0u : 0xbf800000u; // 03c74
        if (ex) v18 = asuint(fmad(asfloat(v18), asfloat(v29), 1.0f)); // 03c7c
        ex = m2; // 03c84
    }
    live = live || j_03c88; // 03c88
    if (live) {
        ex = m0 && !ex; scc = ex; // 03c88
        if (ex) v28 = asuint(fmad(asfloat(v14), asfloat(v23), asfloat(v28))); // 03c8c
        if (ex) v18 = asuint(mul_legacy(asfloat(v14), asfloat(v23))); // 03c90
        if (ex) v29 = asuint(fsub(1.0f, asfloat(v29))); // 03c94
        if (ex) v28 = asuint(fsub(asfloat(v28), asfloat(v30))); // 03c98
        vcc = ex && (abs(asfloat(v28)) < asfloat(v18)); // 03c9c
        if (ex) v18 = vcc ? v29 : 0x3f800000u; // 03ca4
        ex = m0; // 03ca8
        if (ex) v28 = asuint(fadd(asfloat(v7), asfloat(v27))); // 03cac
        if (ex) v27 = asuint(mul_legacy(asfloat(v27), asfloat(v12))); // 03cb0
        if (ex) v29 = asuint(fadd(asfloat(v9), asfloat(v25))); // 03cb4
        if (ex) v30 = asuint(mul_legacy(asfloat(v25), asfloat(v12))); // 03cb8
        s0 = 0x1b6u; // 03cbc
        s1 = 0xc00000u; // 03cc0
        if (ex) v7 = asuint(fmad(asfloat(v27), asfloat(v24), asfloat(v28))); // 03cc8
        s2 = 0x14000000u; // 03cd0
        if (ex) v9 = asuint(fmad(asfloat(v30), asfloat(v24), asfloat(v29))); // 03cd4
        s3 = 0x0u; // 03cdc
        if (ex) v25 = asuint(fadd(asfloat(v26), asfloat(v22))); // 03ce0
        if (ex) v31 = asuint(mul_legacy(asfloat(v22), asfloat(v12))); // 03ce4
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v7), asfloat(v9)), 0.0f); v9 = asuint(t.x); } // 03ce8
        if (ex) v7 = asuint(mul_legacy(asfloat(v23), asfloat(v12))); // 03cf4
        m0 = ex; // 03cf8
        if (ex) v22 = asuint(fmad(asfloat(v31), asfloat(v24), asfloat(v25))); // 03cfc
        vcc = ex && (0.0f > asfloat(v9)); // 03d08
        if (ex) v23 = 0x7fffffffu & v9; // 03d0c
        if (ex) v9 = vcc ? v13 : v17; // 03d14
        ex = ex && (0xffffffffu == v16); // 03d18
        j_03d5c = j_03d5c || (!ex); live = !(!ex); // 03d1c
    }
    if (live) {
        if (ex) v26 = asuint(fadd(asfloat(s55), 1.0f)); // 03d20
        if (ex) v32 = vcc ? v15 : v21; // 03d28
        m2 = ex; // 03d2c
        if (ex) v33 = asuint(fsub(asfloat(v26), asfloat(v23))); // 03d30
        if (ex) v26 = asuint(fsub(asfloat(v26), asfloat(v22))); // 03d34
        if (ex) v33 = asuint(mul_legacy(asfloat(v32), asfloat(v33))); // 03d38
        if (ex) v32 = 0x3f800000u; // 03d3c
        ex = ex && (asfloat(v26) < asfloat(v33)); // 03d40
        vcc = ex && (asfloat(v23) < asfloat(v22)); // 03d44
        if (ex) v22 = vcc ? 0x0u : 0xbf800000u; // 03d48
        if (ex) v32 = asuint(fmad(asfloat(v22), asfloat(v9), 1.0f)); // 03d50
        ex = m2; // 03d58
    }
    live = live || j_03d5c; // 03d5c
    if (live) {
        ex = m0 && !ex; scc = ex; // 03d5c
        if (ex) v22 = asuint(fmad(asfloat(v14), asfloat(v7), asfloat(v22))); // 03d60
        if (ex) v26 = asuint(mul_legacy(asfloat(v14), asfloat(v7))); // 03d64
        if (ex) v9 = asuint(fsub(1.0f, asfloat(v9))); // 03d68
        if (ex) v23 = asuint(fsub(asfloat(v22), asfloat(v23))); // 03d6c
        vcc = ex && (abs(asfloat(v23)) < asfloat(v26)); // 03d70
        if (ex) v32 = vcc ? v9 : 0x3f800000u; // 03d78
        ex = m0; // 03d7c
        if (ex) v9 = asuint(fadd(asfloat(v28), asfloat(v27))); // 03d80
        if (ex) v22 = asuint(fadd(asfloat(v29), asfloat(v30))); // 03d84
        if (ex) v26 = asuint(mul_legacy(asfloat(v27), asfloat(v12))); // 03d88
        if (ex) v28 = asuint(mul_legacy(asfloat(v30), asfloat(v12))); // 03d8c
        s0 = 0x1b6u; // 03d90
        s1 = 0xc00000u; // 03d94
        s2 = 0x14000000u; // 03d9c
        if (ex) v23 = asuint(fmad(asfloat(v26), asfloat(v24), asfloat(v9))); // 03da0
        if (ex) v27 = asuint(fmad(asfloat(v28), asfloat(v24), asfloat(v22))); // 03da8
        s3 = 0x0u; // 03db0
        if (ex) v29 = asuint(mul_legacy(asfloat(v31), asfloat(v12))); // 03db4
        if (ex) v30 = asuint(mul_legacy(asfloat(v7), asfloat(v12))); // 03db8
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v23), asfloat(v27)), 0.0f); v33 = asuint(t.x); } // 03dbc
        if (ex) v23 = asuint(fadd(asfloat(v25), asfloat(v31))); // 03dc8
        if (ex) v25 = asuint(mul_legacy(asfloat(v32), asfloat(v18))); // 03dcc
        m0 = ex; // 03dd0
        if (ex) v27 = asuint(fmad(asfloat(v29), asfloat(v24), asfloat(v23))); // 03dd4
        vcc = ex && (0.0f > asfloat(v33)); // 03de0
        if (ex) v18 = 0x7fffffffu & v33; // 03de4
        if (ex) v7 = vcc ? v13 : v17; // 03dec
        ex = ex && (0xffffffffu == v16); // 03df0
        j_03e34 = j_03e34 || (!ex); live = !(!ex); // 03df4
    }
    if (live) {
        if (ex) v31 = asuint(fadd(asfloat(s55), 1.0f)); // 03df8
        if (ex) v32 = vcc ? v15 : v21; // 03e00
        m2 = ex; // 03e04
        if (ex) v33 = asuint(fsub(asfloat(v31), asfloat(v18))); // 03e08
        if (ex) v34 = asuint(fsub(asfloat(v31), asfloat(v27))); // 03e0c
        if (ex) v31 = 0x3f800000u; // 03e10
        if (ex) v32 = asuint(mul_legacy(asfloat(v32), asfloat(v33))); // 03e14
        ex = ex && (asfloat(v34) < asfloat(v32)); // 03e18
        vcc = ex && (asfloat(v18) < asfloat(v27)); // 03e1c
        if (ex) v18 = vcc ? 0x0u : 0xbf800000u; // 03e20
        if (ex) v31 = asuint(fmad(asfloat(v18), asfloat(v7), 1.0f)); // 03e28
        ex = m2; // 03e30
    }
    live = live || j_03e34; // 03e34
    if (live) {
        ex = m0 && !ex; scc = ex; // 03e34
        if (ex) v27 = asuint(fmad(asfloat(v14), asfloat(v30), asfloat(v27))); // 03e38
        if (ex) v31 = asuint(mul_legacy(asfloat(v14), asfloat(v30))); // 03e3c
        if (ex) v7 = asuint(fsub(1.0f, asfloat(v7))); // 03e40
        if (ex) v18 = asuint(fsub(asfloat(v27), asfloat(v18))); // 03e44
        vcc = ex && (abs(asfloat(v18)) < asfloat(v31)); // 03e48
        if (ex) v31 = vcc ? v7 : 0x3f800000u; // 03e50
        ex = m0; // 03e54
        if (ex) v7 = asuint(fadd(asfloat(v9), asfloat(v26))); // 03e58
        if (ex) v27 = asuint(fadd(asfloat(v22), asfloat(v28))); // 03e5c
        if (ex) v9 = asuint(mul_legacy(asfloat(v26), asfloat(v12))); // 03e60
        if (ex) v18 = asuint(mul_legacy(asfloat(v28), asfloat(v12))); // 03e64
        s0 = 0x1b6u; // 03e68
        s1 = 0xc00000u; // 03e6c
        s2 = 0x14000000u; // 03e74
        if (ex) v22 = asuint(fmad(asfloat(v9), asfloat(v24), asfloat(v7))); // 03e78
        if (ex) v26 = asuint(fmad(asfloat(v18), asfloat(v24), asfloat(v27))); // 03e80
        s3 = 0x0u; // 03e88
        if (ex) v28 = asuint(mul_legacy(asfloat(v25), asfloat(v31))); // 03e8c
        if (ex) v25 = asuint(mul_legacy(asfloat(v30), asfloat(v12))); // 03e90
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v22), asfloat(v26)), 0.0f); v26 = asuint(t.x); } // 03e94
        if (ex) v22 = asuint(fadd(asfloat(v23), asfloat(v29))); // 03ea0
        if (ex) v23 = asuint(mul_legacy(asfloat(v29), asfloat(v12))); // 03ea4
        m0 = ex; // 03ea8
        if (ex) v31 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v22))); // 03eac
        vcc = ex && (0.0f > asfloat(v26)); // 03eb8
        if (ex) v30 = 0x7fffffffu & v26; // 03ebc
        if (ex) v26 = vcc ? v13 : v17; // 03ec4
        ex = ex && (0xffffffffu == v16); // 03ec8
        j_03f0c = j_03f0c || (!ex); live = !(!ex); // 03ecc
    }
    if (live) {
        if (ex) v29 = asuint(fadd(asfloat(s55), 1.0f)); // 03ed0
        if (ex) v32 = vcc ? v15 : v21; // 03ed8
        m2 = ex; // 03edc
        if (ex) v33 = asuint(fsub(asfloat(v29), asfloat(v30))); // 03ee0
        if (ex) v34 = asuint(fsub(asfloat(v29), asfloat(v31))); // 03ee4
        if (ex) v29 = 0x3f800000u; // 03ee8
        if (ex) v32 = asuint(mul_legacy(asfloat(v32), asfloat(v33))); // 03eec
        ex = ex && (asfloat(v34) < asfloat(v32)); // 03ef0
        vcc = ex && (asfloat(v30) < asfloat(v31)); // 03ef4
        if (ex) v29 = vcc ? 0x0u : 0xbf800000u; // 03ef8
        if (ex) v29 = asuint(fmad(asfloat(v29), asfloat(v26), 1.0f)); // 03f00
        ex = m2; // 03f08
    }
    live = live || j_03f0c; // 03f0c
    if (live) {
        ex = m0 && !ex; scc = ex; // 03f0c
        if (ex) v31 = asuint(fmad(asfloat(v14), asfloat(v25), asfloat(v31))); // 03f10
        if (ex) v29 = asuint(mul_legacy(asfloat(v14), asfloat(v25))); // 03f14
        if (ex) v26 = asuint(fsub(1.0f, asfloat(v26))); // 03f18
        if (ex) v30 = asuint(fsub(asfloat(v31), asfloat(v30))); // 03f1c
        vcc = ex && (abs(asfloat(v30)) < asfloat(v29)); // 03f20
        if (ex) v29 = vcc ? v26 : 0x3f800000u; // 03f28
        ex = m0; // 03f2c
        if (ex) v26 = asuint(fadd(asfloat(v7), asfloat(v9))); // 03f38
        if (ex) v27 = asuint(fadd(asfloat(v27), asfloat(v18))); // 03f3c
        s0 = 0x1b6u; // 03f40
        s1 = 0xc00000u; // 03f44
        s2 = 0x14000000u; // 03f4c
        if (ex) v7 = asuint(fsub(asfloat(v20), asfloat(v26))); // 03f50
        if (ex) v19 = asuint(fsub(asfloat(v19), asfloat(v27))); // 03f54
        s3 = 0x0u; // 03f58
        if (ex) v20 = asuint(fmad(asfloat(v7), asfloat(v24), asfloat(v26))); // 03f5c
        if (ex) v19 = asuint(fmad(asfloat(v19), asfloat(v24), asfloat(v27))); // 03f64
        if (ex) { float4 t = tex(e_0_540).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v20), asfloat(v19)), 0.0f); v7 = asuint(t.x); } // 03f70
        vcc = ex && (0.0f > asfloat(v7)); // 03f80
        if (ex) v7 = asuint(mul_legacy(asfloat(v28), asfloat(v29))); // 03f84
    }
    // ---- exchange 0: the s_bcnt1 of VCC at 03f88 and its branch, over the console wave of 64 (threads
    // 64 w .. 64 w + 63 of the group): a thread that is at 03f88 with its VCC bit set marks its console
    // wave's word; after the barrier every thread reads its wave's word. ----
    if (live && vcc) wave_flags[0u * 4u + (gi >> 6u)] = 1u;
    GroupMemoryBarrierWithGroupSync();
    bool wave_any0 = wave_flags[0u * 4u + (gi >> 6u)] != 0u;
    if (live) {
        scc = wave_any0; s16 = scc ? 1u : 0u; // s_bcnt1 of VCC over the console wave: the exchange above // 03f88
        j_0468c = j_0468c || (!scc); live = !(!scc); // 03f8c
    }
    if (live) {
        if (ex) v29 = asuint(fmul(asfloat(v12), asfloat(v9))); // 03f90
        if (ex) v28 = asuint(fmul(asfloat(v12), asfloat(v18))); // 03f94
        if (ex) v20 = asuint(fadd(asfloat(v22), asfloat(v23))); // 03f98
        if (ex) v22 = asuint(fmul(asfloat(v12), asfloat(v23))); // 03f9c
        if (ex) v9 = asuint(fmul(asfloat(v12), asfloat(v25))); // 03fa0
        if (ex) v18 = asuint(fmad(asfloat(v29), asfloat(v24), asfloat(v26))); // 03fa4
        if (ex) v19 = asuint(fmad(asfloat(v28), asfloat(v24), asfloat(v27))); // 03fac
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v18), asfloat(v19)), 0.0f); v18 = asuint(t.x); } // 03fb4
        m0 = ex; // 03fc0
        vcc = ex && (0.0f > asfloat(v18)); // 03fc8
        if (ex) v23 = 0x7fffffffu & v18; // 03fcc
        if (ex) v19 = vcc ? 0x3f800000u : 0x0u; // 03fd4
        if (ex) v30 = asuint(mul_legacy(asfloat(v19), asfloat(v17))); // 03fdc
        if (ex) v19 = asuint(fmad(asfloat(v22), asfloat(v24), asfloat(v20))); // 03fe0
        if (ex) v18 = vcc ? v13 : v30; // 03fe8
        ex = ex && (0xffffffffu == v16); // 03fec
        j_04030 = j_04030 || (!ex); live = !(!ex); // 03ff0
    }
    if (live) {
        if (ex) v25 = asuint(fadd(asfloat(s55), 1.0f)); // 03ff4
        if (ex) v30 = vcc ? v15 : v21; // 03ffc
        m2 = ex; // 04000
        if (ex) v31 = asuint(fsub(asfloat(v25), asfloat(v23))); // 04004
        if (ex) v25 = asuint(fsub(asfloat(v25), asfloat(v19))); // 04008
        if (ex) v31 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 0400c
        if (ex) v30 = 0x3f800000u; // 04010
        ex = ex && (asfloat(v25) < asfloat(v31)); // 04014
        vcc = ex && (asfloat(v23) < asfloat(v19)); // 04018
        if (ex) v19 = vcc ? 0x0u : 0xbf800000u; // 0401c
        if (ex) v30 = asuint(fmad(asfloat(v18), asfloat(v19), 1.0f)); // 04024
        ex = m2; // 0402c
    }
    live = live || j_04030; // 04030
    if (live) {
        ex = m0 && !ex; scc = ex; // 04030
        if (ex) v19 = asuint(fmad(asfloat(v9), asfloat(v14), asfloat(v19))); // 04034
        if (ex) v25 = asuint(mul_legacy(asfloat(v9), asfloat(v14))); // 04038
        if (ex) v18 = asuint(fsub(1.0f, asfloat(v18))); // 0403c
        if (ex) v19 = asuint(fsub(asfloat(v19), asfloat(v23))); // 04040
        vcc = ex && (abs(asfloat(v19)) < asfloat(v25)); // 04044
        if (ex) v30 = vcc ? v18 : 0x3f800000u; // 0404c
        ex = m0; // 04050
        if (ex) v18 = asuint(fadd(asfloat(v26), asfloat(v29))); // 04054
        if (ex) v25 = asuint(fmul(asfloat(v12), asfloat(v29))); // 04058
        if (ex) v19 = asuint(fadd(asfloat(v27), asfloat(v28))); // 0405c
        if (ex) v23 = asuint(fmul(asfloat(v12), asfloat(v28))); // 04060
        s0 = 0x1b6u; // 04064
        s1 = 0xc00000u; // 04068
        if (ex) v26 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v18))); // 04070
        s2 = 0x14000000u; // 04078
        if (ex) v27 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v19))); // 0407c
        s3 = 0x0u; // 04084
        if (ex) v20 = asuint(fadd(asfloat(v20), asfloat(v22))); // 04088
        if (ex) v22 = asuint(fmul(asfloat(v12), asfloat(v22))); // 0408c
        if (ex) v7 = asuint(mul_legacy(asfloat(v30), asfloat(v7))); // 04090
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v26), asfloat(v27)), 0.0f); v26 = asuint(t.x); } // 04094
        if (ex) v9 = asuint(fmul(asfloat(v12), asfloat(v9))); // 040a0
        m0 = ex; // 040a4
        if (ex) v29 = asuint(fmad(asfloat(v22), asfloat(v24), asfloat(v20))); // 040a8
        vcc = ex && (0.0f > asfloat(v26)); // 040b4
        if (ex) v28 = 0x7fffffffu & v26; // 040b8
        if (ex) v27 = vcc ? 0x3f800000u : 0x0u; // 040c0
        if (ex) v27 = asuint(mul_legacy(asfloat(v27), asfloat(v17))); // 040c8
        if (ex) v27 = vcc ? v13 : v27; // 040cc
        ex = ex && (0xffffffffu == v16); // 040d0
        j_04114 = j_04114 || (!ex); live = !(!ex); // 040d4
    }
    if (live) {
        if (ex) v26 = asuint(fadd(asfloat(s55), 1.0f)); // 040d8
        if (ex) v30 = vcc ? v15 : v21; // 040e0
        m2 = ex; // 040e4
        if (ex) v31 = asuint(fsub(asfloat(v26), asfloat(v28))); // 040e8
        if (ex) v32 = asuint(fsub(asfloat(v26), asfloat(v29))); // 040ec
        if (ex) v26 = 0x3f800000u; // 040f0
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 040f4
        ex = ex && (asfloat(v32) < asfloat(v30)); // 040f8
        vcc = ex && (asfloat(v28) < asfloat(v29)); // 040fc
        if (ex) v26 = vcc ? 0x0u : 0xbf800000u; // 04100
        if (ex) v26 = asuint(fmad(asfloat(v27), asfloat(v26), 1.0f)); // 04108
        ex = m2; // 04110
    }
    live = live || j_04114; // 04114
    if (live) {
        ex = m0 && !ex; scc = ex; // 04114
        if (ex) v29 = asuint(fmad(asfloat(v9), asfloat(v14), asfloat(v29))); // 04118
        if (ex) v26 = asuint(mul_legacy(asfloat(v9), asfloat(v14))); // 0411c
        if (ex) v27 = asuint(fsub(1.0f, asfloat(v27))); // 04120
        if (ex) v28 = asuint(fsub(asfloat(v29), asfloat(v28))); // 04124
        vcc = ex && (abs(asfloat(v28)) < asfloat(v26)); // 04128
        if (ex) v26 = vcc ? v27 : 0x3f800000u; // 04130
        ex = m0; // 04134
        if (ex) v18 = asuint(fadd(asfloat(v18), asfloat(v25))); // 04138
        if (ex) v19 = asuint(fadd(asfloat(v19), asfloat(v23))); // 0413c
        if (ex) v25 = asuint(fmul(asfloat(v12), asfloat(v25))); // 04140
        if (ex) v23 = asuint(fmul(asfloat(v12), asfloat(v23))); // 04144
        s0 = 0x1b6u; // 04148
        s1 = 0xc00000u; // 0414c
        s2 = 0x14000000u; // 04154
        if (ex) v27 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v18))); // 04158
        if (ex) v28 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v19))); // 04160
        s3 = 0x0u; // 04168
        if (ex) v20 = asuint(fadd(asfloat(v20), asfloat(v22))); // 0416c
        if (ex) v22 = asuint(fmul(asfloat(v12), asfloat(v22))); // 04170
        if (ex) v7 = asuint(mul_legacy(asfloat(v26), asfloat(v7))); // 04174
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v27), asfloat(v28)), 0.0f); v27 = asuint(t.x); } // 04178
        if (ex) v9 = asuint(fmul(asfloat(v12), asfloat(v9))); // 04184
        m0 = ex; // 04188
        vcc = ex && (0.0f > asfloat(v27)); // 04190
        if (ex) v29 = 0x7fffffffu & v27; // 04194
        if (ex) v28 = vcc ? 0x3f800000u : 0x0u; // 0419c
        if (ex) v30 = asuint(mul_legacy(asfloat(v28), asfloat(v17))); // 041a4
        if (ex) v28 = asuint(fmad(asfloat(v22), asfloat(v24), asfloat(v20))); // 041a8
        if (ex) v27 = vcc ? v13 : v30; // 041b0
        ex = ex && (0xffffffffu == v16); // 041b4
        j_041f8 = j_041f8 || (!ex); live = !(!ex); // 041b8
    }
    if (live) {
        if (ex) v26 = asuint(fadd(asfloat(s55), 1.0f)); // 041bc
        if (ex) v30 = vcc ? v15 : v21; // 041c4
        m2 = ex; // 041c8
        if (ex) v31 = asuint(fsub(asfloat(v26), asfloat(v29))); // 041cc
        if (ex) v32 = asuint(fsub(asfloat(v26), asfloat(v28))); // 041d0
        if (ex) v26 = 0x3f800000u; // 041d4
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 041d8
        ex = ex && (asfloat(v32) < asfloat(v30)); // 041dc
        vcc = ex && (asfloat(v29) < asfloat(v28)); // 041e0
        if (ex) v26 = vcc ? 0x0u : 0xbf800000u; // 041e4
        if (ex) v26 = asuint(fmad(asfloat(v27), asfloat(v26), 1.0f)); // 041ec
        ex = m2; // 041f4
    }
    live = live || j_041f8; // 041f8
    if (live) {
        ex = m0 && !ex; scc = ex; // 041f8
        if (ex) v28 = asuint(fmad(asfloat(v9), asfloat(v14), asfloat(v28))); // 041fc
        if (ex) v26 = asuint(mul_legacy(asfloat(v9), asfloat(v14))); // 04200
        if (ex) v27 = asuint(fsub(1.0f, asfloat(v27))); // 04204
        if (ex) v28 = asuint(fsub(asfloat(v28), asfloat(v29))); // 04208
        vcc = ex && (abs(asfloat(v28)) < asfloat(v26)); // 0420c
        if (ex) v26 = vcc ? v27 : 0x3f800000u; // 04214
        ex = m0; // 04218
        if (ex) v18 = asuint(fadd(asfloat(v18), asfloat(v25))); // 0421c
        if (ex) v19 = asuint(fadd(asfloat(v19), asfloat(v23))); // 04220
        if (ex) v25 = asuint(fmul(asfloat(v12), asfloat(v25))); // 04224
        if (ex) v23 = asuint(fmul(asfloat(v12), asfloat(v23))); // 04228
        s0 = 0x1b6u; // 0422c
        s1 = 0xc00000u; // 04230
        s2 = 0x14000000u; // 04238
        if (ex) v27 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v18))); // 0423c
        if (ex) v28 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v19))); // 04244
        s3 = 0x0u; // 0424c
        if (ex) v20 = asuint(fadd(asfloat(v20), asfloat(v22))); // 04250
        if (ex) v22 = asuint(fmul(asfloat(v12), asfloat(v22))); // 04254
        if (ex) v7 = asuint(mul_legacy(asfloat(v26), asfloat(v7))); // 04258
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v27), asfloat(v28)), 0.0f); v27 = asuint(t.x); } // 0425c
        if (ex) v9 = asuint(fmul(asfloat(v12), asfloat(v9))); // 04268
        m0 = ex; // 0426c
        if (ex) v29 = asuint(fmad(asfloat(v22), asfloat(v24), asfloat(v20))); // 04270
        vcc = ex && (0.0f > asfloat(v27)); // 0427c
        if (ex) v28 = vcc ? 0x3f800000u : 0x0u; // 04280
        if (ex) v30 = asuint(mul_legacy(asfloat(v28), asfloat(v17))); // 04288
        if (ex) v28 = 0x7fffffffu & v27; // 0428c
        if (ex) v27 = vcc ? v13 : v30; // 04294
        ex = ex && (0xffffffffu == v16); // 04298
        j_042dc = j_042dc || (!ex); live = !(!ex); // 0429c
    }
    if (live) {
        if (ex) v26 = asuint(fadd(asfloat(s55), 1.0f)); // 042a0
        if (ex) v30 = vcc ? v15 : v21; // 042a8
        m2 = ex; // 042ac
        if (ex) v31 = asuint(fsub(asfloat(v26), asfloat(v28))); // 042b0
        if (ex) v32 = asuint(fsub(asfloat(v26), asfloat(v29))); // 042b4
        if (ex) v26 = 0x3f800000u; // 042b8
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 042bc
        ex = ex && (asfloat(v32) < asfloat(v30)); // 042c0
        vcc = ex && (asfloat(v28) < asfloat(v29)); // 042c4
        if (ex) v26 = vcc ? 0x0u : 0xbf800000u; // 042c8
        if (ex) v26 = asuint(fmad(asfloat(v27), asfloat(v26), 1.0f)); // 042d0
        ex = m2; // 042d8
    }
    live = live || j_042dc; // 042dc
    if (live) {
        ex = m0 && !ex; scc = ex; // 042dc
        if (ex) v29 = asuint(fmad(asfloat(v9), asfloat(v14), asfloat(v29))); // 042e0
        if (ex) v26 = asuint(mul_legacy(asfloat(v9), asfloat(v14))); // 042e4
        if (ex) v27 = asuint(fsub(1.0f, asfloat(v27))); // 042e8
        if (ex) v28 = asuint(fsub(asfloat(v29), asfloat(v28))); // 042ec
        vcc = ex && (abs(asfloat(v28)) < asfloat(v26)); // 042f0
        if (ex) v26 = vcc ? v27 : 0x3f800000u; // 042f8
        ex = m0; // 042fc
        if (ex) v18 = asuint(fadd(asfloat(v18), asfloat(v25))); // 04300
        if (ex) v19 = asuint(fadd(asfloat(v19), asfloat(v23))); // 04304
        if (ex) v25 = asuint(fmul(asfloat(v12), asfloat(v25))); // 04308
        if (ex) v23 = asuint(fmul(asfloat(v12), asfloat(v23))); // 0430c
        s0 = 0x1b6u; // 04310
        s1 = 0xc00000u; // 04314
        s2 = 0x14000000u; // 0431c
        if (ex) v27 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v18))); // 04320
        if (ex) v28 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v19))); // 04328
        s3 = 0x0u; // 04330
        if (ex) v20 = asuint(fadd(asfloat(v20), asfloat(v22))); // 04334
        if (ex) v22 = asuint(fmul(asfloat(v12), asfloat(v22))); // 04338
        if (ex) v7 = asuint(mul_legacy(asfloat(v26), asfloat(v7))); // 0433c
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v27), asfloat(v28)), 0.0f); v27 = asuint(t.x); } // 04340
        if (ex) v9 = asuint(fmul(asfloat(v12), asfloat(v9))); // 0434c
        m0 = ex; // 04350
        vcc = ex && (0.0f > asfloat(v27)); // 04358
        if (ex) v29 = 0x7fffffffu & v27; // 0435c
        if (ex) v28 = vcc ? 0x3f800000u : 0x0u; // 04364
        if (ex) v30 = asuint(mul_legacy(asfloat(v28), asfloat(v17))); // 0436c
        if (ex) v28 = asuint(fmad(asfloat(v22), asfloat(v24), asfloat(v20))); // 04370
        if (ex) v27 = vcc ? v13 : v30; // 04378
        ex = ex && (0xffffffffu == v16); // 0437c
        j_043c0 = j_043c0 || (!ex); live = !(!ex); // 04380
    }
    if (live) {
        if (ex) v26 = asuint(fadd(asfloat(s55), 1.0f)); // 04384
        if (ex) v30 = vcc ? v15 : v21; // 0438c
        m2 = ex; // 04390
        if (ex) v31 = asuint(fsub(asfloat(v26), asfloat(v29))); // 04394
        if (ex) v32 = asuint(fsub(asfloat(v26), asfloat(v28))); // 04398
        if (ex) v26 = 0x3f800000u; // 0439c
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 043a0
        ex = ex && (asfloat(v32) < asfloat(v30)); // 043a4
        vcc = ex && (asfloat(v29) < asfloat(v28)); // 043a8
        if (ex) v26 = vcc ? 0x0u : 0xbf800000u; // 043ac
        if (ex) v26 = asuint(fmad(asfloat(v27), asfloat(v26), 1.0f)); // 043b4
        ex = m2; // 043bc
    }
    live = live || j_043c0; // 043c0
    if (live) {
        ex = m0 && !ex; scc = ex; // 043c0
        if (ex) v28 = asuint(fmad(asfloat(v9), asfloat(v14), asfloat(v28))); // 043c4
        if (ex) v26 = asuint(mul_legacy(asfloat(v9), asfloat(v14))); // 043c8
        if (ex) v27 = asuint(fsub(1.0f, asfloat(v27))); // 043cc
        if (ex) v28 = asuint(fsub(asfloat(v28), asfloat(v29))); // 043d0
        vcc = ex && (abs(asfloat(v28)) < asfloat(v26)); // 043d4
        if (ex) v26 = vcc ? v27 : 0x3f800000u; // 043dc
        ex = m0; // 043e0
        if (ex) v18 = asuint(fadd(asfloat(v18), asfloat(v25))); // 043e4
        if (ex) v19 = asuint(fadd(asfloat(v19), asfloat(v23))); // 043e8
        if (ex) v25 = asuint(fmul(asfloat(v12), asfloat(v25))); // 043ec
        if (ex) v23 = asuint(fmul(asfloat(v12), asfloat(v23))); // 043f0
        s0 = 0x1b6u; // 043f4
        s1 = 0xc00000u; // 043f8
        s2 = 0x14000000u; // 04400
        if (ex) v27 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v18))); // 04404
        if (ex) v28 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v19))); // 0440c
        s3 = 0x0u; // 04414
        if (ex) v20 = asuint(fadd(asfloat(v20), asfloat(v22))); // 04418
        if (ex) v22 = asuint(fmul(asfloat(v12), asfloat(v22))); // 0441c
        if (ex) v7 = asuint(mul_legacy(asfloat(v26), asfloat(v7))); // 04420
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v27), asfloat(v28)), 0.0f); v27 = asuint(t.x); } // 04424
        if (ex) v9 = asuint(fmul(asfloat(v12), asfloat(v9))); // 04430
        m0 = ex; // 04434
        if (ex) v29 = asuint(fmad(asfloat(v22), asfloat(v24), asfloat(v20))); // 04438
        vcc = ex && (0.0f > asfloat(v27)); // 04444
        if (ex) v28 = vcc ? 0x3f800000u : 0x0u; // 04448
        if (ex) v30 = asuint(mul_legacy(asfloat(v28), asfloat(v17))); // 04450
        if (ex) v28 = 0x7fffffffu & v27; // 04454
        if (ex) v26 = vcc ? v13 : v30; // 0445c
        ex = ex && (0xffffffffu == v16); // 04460
        j_044a4 = j_044a4 || (!ex); live = !(!ex); // 04464
    }
    if (live) {
        if (ex) v27 = asuint(fadd(asfloat(s55), 1.0f)); // 04468
        if (ex) v30 = vcc ? v15 : v21; // 04470
        m2 = ex; // 04474
        if (ex) v31 = asuint(fsub(asfloat(v27), asfloat(v28))); // 04478
        if (ex) v32 = asuint(fsub(asfloat(v27), asfloat(v29))); // 0447c
        if (ex) v27 = 0x3f800000u; // 04480
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 04484
        ex = ex && (asfloat(v32) < asfloat(v30)); // 04488
        vcc = ex && (asfloat(v28) < asfloat(v29)); // 0448c
        if (ex) v27 = vcc ? 0x0u : 0xbf800000u; // 04490
        if (ex) v27 = asuint(fmad(asfloat(v26), asfloat(v27), 1.0f)); // 04498
        ex = m2; // 044a0
    }
    live = live || j_044a4; // 044a4
    if (live) {
        ex = m0 && !ex; scc = ex; // 044a4
        if (ex) v29 = asuint(fmad(asfloat(v9), asfloat(v14), asfloat(v29))); // 044a8
        if (ex) v27 = asuint(mul_legacy(asfloat(v9), asfloat(v14))); // 044ac
        if (ex) v26 = asuint(fsub(1.0f, asfloat(v26))); // 044b0
        if (ex) v28 = asuint(fsub(asfloat(v29), asfloat(v28))); // 044b4
        vcc = ex && (abs(asfloat(v28)) < asfloat(v27)); // 044b8
        if (ex) v27 = vcc ? v26 : 0x3f800000u; // 044c0
        ex = m0; // 044c4
        if (ex) v26 = asuint(fadd(asfloat(v18), asfloat(v25))); // 044c8
        if (ex) v19 = asuint(fadd(asfloat(v19), asfloat(v23))); // 044cc
        if (ex) v25 = asuint(fmul(asfloat(v12), asfloat(v25))); // 044d0
        if (ex) v23 = asuint(fmul(asfloat(v12), asfloat(v23))); // 044d4
        s0 = 0x1b6u; // 044d8
        s1 = 0xc00000u; // 044dc
        s2 = 0x14000000u; // 044e4
        if (ex) v18 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v26))); // 044e8
        if (ex) v28 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v19))); // 044f0
        s3 = 0x0u; // 044f8
        if (ex) v20 = asuint(fadd(asfloat(v20), asfloat(v22))); // 044fc
        if (ex) v22 = asuint(fmul(asfloat(v12), asfloat(v22))); // 04500
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v18), asfloat(v28)), 0.0f); v28 = asuint(t.x); } // 04504
        m0 = ex; // 04514
        vcc = ex && (0.0f > asfloat(v28)); // 0451c
        if (ex) v29 = 0x7fffffffu & v28; // 04520
        if (ex) v18 = vcc ? 0x3f800000u : 0x0u; // 04528
        if (ex) v30 = asuint(mul_legacy(asfloat(v18), asfloat(v17))); // 04530
        if (ex) v18 = asuint(mul_legacy(asfloat(v27), asfloat(v7))); // 04534
        if (ex) v7 = asuint(fmul(asfloat(v12), asfloat(v9))); // 04538
        if (ex) v27 = asuint(fmad(asfloat(v22), asfloat(v24), asfloat(v20))); // 0453c
        if (ex) v28 = vcc ? v13 : v30; // 04544
        ex = ex && (0xffffffffu == v16); // 04548
        j_0458c = j_0458c || (!ex); live = !(!ex); // 0454c
    }
    if (live) {
        if (ex) v9 = asuint(fadd(asfloat(s55), 1.0f)); // 04550
        if (ex) v30 = vcc ? v15 : v21; // 04558
        m2 = ex; // 0455c
        if (ex) v31 = asuint(fsub(asfloat(v9), asfloat(v29))); // 04560
        if (ex) v32 = asuint(fsub(asfloat(v9), asfloat(v27))); // 04564
        if (ex) v9 = 0x3f800000u; // 04568
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 0456c
        ex = ex && (asfloat(v32) < asfloat(v30)); // 04570
        vcc = ex && (asfloat(v29) < asfloat(v27)); // 04574
        if (ex) v9 = vcc ? 0x0u : 0xbf800000u; // 04578
        if (ex) v9 = asuint(fmad(asfloat(v28), asfloat(v9), 1.0f)); // 04580
        ex = m2; // 04588
    }
    live = live || j_0458c; // 0458c
    if (live) {
        ex = m0 && !ex; scc = ex; // 0458c
        if (ex) v27 = asuint(fmad(asfloat(v7), asfloat(v14), asfloat(v27))); // 04590
        if (ex) v9 = asuint(mul_legacy(asfloat(v7), asfloat(v14))); // 04594
        if (ex) v28 = asuint(fsub(1.0f, asfloat(v28))); // 04598
        if (ex) v27 = asuint(fsub(asfloat(v27), asfloat(v29))); // 0459c
        vcc = ex && (abs(asfloat(v27)) < asfloat(v9)); // 045a0
        if (ex) v9 = vcc ? v28 : 0x3f800000u; // 045a8
        ex = m0; // 045ac
        if (ex) v26 = asuint(fadd(asfloat(v26), asfloat(v25))); // 045b0
        if (ex) v19 = asuint(fadd(asfloat(v19), asfloat(v23))); // 045b4
        if (ex) v25 = asuint(fmul(asfloat(v12), asfloat(v25))); // 045b8
        if (ex) v23 = asuint(fmul(asfloat(v12), asfloat(v23))); // 045bc
        s0 = 0x1b6u; // 045c0
        s1 = 0xc00000u; // 045c4
        s2 = 0x14000000u; // 045cc
        if (ex) v26 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v26))); // 045d0
        if (ex) v19 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v19))); // 045d4
        s3 = 0x0u; // 045d8
        if (ex) v9 = asuint(mul_legacy(asfloat(v9), asfloat(v18))); // 045dc
        if (ex) { float4 t = heap_tex(heap0).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v26), asfloat(v19)), 0.0f); v23 = asuint(t.x); } // 045e0
        if (ex) v19 = asuint(fadd(asfloat(v20), asfloat(v22))); // 045ec
        if (ex) v20 = asuint(fmul(asfloat(v12), asfloat(v22))); // 045f0
        m0 = ex; // 045f4
        if (ex) v19 = asuint(fmad(asfloat(v20), asfloat(v24), asfloat(v19))); // 045f8
        vcc = ex && (0.0f > asfloat(v23)); // 04600
        if (ex) v25 = vcc ? 0x3f800000u : 0x0u; // 04604
        if (ex) v22 = asuint(mul_legacy(asfloat(v25), asfloat(v17))); // 0460c
        if (ex) v17 = 0x7fffffffu & v23; // 04610
        if (ex) v13 = vcc ? v13 : v22; // 04618
        ex = ex && (0xffffffffu == v16); // 0461c
        j_04660 = j_04660 || (!ex); live = !(!ex); // 04620
    }
    if (live) {
        if (ex) v18 = asuint(fadd(asfloat(s55), 1.0f)); // 04624
        if (ex) v12 = vcc ? v15 : v21; // 0462c
        if (ex) v7 = 0x3f800000u; // 04630
        m2 = ex; // 04634
        if (ex) v14 = asuint(fsub(asfloat(v18), asfloat(v17))); // 04638
        if (ex) v15 = asuint(fsub(asfloat(v18), asfloat(v19))); // 0463c
        if (ex) v12 = asuint(mul_legacy(asfloat(v12), asfloat(v14))); // 04640
        ex = ex && (asfloat(v15) < asfloat(v12)); // 04644
        vcc = ex && (asfloat(v17) < asfloat(v19)); // 04648
        if (ex) v7 = vcc ? 0x0u : 0xbf800000u; // 0464c
        if (ex) v7 = asuint(fmad(asfloat(v13), asfloat(v7), 1.0f)); // 04654
        ex = m2; // 0465c
    }
    live = live || j_04660; // 04660
    if (live) {
        ex = m0 && !ex; scc = ex; // 04660
        if (ex) v21 = asuint(fmul(asfloat(v12), asfloat(v7))); // 04664
        if (ex) v13 = asuint(fsub(1.0f, asfloat(v13))); // 04668
        if (ex) v19 = asuint(fmad(asfloat(v21), asfloat(v14), asfloat(v19))); // 0466c
        if (ex) v7 = asuint(mul_legacy(asfloat(v21), asfloat(v14))); // 04670
        if (ex) v12 = asuint(fsub(asfloat(v19), asfloat(v17))); // 04674
        vcc = ex && (abs(asfloat(v12)) < asfloat(v7)); // 04678
        if (ex) v7 = vcc ? v13 : 0x3f800000u; // 04680
        ex = m0; // 04684
        if (ex) v7 = asuint(mul_legacy(asfloat(v7), asfloat(v9))); // 04688
    }
    live = live || j_0468c; // 0468c
    if (live) {
        ex = m28; // 0468c
        if (ex) v9 = asuint(fadd(-1.0f, asfloat(v7))); // 04690
        if (ex) v2 = asuint(saturate(mul_legacy(asfloat(v11), asfloat(v2)))); // 04694
        if (ex) v9 = asuint(fmad(asfloat(v9), asfloat(v10), 1.0f)); // 0469c
        if (ex) v7 = asuint(fsub(asfloat(v7), asfloat(v9))); // 046a4
        if (ex) v9 = asuint(saturate(fmad(asfloat(v7), asfloat(v2), asfloat(v9)))); // 046a8
        if (ex) v8 = asuint(mul_legacy(asfloat(v9), asfloat(v8))); // 046b0
    }
    live = live || j_046b4; // 046b4
    if (live) {
        ex = m24; // 046b4
        if (ex) v2 = asuint(fsub(1.0f, asfloat(v8))); // 046c0
        if (ex) v14 = asuint(fsub(1.0f, asfloat(v3))); // 046c4
        if (ex) v9 = asuint(fsub(1.0f, asfloat(v4))); // 046c8
        if (ex) v10 = asuint(fsub(1.0f, asfloat(v5))); // 046cc
        { uint2 w = cbv_at(e_1_120, 88u); s0 = view_dword(w, 0u); } // 046d4
        if (ex) v8 = asuint(fmad(asfloat(s0), asfloat(v2), asfloat(v8))); // 046e0
        if (ex) v3 = asuint(fmad(asfloat(s0), asfloat(v14), asfloat(v3))); // 046e4
        if (ex) v4 = asuint(fmad(asfloat(s0), asfloat(v9), asfloat(v4))); // 046e8
        if (ex) v5 = asuint(fmad(asfloat(s0), asfloat(v10), asfloat(v5))); // 046ec
    }
    live = live || j_046f0; // 046f0
    if (live) {
        ex = m74; // 046f0
    }
    live = live || j_046f4; // 046f4
    if (live) {
        ex = m68 && !ex; scc = ex; // 046f4
        j_07d78 = j_07d78 || (!ex); live = !(!ex); // 046f8
    }
    if (live) {
        if (ex) v4 = v17 >> (0x6u & 31u); // 04708
        vcc = ex && (0.0f == asfloat(v36)); // 0470c
        if (ex) v8 = 0x3f800000u; // 04710
        if (ex) v4 = 0x1u & v4; // 04714
        if (ex) { float4 t = tex(e_0_4a0).Load(int3(uint2(v22, v21), 0)); v3 = asuint(t.x); } // 0471c
        { uint2 w = raw_const(e_1_80, sh_1_80, 8u); s8 = view_dword(w, 0u); } // 04734
        { uint2 w = cbv_at(e_1_120, 280u); s20 = view_dword(w, 0u); } // 04740
        { uint2 w = cbv_at(e_1_120, 48u); s48 = view_dword(w, 0u); s49 = view_dword(w, 1u); s50 = view_dword(w, 2u); s51 = view_dword(w, 3u); } // 04748
        m0 = ex && (0x1u == v4); // 04754
        vcc = vcc && m0; scc = vcc; // 0475c
        s2 = s20 >> (0x1u & 31u); scc = s2 != 0u; // 04764
        s2 = 0x1u & s2; scc = s2 != 0u; // 04768
        scc = s2 == 0x1u; // 0476c
        m60 = scc ? ex : false; // 04770
        if (ex) v3 = asuint(fsub(asfloat(v34), asfloat(v3))); // 04778
        if (ex) v3 = asuint(rcp_(asfloat(v3))); // 0477c
        if (ex) v3 = asuint(mul_legacy(asfloat(s8), asfloat(v3))); // 04780
        if (ex) v34 = vcc ? v3 : v2; // 04784
        vcc = ex && !m72; scc = vcc; // 04788
        if (ex) v39 = asuint(fmad(asfloat(v34), asfloat(v28), asfloat(s48))); // 0478c
        if (ex) v40 = asuint(fmad(asfloat(v34), asfloat(v25), asfloat(s49))); // 04794
        if (ex) v41 = asuint(fmad(asfloat(v34), asfloat(v26), asfloat(s50))); // 0479c
        j_048d8 = j_048d8 || (!vcc); live = !(!vcc); // 047a4
    }
    if (live) {
        if (ex) v3 = 0x0u; // 047b8
        if (ex) v37 = 0x3f800000u; // 047bc
        { uint2 w = raw_const(e_0_120, sh_0_120, 580u); s16 = view_dword(w, 0u); s17 = view_dword(w, 1u); } // 047c4
        { uint2 w = cbv_at(e_1_e0, 528u); s8 = view_dword(w, 0u); s9 = view_dword(w, 1u); s10 = view_dword(w, 2u); s11 = view_dword(w, 3u); s12 = view_dword(w, 4u); s13 = view_dword(w, 5u); s14 = view_dword(w, 6u); s15 = view_dword(w, 7u); } // 047cc
        { uint2 w = cbv_at(e_1_e0, 560u); s0 = view_dword(w, 0u); s1 = view_dword(w, 1u); s2 = view_dword(w, 2u); s3 = view_dword(w, 3u); } // 047d4
        if (ex) v4 = asuint(mul_legacy(asfloat(s8), asfloat(v39))); // 047e0
        if (ex) v5 = asuint(mul_legacy(asfloat(s12), asfloat(v39))); // 047e4
        if (ex) v6 = asuint(mul_legacy(asfloat(s0), asfloat(v39))); // 047e8
        if (ex) v4 = asuint(fmad(asfloat(s9), asfloat(v40), asfloat(v4))); // 047ec
        if (ex) v5 = asuint(fmad(asfloat(s13), asfloat(v40), asfloat(v5))); // 047f0
        if (ex) v6 = asuint(fmad(asfloat(s1), asfloat(v40), asfloat(v6))); // 047f4
        if (ex) v4 = asuint(fmad(asfloat(s10), asfloat(v41), asfloat(v4))); // 047f8
        if (ex) v5 = asuint(fmad(asfloat(s14), asfloat(v41), asfloat(v5))); // 047fc
        if (ex) v6 = asuint(fmad(asfloat(s2), asfloat(v41), asfloat(v6))); // 04800
        if (ex) v8 = asuint(fadd(asfloat(s11), asfloat(v4))); // 04804
        if (ex) v36 = asuint(fadd(asfloat(s15), asfloat(v5))); // 04808
        if (ex) v6 = asuint(fadd(asfloat(s3), asfloat(v6))); // 0480c
        if (ex) v4 = asuint(fmad(asfloat(v8), 2.0f, -1.0f)); // 04810
        if (ex) v5 = asuint(fmad(asfloat(v36), 2.0f, -1.0f)); // 04818
        m0 = ex && (abs(asfloat(v4)) <= 1.0f); // 04824
        m2 = ex && (abs(asfloat(v5)) <= 1.0f); // 0482c
        if (ex) v42 = 0x7fffffffu & v4; // 04834
        if (ex) v43 = 0x7fffffffu & v5; // 0483c
        if (ex) v4 = v3; // 04844
        if (ex) v5 = v3; // 04848
        m0 = m0 && m2; scc = m0; // 0484c
        { bool t = m0; m18 = ex; ex = ex && t; scc = ex; } // 04850
        j_048a4 = j_048a4 || (!ex); live = !(!ex); // 04854
    }
    if (live) {
        if (ex) v3 = 0x3f800000u; // 04860
        s0 = 0x92u; // 04864
        s1 = 0xc00000u; // 04868
        s2 = 0x14500000u; // 04870
        s3 = 0x0u; // 04878
        if (ex) { float4 t = tex(e_0_4e0).SampleLevel(SAMPLER_00000092_00c00000_14500000_00000000, float2(asfloat(v8), asfloat(v36)), asfloat(v3)); v3 = asuint(t.x); v4 = asuint(t.y); v5 = asuint(t.z); } // 04880
        if (ex) v8 = asuint(vmax(asfloat(v42), asfloat(v43))); // 0488c
        if (ex) v8 = asuint(fadd(-0.9f, asfloat(v8))); // 04890
        if (ex) v37 = asuint(saturate(mul_legacy(10.0f, asfloat(v8)))); // 04898
    }
    live = live || j_048a4; // 048a4
    if (live) {
        ex = m18; // 048a4
        if (ex) v3 = asuint(fmad(asfloat(v4), asfloat(v6), fneg(asfloat(v3)))); // 048ac
        if (ex) v3 = asuint(max_zero(asfloat(v3))); // 048b4
        if (ex) v3 = asuint(vmin(asfloat(v5), asfloat(v3))); // 048b8
        if (ex) v3 = asuint(mul_legacy(-1.442695f, asfloat(v3))); // 048bc
        if (ex) v3 = asuint(exp2_(asfloat(v3))); // 048c4
        if (ex) v8 = asuint(saturate(fadd(asfloat(v3), asfloat(s17)))); // 048c8
        if (ex) v3 = asuint(fsub(asfloat(s16), asfloat(v8))); // 048d0
        if (ex) v8 = asuint(fmad(asfloat(v3), asfloat(v37), asfloat(v8))); // 048d4
    }
    live = live || j_048d8; // 048d8
    if (live) {
        s74 = s20 & 0x2u; scc = s74 != 0u; // 048d8
        if (ex) v36 = uint(int(asfloat(v24))); // 048ec
        if (ex) v37 = uint(int(asfloat(v29))); // 048f0
        if (ex) v4 = 0x0u; // 048f4
        if (ex) v6 = asuint(mul_legacy(asfloat(v34), asfloat(v31))); // 04900
        if (ex) v3 = 0x3fu & v36; // 04904
        if (ex) v5 = 0x3fu & v37; // 04908
        m0 = ex && (0.0f < asfloat(v38)); // 0490c
        vcc = ex && (0x0u == v23); // 04914
        if (ex) v38 = asuint(mul_legacy(asfloat(v34), asfloat(v32))); // 04918
        if (ex) v32 = asuint(mul_legacy(asfloat(v34), asfloat(v33))); // 0491c
        { uint2 w = raw_const(e_0_140, sh_0_140, 1520u); s50 = view_dword(w, 0u); } // 04924
        if (ex) { float4 t = tex_array(e_0_5e0).Load(int4(uint3(v3, v5, v4), 0)); v3 = asuint(t.x); } // 0492c
        s2 = s50 & 0x3fu; scc = s2 != 0u; // 0493c
        if (ex) v5 = asuint(float(s2 & 0xffu)); // 04940
        { uint2 w = cbv_at(e_1_e0, 136u); s48 = view_dword(w, 0u); s49 = view_dword(w, 1u); } // 04944
        { uint2 w = cbv_at(e_1_e0, 452u); s2 = view_dword(w, 0u); } // 0494c
        scc = s2 != 0x0u; // 04958
        m72 = scc ? ex : false; // 0495c
        scc = s48 != 0x0u; // 04960
        m62 = scc ? ex : false; // 04964
        m2 = vcc && m0; scc = m2; // 04968
        if (ex) v3 = asuint(fmad(0.618034f, asfloat(v5), asfloat(v3))); // 04970
        if (ex) v24 = asuint(fract_(asfloat(v3))); // 04978
        if (ex) v3 = asuint(trunc_(asfloat(v24))); // 0497c
        if (ex) v3 = asuint(fsub(asfloat(v24), asfloat(v3))); // 04980
        if (ex) v29 = asuint(sin_turns(asfloat(v3))); // 04984
        if (ex) v31 = asuint(cos_turns(asfloat(v3))); // 04988
        if (ex) v3 = v4; // 0498c
        { bool t = m2; m2 = ex; ex = ex && t; scc = ex; } // 04990
        j_049e8 = j_049e8 || (!ex); live = !(!ex); // 04994
    }
    if (live) {
        if (ex) { uint2 w = raw_at(e_0_260, sh_0_260, v30 * STRIDE_0_260 + 12u); v3 = view_dword(w, 0u); } // 049ac
        if (ex) v3 = v3 >> (0x10u & 31u); // 049b8
        if (ex) { uint2 w = raw_at(e_0_60, sh_0_60, v3 * STRIDE_0_60 + 24u); v3 = view_dword(w, 0u); } // 049bc
        if (ex) v4 = 0x300000u & v3; // 049c8
        if (ex) v3 = bfe_u32(v3, 0x14u, 0x1u); // 049d0
        vcc = ex && (0x200000u == v4); // 049d8
        if (ex) v4 = vcc ? 0x1u : 0x0u; // 049e0
    }
    live = live || j_049e8; // 049e8
    if (live) {
        ex = m2; // 049e8
        m2 = ex && (0x0u != v3); // 049f4
        if (ex) v30 = 0x0u; // 049fc
        if (ex) v3 = 0x3f800000u; // 04a00
        { uint2 w = cbv_at(e_1_e0, 60u); s8 = view_dword(w, 0u); } // 04a08
        scc = s8 != 0x0u; // 04a14
        j_05cd0 = j_05cd0 || (!scc); live = !(!scc); // 04a18
    }
    if (live) {
        if (ex) v5 = asuint(mul_legacy(asfloat(v12), asfloat(v25))); // 04a24
        vcc = ex && (0x6u != v27); // 04a28
        if (ex) v5 = asuint(fmad(asfloat(v11), fneg(asfloat(v28)), fneg(asfloat(v5)))); // 04a2c
        if (ex) v5 = asuint(fmad(fneg(asfloat(v10)), asfloat(v26), asfloat(v5))); // 04a34
        if (ex) v3 = asuint(mul_legacy(asfloat(v5), asfloat(v35))); // 04a3c
        if (ex) v5 = asuint(mul_legacy(asfloat(s88), -0.5f)); // 04a40
        { s12 = c_1_e0_80_0; s13 = c_1_e0_80_1; s14 = c_1_e0_80_2; s15 = c_1_e0_80_3; s16 = c_1_e0_80_4; s17 = c_1_e0_80_5; s18 = c_1_e0_80_6; s19 = c_1_e0_80_7; } // 04a4c
        { uint2 w = cbv_at(e_1_e0, 336u); s52 = view_dword(w, 0u); s53 = view_dword(w, 1u); s54 = view_dword(w, 2u); s55 = view_dword(w, 3u); } // 04a54
        m14 = ex && (0x0u != v4); // 04a60
        if (ex) v4 = asuint(mul_legacy(asfloat(s88), 0.5f)); // 04a68
        if (ex) v3 = asuint(med3_f32(asfloat(v3), asfloat(v5), asfloat(v4))); // 04a70
        if (ex) v4 = asuint(fmul(vmin(abs(asfloat(v35)), asfloat(v4)), 0.5f)); // 04a78
        if (ex) v26 = vcc ? v4 : 0x0u; // 04a80
        vcc = ex && m72; scc = vcc; // 04a84
        if (ex) v26 = asuint(fmad(1.5f, abs(asfloat(v3)), asfloat(v26))); // 04a88
        if (ex) v3 = asuint(fmad(fneg(asfloat(s71)), asfloat(v24), 0.5f)); // 04a94
        if (ex) v30 = s16; // 04a9c
        if (ex) v55 = asuint(mul_legacy(0.25f, asfloat(s55))); // 04aa0
        if (ex) v4 = asuint(fmad(asfloat(s16), fneg(asfloat(s54)), asfloat(v3))); // 04aac
        if (ex) v5 = asuint(fmad(asfloat(s17), fneg(asfloat(s54)), asfloat(v3))); // 04ab4
        if (ex) v33 = asuint(fmad(asfloat(s18), fneg(asfloat(s54)), asfloat(v3))); // 04abc
        { uint2 w = cbv_at(e_1_e0, 144u); s16 = view_dword(w, 0u); s17 = view_dword(w, 1u); s18 = view_dword(w, 2u); s19 = view_dword(w, 3u); s20 = view_dword(w, 4u); s21 = view_dword(w, 5u); s22 = view_dword(w, 6u); s23 = view_dword(w, 7u); s24 = view_dword(w, 8u); s25 = view_dword(w, 9u); s26 = view_dword(w, 10u); s27 = view_dword(w, 11u); s28 = view_dword(w, 12u); s29 = view_dword(w, 13u); s30 = view_dword(w, 14u); s31 = view_dword(w, 15u); } // 04ac4
        { uint2 w = cbv_at(e_1_e0, 208u); s32 = view_dword(w, 0u); s33 = view_dword(w, 1u); s34 = view_dword(w, 2u); s35 = view_dword(w, 3u); s36 = view_dword(w, 4u); s37 = view_dword(w, 5u); s38 = view_dword(w, 6u); s39 = view_dword(w, 7u); s40 = view_dword(w, 8u); s41 = view_dword(w, 9u); s42 = view_dword(w, 10u); s43 = view_dword(w, 11u); s44 = view_dword(w, 12u); s45 = view_dword(w, 13u); s46 = view_dword(w, 14u); s47 = view_dword(w, 15u); } // 04acc
        if (ex) v25 = asuint(fmad(asfloat(s16), asfloat(v6), asfloat(s32))); // 04ad8
        if (ex) v27 = asuint(fmad(asfloat(s17), asfloat(v38), asfloat(s33))); // 04ae0
        if (ex) v28 = asuint(fmad(asfloat(s18), asfloat(v32), asfloat(s34))); // 04ae8
        if (ex) v3 = asuint(pmax(abs(asfloat(v25)), abs(asfloat(v27)))); // 04af0
        j_04b1c = j_04b1c || (!vcc); live = !(!vcc); // 04af8
    }
    if (live) {
        if (ex) v35 = asuint(fadd(-0.5f, asfloat(v28))); // 04afc
        if (ex) v35 = asuint(fadd(-0.4f, abs(asfloat(v35)))); // 04b00
        if (ex) v35 = asuint(max_zero(asfloat(v35))); // 04b0c
        if (ex) v35 = asuint(mul_legacy(5.00000048f, asfloat(v35))); // 04b10
        if (ex) v3 = asuint(vmax(asfloat(v35), asfloat(v3))); // 04b18
    }
    live = live || j_04b1c; // 04b1c
    if (live) {
        if (ex) v46 = 0x8u; // 04b1c
        m12 = ex; // 04b20
        ex = ex && (asfloat(v3) < asfloat(v4)); // 04b24
        j_04ba0 = j_04ba0 || (!ex); live = !(!ex); // 04b28
    }
    if (live) {
        if (ex) v4 = 0xffffffffu; // 04b34
        { uint2 w = raw_const(e_0_140, sh_0_140, 1324u); s8 = view_dword(w, 0u); } // 04b3c
        scc = s8 != 0x3f800000u; // 04b48
        j_04b94 = j_04b94 || (!scc); live = !(!scc); // 04b4c
    }
    if (live) {
        if (ex) v4 = uint(asfloat(s64)); // 04b50
        if (ex) v4 = v4 * v37; // 04b5c
        if (ex) v4 = v4 + v36; // 04b64
        if (ex) v35 = v4 >> (0x5u & 31u); // 04b68
        if (ex) v4 = 0x1u << (v4 & 31u); // 04b6c
        if (ex) { uint2 w = raw_at(e_0_220, sh_0_220, v35 * STRIDE_0_220 + 0u); v35 = view_dword(w, 0u); } // 04b78
        if (ex) v4 = v4 & v35; // 04b84
        vcc = ex && (0x0u != v4); // 04b88
        if (ex) v4 = vcc ? 0xffffffffu : 0x0u; // 04b8c
    }
    live = live || j_04b94; // 04b94
    if (live) {
        vcc = ex && (0xffffffffu == v4); // 04b94
        if (ex) v46 = vcc ? 0x9u : 0x8u; // 04b98
    }
    live = live || j_04ba0; // 04ba0
    if (live) {
        ex = m12; // 04ba0
        if (ex) v35 = asuint(fmad(asfloat(s20), asfloat(v6), asfloat(s36))); // 04ba4
        if (ex) v42 = asuint(fmad(asfloat(s21), asfloat(v38), asfloat(s37))); // 04bac
        if (ex) v43 = asuint(fmad(asfloat(s22), asfloat(v32), asfloat(s38))); // 04bb4
        vcc = ex && m72; scc = vcc; // 04bbc
        if (ex) v4 = asuint(pmax(abs(asfloat(v35)), abs(asfloat(v42)))); // 04bc0
        j_04bec = j_04bec || (!vcc); live = !(!vcc); // 04bc8
    }
    if (live) {
        if (ex) v44 = asuint(fadd(-0.5f, asfloat(v43))); // 04bcc
        if (ex) v44 = asuint(fadd(-0.4f, abs(asfloat(v44)))); // 04bd0
        if (ex) v44 = asuint(max_zero(asfloat(v44))); // 04bdc
        if (ex) v44 = asuint(mul_legacy(5.00000048f, asfloat(v44))); // 04be0
        if (ex) v4 = asuint(vmax(asfloat(v44), asfloat(v4))); // 04be8
    }
    live = live || j_04bec; // 04bec
    if (live) {
        if (ex) v44 = asuint(fmad(asfloat(s25), asfloat(v38), asfloat(s41))); // 04bec
        if (ex) v45 = asuint(fmad(asfloat(s24), asfloat(v6), asfloat(s40))); // 04bf4
        vcc = ex && (asfloat(v4) < asfloat(v5)); // 04bfc
        if (ex) v47 = 0x2u | v46; // 04c00
        if (ex) v5 = asuint(pmax(abs(asfloat(v45)), abs(asfloat(v44)))); // 04c04
        if (ex) v50 = vcc ? v47 : v46; // 04c0c
        if (ex) v46 = asuint(fmad(asfloat(s26), asfloat(v32), asfloat(s42))); // 04c10
        vcc = ex && m72; scc = vcc; // 04c18
        j_04c40 = j_04c40 || (!vcc); live = !(!vcc); // 04c1c
    }
    if (live) {
        if (ex) v47 = asuint(fadd(-0.5f, asfloat(v46))); // 04c20
        if (ex) v47 = asuint(fadd(-0.4f, abs(asfloat(v47)))); // 04c24
        if (ex) v47 = asuint(max_zero(asfloat(v47))); // 04c30
        if (ex) v47 = asuint(mul_legacy(5.00000048f, asfloat(v47))); // 04c34
        if (ex) v5 = asuint(vmax(asfloat(v47), asfloat(v5))); // 04c3c
    }
    live = live || j_04c40; // 04c40
    if (live) {
        if (ex) v47 = s46; // 04c40
        if (ex) v48 = asuint(fmad(asfloat(s29), asfloat(v38), asfloat(s45))); // 04c44
        if (ex) v49 = asuint(fmad(asfloat(s28), asfloat(v6), asfloat(s44))); // 04c4c
        if (ex) v38 = 0x4u | v50; // 04c54
        vcc = ex && (asfloat(v5) < asfloat(v33)); // 04c58
        if (ex) v47 = asuint(fmad(asfloat(s30), asfloat(v32), asfloat(v47))); // 04c5c
        if (ex) v6 = asuint(pmax(abs(asfloat(v49)), abs(asfloat(v48)))); // 04c60
        if (ex) v33 = vcc ? v38 : v50; // 04c68
        vcc = ex && m72; scc = vcc; // 04c6c
        j_04c94 = j_04c94 || (!vcc); live = !(!vcc); // 04c70
    }
    if (live) {
        if (ex) v32 = asuint(fadd(-0.5f, asfloat(v47))); // 04c74
        if (ex) v32 = asuint(fadd(-0.4f, abs(asfloat(v32)))); // 04c78
        if (ex) v32 = asuint(max_zero(asfloat(v32))); // 04c84
        if (ex) v32 = asuint(mul_legacy(5.00000048f, asfloat(v32))); // 04c88
        if (ex) v6 = asuint(vmax(asfloat(v32), asfloat(v6))); // 04c90
    }
    live = live || j_04c94; // 04c94
    if (live) {
        if (ex) v32 = firstbitlow(v33); // 04ca4
        if (ex) v33 = asuint(fadd(-35.0f, asfloat(v34))); // 04ca8
        if (ex) v52 = asuint(rcp_(asfloat(s52))); // 04cb8
        if (ex) v38 = 0x9u + v32; // 04cbc
        if (ex) v51 = asuint(saturate(mul_legacy(-0.05f, asfloat(v33)))); // 04cc0
        m10 = ex && (0x1u == v32); // 04ccc
        m12 = ex && (0x2u == v32); // 04cd4
        if (ex) v50 = asuint(float(int(v32))); // 04cdc
        vcc = ex && (0x3u == v32); // 04ce0
        if (ex) v28 = m10 ? v43 : v28; // 04ce4
        if (ex) v25 = m10 ? v35 : v25; // 04cec
        if (ex) v27 = m10 ? v42 : v27; // 04cf4
        if (ex) v35 = asuint(fadd(0.5f, asfloat(v50))); // 04cfc
        if (ex) v42 = m12 ? v46 : v28; // 04d00
        { s32 = c_1_0_272_0; s33 = c_1_0_272_1; s34 = c_1_0_272_2; s35 = c_1_0_272_3; } // 04d0c
        if (ex) { uint2 w = cbv_at_index(e_1_e0, v38 * STRIDE_1_e0 + 8u); v33 = view_dword(w, 0u); } // 04d14
        { uint2 w = cbv_at(e_1_e0, 272u); s20 = view_dword(w, 0u); s21 = view_dword(w, 1u); s22 = view_dword(w, 2u); s23 = view_dword(w, 3u); s24 = view_dword(w, 4u); s25 = view_dword(w, 5u); s26 = view_dword(w, 6u); s27 = view_dword(w, 7u); } // 04d1c
        if (ex) v25 = m12 ? v45 : v25; // 04d24
        { uint2 w = cbv_at(e_1_120, 292u); s35 = view_dword(w, 0u); } // 04d30
        { uint2 w = cbv_at(e_1_e0, 304u); s28 = view_dword(w, 0u); s29 = view_dword(w, 1u); s30 = view_dword(w, 2u); s31 = view_dword(w, 3u); } // 04d38
        if (ex) v27 = m12 ? v44 : v27; // 04d40
        m16 = ex && (0x0u == v32); // 04d4c
        if (ex) v32 = asuint(fadd(asfloat(v50), asfloat(v50))); // 04d54
        if (ex) v25 = vcc ? v49 : v25; // 04d58
        if (ex) v38 = v24; // 04d5c
        if (ex) v43 = vcc ? v48 : v27; // 04d60
        if (ex) v27 = vcc ? v47 : v42; // 04d64
        if (ex) v32 = asuint(fmad(asfloat(v32), asfloat(v51), 1.0f)); // 04d68
        if (ex) v25 = asuint(fadd(0.5f, asfloat(v25))); // 04d70
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v43))); // 04d74
        if (ex) v46 = asuint(rcp_(asfloat(v32))); // 04d78
        if (ex) v28 = asuint(mul_legacy(asfloat(s33), asfloat(v12))); // 04d7c
        if (ex) v44 = s25; // 04d80
        if (ex) v45 = s21; // 04d84
        scc = s35 != 0x0u; // 04d8c
        if (ex) v28 = asuint(fmad(asfloat(s32), asfloat(v11), asfloat(v28))); // 04d90
        if (ex) v42 = s29; // 04d94
        if (ex) v44 = m10 ? v44 : s24; // 04d98
        if (ex) v45 = m10 ? v45 : s20; // 04da0
        if (ex) v43 = asuint(mul_legacy(asfloat(v46), asfloat(v26))); // 04da8
        if (ex) v28 = asuint(fmad(asfloat(s34), asfloat(v10), asfloat(v28))); // 04dac
        if (ex) v32 = m10 ? v42 : s28; // 04db0
        if (ex) v42 = m12 ? s26 : v44; // 04db8
        if (ex) v44 = m12 ? s22 : v45; // 04dc0
        if (ex) v26 = asuint(mul_legacy(0.25f, asfloat(v35))); // 04dc8
        if (ex) v45 = asuint(saturate(fadd(asfloat(v28), 1.0f))); // 04dd0
        if (ex) v47 = m12 ? s30 : v32; // 04dd8
        if (ex) v42 = vcc ? s27 : v42; // 04de0
        if (ex) v32 = vcc ? s23 : v44; // 04de8
        m8 = ex && (0.0f < asfloat(v28)); // 04df0
        if (ex) v44 = asuint(mul_legacy(asfloat(v45), asfloat(v52))); // 04df8
        if (ex) v45 = vcc ? s31 : v47; // 04dfc
        m40 = scc ? ex : false; // 04e04
        m14 = m14 && m8; scc = m14; // 04e08
        if (ex) v42 = asuint(fmad(asfloat(v44), asfloat(v42), asfloat(v32))); // 04e0c
        m14 = m16 && m14; scc = m14; // 04e14
        if (ex) v35 = asuint(vmin(asfloat(v42), asfloat(v45))); // 04e18
        if (ex) v42 = v32; // 04e1c
        if (ex) v27 = asuint(fmad(fneg(asfloat(v43)), asfloat(v33), asfloat(v27))); // 04e24
        { bool t = m14; m14 = ex; ex = ex && t; scc = ex; } // 04e2c
        if (ex) v28 = asuint(fsub(1.0f, abs(asfloat(v28)))); // 04e30
        if (ex) v28 = asuint(fmad(7.0f, asfloat(v28), 2.0f)); // 04e38
        if (ex) v38 = asuint(fadd(asfloat(v28), asfloat(v24))); // 04e44
        if (ex) v42 = asuint(mul_legacy(asfloat(v28), asfloat(v32))); // 04e48
        ex = m14; // 04e4c
        if (ex) v27 = asuint(fsub(asfloat(v27), asfloat(v42))); // 04e60
        if (ex) v28 = asuint(fsub(1.0f, asfloat(v8))); // 04e64
        if (ex) v27 = asuint(fmad(fneg(asfloat(v35)), asfloat(v38), asfloat(v27))); // 04e68
        if (ex) v28 = asuint(saturate(mul_legacy(1.33333337f, asfloat(v28)))); // 04e70
        { uint2 w = cbv_at(e_1_100, 192u); s16 = view_dword(w, 0u); s17 = view_dword(w, 1u); s18 = view_dword(w, 2u); s19 = view_dword(w, 3u); } // 04e80
        { uint2 w = cbv_at(e_0_860, 1852u); s42 = view_dword(w, 0u); } // 04e88
        { uint2 w = cbv_at(e_0_860, 1856u); s28 = view_dword(w, 0u); s29 = view_dword(w, 1u); s30 = view_dword(w, 2u); s31 = view_dword(w, 3u); } // 04e90
        if (ex) v35 = asuint(fsub(asfloat(v41), asfloat(s18))); // 04e9c
        s18 = s42 & 0x3u; scc = s18 != 0u; // 04ea0
        scc = s18 != 0x0u; // 04ea4
        m14 = ex && (asfloat(s31) > asfloat(v35)); // 04ea8
        m18 = scc ? ex : false; // 04eb0
        m14 = m14 && m18; scc = m14; // 04eb4
        { bool t = m14; m14 = ex; ex = ex && t; scc = ex; } // 04eb8
        j_05190 = j_05190 || (!ex); live = !(!ex); // 04ebc
    }
    if (live) {
        if (ex) v41 = s30; // 04ec8
        if (ex) v43 = s29; // 04ecc
        if (ex) v45 = s28; // 04ed0
        s18 = s42 & 0x8u; scc = s18 != 0u; // 04ed4
        scc = s18 != 0x0u; // 04ed8
        { uint2 w = cbv_at(e_0_860, 1840u); s32 = view_dword(w, 0u); s33 = view_dword(w, 1u); s34 = view_dword(w, 2u); s35 = view_dword(w, 3u); } // 04ee0
        if (ex) v38 = s34; // 04eec
        if (ex) v42 = s33; // 04ef0
        if (ex) v44 = s32; // 04ef4
        j_050b4 = j_050b4 || (!scc); live = !(!scc); // 04ef8
    }
    if (live) {
        if (ex) v42 = asuint(fsub(asfloat(v39), asfloat(s16))); // 04efc
        if (ex) v43 = asuint(fsub(asfloat(v40), asfloat(s17))); // 04f00
        s44 = 0x92u; // 04f0c
        s45 = 0xc00000u; // 04f10
        s46 = 0x14500000u; // 04f18
        s47 = 0x0u; // 04f20
        { uint2 w = cbv_at(e_0_8a0, 0u); s16 = view_dword(w, 0u); s17 = view_dword(w, 1u); s18 = view_dword(w, 2u); s19 = view_dword(w, 3u); s20 = view_dword(w, 4u); s21 = view_dword(w, 5u); s22 = view_dword(w, 6u); s23 = view_dword(w, 7u); } // 04f28
        if (ex) v40 = asuint(mul_legacy(asfloat(s22), 0.5f)); // 04f34
        if (ex) v41 = asuint(mul_legacy(asfloat(s23), 0.5f)); // 04f3c
        if (ex) v44 = asuint(fmad(-0.5f, asfloat(s22), asfloat(v42))); // 04f44
        if (ex) v45 = asuint(fmad(-0.5f, asfloat(s23), asfloat(v43))); // 04f4c
        if (ex) v38 = asuint(rcp_(asfloat(s22))); // 04f54
        if (ex) v44 = asuint(fsub(asfloat(v44), asfloat(s20))); // 04f58
        if (ex) v45 = asuint(fsub(asfloat(v45), asfloat(s21))); // 04f5c
        if (ex) v40 = asuint(rcp_(asfloat(v40))); // 04f60
        if (ex) v41 = asuint(rcp_(asfloat(v41))); // 04f64
        if (ex) v40 = asuint(saturate(mul_legacy(abs(asfloat(v44)), asfloat(v40)))); // 04f68
        if (ex) v39 = asuint(rcp_(asfloat(s23))); // 04f70
        if (ex) v41 = asuint(saturate(mul_legacy(abs(asfloat(v45)), asfloat(v41)))); // 04f74
        if (ex) v45 = asuint(rcp_(asfloat(s18))); // 04f7c
        if (ex) v46 = asuint(vmax(asfloat(v40), asfloat(v41))); // 04f80
        if (ex) v40 = asuint(fsub(asfloat(v42), asfloat(s20))); // 04f84
        if (ex) v41 = asuint(fsub(asfloat(v43), asfloat(s21))); // 04f88
        if (ex) v44 = asuint(rcp_(asfloat(s19))); // 04f94
        if (ex) v42 = asuint(fsub(asfloat(v42), asfloat(s16))); // 04f98
        if (ex) v47 = asuint(mul_legacy(asfloat(v40), asfloat(v38))); // 04f9c
        if (ex) v48 = asuint(fmad(fneg(asfloat(v41)), asfloat(v39), 1.0f)); // 04fa0
        if (ex) v43 = asuint(fsub(asfloat(v43), asfloat(s17))); // 04fa8
        if (ex) v49 = asuint(mul_legacy(asfloat(v42), asfloat(v45))); // 04fac
        if (ex) v46 = asuint(fadd(-0.8f, asfloat(v46))); // 04fb0
        if (ex) v50 = asuint(fmad(fneg(asfloat(v43)), asfloat(v44), 1.0f)); // 04fb8
        if (ex) v46 = asuint(saturate(mul_legacy(5.00000048f, asfloat(v46)))); // 04fc0
        if (ex) v51 = asuint(fadd(fmul(-2.0f, asfloat(v46)), 3.0f)); // 04fcc
        if (ex) v46 = asuint(mul_legacy(asfloat(v46), asfloat(v46))); // 04fd4
        if (ex) { float4 t = tex(e_0_4c0).SampleLevel(SAMPLER_00000092_00c00000_14500000_00000000, float2(asfloat(v47), asfloat(v48)), 0.0f); v38 = asuint(t.x); v39 = asuint(t.y); v40 = asuint(t.z); v41 = asuint(t.w); } // 04fdc
        if (ex) v46 = asuint(mul_legacy(asfloat(v46), asfloat(v51))); // 04ff4
        if (ex) { float4 t = tex(e_0_380).SampleLevel(SAMPLER_00000092_00c00000_14500000_00000000, float2(asfloat(v49), asfloat(v50)), 0.0f); v42 = asuint(t.x); v43 = asuint(t.y); v44 = asuint(t.z); v45 = asuint(t.w); } // 04ffc
        if (ex) v42 = asuint(fsub(asfloat(v42), asfloat(v38))); // 05018
        if (ex) v43 = asuint(fsub(asfloat(v43), asfloat(v39))); // 0501c
        if (ex) v44 = asuint(fsub(asfloat(v44), asfloat(v40))); // 05020
        if (ex) v45 = asuint(fsub(asfloat(v45), asfloat(v41))); // 05024
        if (ex) v51 = asuint(fmad(asfloat(v46), asfloat(v42), asfloat(v38))); // 05028
        if (ex) v52 = asuint(fmad(asfloat(v46), asfloat(v43), asfloat(v39))); // 05030
        if (ex) v53 = asuint(fmad(asfloat(v46), asfloat(v44), asfloat(v40))); // 05038
        if (ex) v54 = asuint(fmad(asfloat(v46), asfloat(v45), asfloat(v41))); // 05040
        if (ex) { float4 t = tex(e_0_720).SampleLevel(SAMPLER_00000092_00c00000_14500000_00000000, float2(asfloat(v47), asfloat(v48)), 0.0f); v38 = asuint(t.x); v39 = asuint(t.y); v40 = asuint(t.z); v41 = asuint(t.w); } // 0504c
        if (ex) { float4 t = tex(e_0_340).SampleLevel(SAMPLER_00000092_00c00000_14500000_00000000, float2(asfloat(v49), asfloat(v50)), 0.0f); v42 = asuint(t.x); v43 = asuint(t.y); v44 = asuint(t.z); v45 = asuint(t.w); } // 05068
        if (ex) v43 = asuint(fsub(asfloat(v43), asfloat(v39))); // 05078
        if (ex) v44 = asuint(fsub(asfloat(v44), asfloat(v40))); // 0507c
        if (ex) v45 = asuint(fsub(asfloat(v45), asfloat(v41))); // 05080
        if (ex) v42 = asuint(fsub(asfloat(v42), asfloat(v38))); // 05084
        if (ex) v39 = asuint(fmad(asfloat(v46), asfloat(v43), asfloat(v39))); // 05088
        if (ex) v40 = asuint(fmad(asfloat(v46), asfloat(v44), asfloat(v40))); // 0508c
        if (ex) v41 = asuint(fmad(asfloat(v46), asfloat(v45), asfloat(v41))); // 05090
        if (ex) v47 = asuint(fmad(asfloat(v46), asfloat(v42), asfloat(v38))); // 05094
        if (ex) v44 = asuint(mul_legacy(asfloat(v51), asfloat(v54))); // 0509c
        if (ex) v42 = asuint(mul_legacy(asfloat(v52), asfloat(v54))); // 050a0
        if (ex) v38 = asuint(mul_legacy(asfloat(v53), asfloat(v54))); // 050a4
        if (ex) v43 = asuint(mul_legacy(asfloat(v39), asfloat(v41))); // 050a8
        if (ex) v45 = asuint(mul_legacy(asfloat(v47), asfloat(v41))); // 050ac
        if (ex) v41 = asuint(mul_legacy(asfloat(v40), asfloat(v41))); // 050b0
    }
    live = live || j_050b4; // 050b4
    if (live) {
        s16 = s42 & 0x28u; scc = s16 != 0u; // 050b4
        scc = s16 == 0x28u; // 050b8
        j_050d8 = j_050d8 || (!scc); live = !(!scc); // 050bc
    }
    if (live) {
        if (ex) v44 = asuint(mul_legacy(asfloat(s32), asfloat(v44))); // 050c0
        if (ex) v42 = asuint(mul_legacy(asfloat(s33), asfloat(v42))); // 050c4
        if (ex) v38 = asuint(mul_legacy(asfloat(s34), asfloat(v38))); // 050c8
        if (ex) v45 = asuint(mul_legacy(asfloat(s28), asfloat(v45))); // 050cc
        if (ex) v43 = asuint(mul_legacy(asfloat(s29), asfloat(v43))); // 050d0
        if (ex) v41 = asuint(mul_legacy(asfloat(s30), asfloat(v41))); // 050d4
    }
    live = live || j_050d8; // 050d8
    if (live) {
        s16 = s42 & 0x10u; scc = s16 != 0u; // 050d8
        scc = s16 != 0x0u; // 050dc
        j_0512c = j_0512c || (!scc); live = !(!scc); // 050e0
    }
    if (live) {
        { uint2 w = cbv_at(e_0_860, 1792u); s16 = view_dword(w, 0u); s17 = view_dword(w, 1u); s18 = view_dword(w, 2u); s19 = view_dword(w, 3u); s20 = view_dword(w, 4u); s21 = view_dword(w, 5u); s22 = view_dword(w, 6u); s23 = view_dword(w, 7u); } // 050f0
        if (ex) v39 = asuint(fsub(asfloat(s16), asfloat(v44))); // 050fc
        if (ex) v40 = asuint(fsub(asfloat(s17), asfloat(v42))); // 05100
        if (ex) v46 = asuint(fsub(asfloat(s18), asfloat(v38))); // 05104
        if (ex) v47 = asuint(fsub(asfloat(s20), asfloat(v45))); // 05108
        if (ex) v48 = asuint(fsub(asfloat(s21), asfloat(v43))); // 0510c
        if (ex) v49 = asuint(fsub(asfloat(s22), asfloat(v41))); // 05110
        if (ex) v44 = asuint(fmad(asfloat(s19), asfloat(v39), asfloat(v44))); // 05114
        if (ex) v42 = asuint(fmad(asfloat(s19), asfloat(v40), asfloat(v42))); // 05118
        if (ex) v38 = asuint(fmad(asfloat(s19), asfloat(v46), asfloat(v38))); // 0511c
        if (ex) v45 = asuint(fmad(asfloat(s19), asfloat(v47), asfloat(v45))); // 05120
        if (ex) v43 = asuint(fmad(asfloat(s19), asfloat(v48), asfloat(v43))); // 05124
        if (ex) v41 = asuint(fmad(asfloat(s19), asfloat(v49), asfloat(v41))); // 05128
    }
    live = live || j_0512c; // 0512c
    if (live) {
        if (ex) v39 = asuint(pmax(0.0001f, fneg(asfloat(s70)))); // 05134
        if (ex) v40 = asuint(vmax(asfloat(v45), asfloat(v44))); // 05140
        if (ex) v42 = asuint(vmax(asfloat(v43), asfloat(v42))); // 05144
        if (ex) v38 = asuint(vmax(asfloat(v41), asfloat(v38))); // 05148
        if (ex) v35 = asuint(fsub(asfloat(s31), asfloat(v35))); // 0514c
        if (ex) v39 = asuint(rcp_(asfloat(v39))); // 05150
        if (ex) v40 = asuint(fadd(asfloat(v42), asfloat(v40))); // 05154
        if (ex) v38 = asuint(fadd(asfloat(v40), asfloat(v38))); // 05158
        if (ex) v35 = asuint(mul_legacy(asfloat(v35), asfloat(v39))); // 0515c
        if (ex) v38 = asuint(mul_legacy(-1.442695f, asfloat(v38))); // 05160
        { uint2 w = cbv_at(e_1_e0, 76u); s16 = view_dword(w, 0u); } // 0516c
        if (ex) v35 = asuint(max_zero(asfloat(v35))); // 05174
        if (ex) v35 = asuint(mul_legacy(asfloat(v38), asfloat(v35))); // 05178
        if (ex) v35 = asuint(mul_legacy(asfloat(s16), asfloat(v35))); // 05180
        if (ex) v35 = asuint(exp2_(asfloat(v35))); // 05184
        if (ex) v35 = asuint(fsub(1.0f, asfloat(v35))); // 05188
        if (ex) v28 = asuint(vmax(asfloat(v28), asfloat(v35))); // 0518c
    }
    live = live || j_05190; // 05190
    if (live) {
        ex = m14; // 05190
        { s16 = c_1_e0_80_0; s17 = c_1_e0_80_1; s18 = c_1_e0_80_2; s19 = c_1_e0_80_3; s20 = c_1_e0_80_4; s21 = c_1_e0_80_5; s22 = c_1_e0_80_6; s23 = c_1_e0_80_7; } // 0519c
        if (ex) v28 = asuint(saturate(pmax(asfloat(v28), asfloat(v28)))); // 051a4
        if (ex) v39 = 0x8u & v13; // 051ac
        { uint2 w = cbv_at(e_1_e0, 112u); s24 = view_dword(w, 0u); s25 = view_dword(w, 1u); s26 = view_dword(w, 2u); s27 = view_dword(w, 3u); } // 051b4
        if (ex) v30 = m10 ? s21 : v30; // 051bc
        if (ex) v28 = asuint(fmad(asfloat(s17), asfloat(v28), asfloat(s16))); // 051c4
        if (ex) v30 = m12 ? s22 : v30; // 051cc
        if (ex) v38 = vcc ? s23 : v30; // 051d4
        if (ex) v30 = s24; // 051e0
        if (ex) v30 = m10 ? s25 : v30; // 051e4
        m10 = ex; // 051ec
        if (ex) v30 = m12 ? s26 : v30; // 051f0
        if (ex) v30 = vcc ? s27 : v30; // 051f8
        if (ex) v35 = asuint(mul_legacy(asfloat(v28), asfloat(v30))); // 05200
        if (ex) v28 = 0x3f800000u; // 05204
        ex = ex && (0x0u == v39); // 05208
        j_0522c = j_0522c || (!ex); live = !(!ex); // 0520c
    }
    if (live) {
        if (ex) { float4 t = tex(e_0_760).Load(int3(uint2(v36, v37), 0)); v28 = asuint(t.x); } // 05220
    }
    live = live || j_0522c; // 0522c
    if (live) {
        ex = m10; // 0522c
        if (ex) v30 = 0x0u; // 05230
        m10 = ex; // 05234
        ex = ex && (0.0f < asfloat(v28)); // 0523c
        j_05268 = j_05268 || (!ex); live = !(!ex); // 05240
    }
    if (live) {
        { s12 = c_1_e0_80_0; s13 = c_1_e0_80_1; s14 = c_1_e0_80_2; s15 = c_1_e0_80_3; s16 = c_1_e0_80_4; s17 = c_1_e0_80_5; s18 = c_1_e0_80_6; s19 = c_1_e0_80_7; } // 05244
        if (ex) v30 = asuint(fadd(asfloat(s14), -1.0f)); // 05250
        if (ex) v30 = asuint(fmad(asfloat(v30), asfloat(v28), 1.0f)); // 05258
        if (ex) v38 = asuint(mul_legacy(asfloat(v30), asfloat(v38))); // 05260
        if (ex) v30 = v28; // 05264
    }
    live = live || j_05268; // 05268
    if (live) {
        ex = m10; // 05268
        s20 = 0x92u; // 05274
        s21 = 0xc00000u; // 05278
        s22 = 0x14000000u; // 05280
        s23 = 0x0u; // 05284
        m10 = ex && (2.0f > asfloat(v38)); // 05288
        m10 = vcc || m10; scc = m10; // 05290
        vcc = ex && m40; scc = vcc; // 05294
        if (ex) v39 = m10 ? 0x1u : 0x0u; // 05298
        if (ex) { float4 t = tex(e_0_420).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v25), asfloat(v26)), 0.0f); v28 = asuint(t.x); } // 052a4
        j_0532c = j_0532c || (!vcc); live = !(!vcc); // 052b0
    }
    if (live) {
        if (ex) v36 = 0xffffffffu; // 052b4
        m10 = m10 != true; scc = m10; // 052b8
        { bool t = m10; m24 = ex; ex = ex && t; scc = ex; } // 052bc
        j_0531c = j_0531c || (!ex); live = !(!ex); // 052c0
    }
    if (live) {
        s20 = 0x92u; // 052cc
        s21 = 0xc00000u; // 052d0
        s22 = 0x14000000u; // 052d8
        s23 = 0x0u; // 052dc
        if (ex) { float4 t = tex(e_0_520).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v25), asfloat(v26)), 0.0f); v36 = asuint(t.x); v37 = asuint(t.y); } // 052e4
        if (ex) v36 = asuint(fsub(asfloat(v27), asfloat(v36))); // 052f4
        if (ex) v33 = asuint(fmad(0.5f, asfloat(v33), asfloat(v37))); // 052f8
        if (ex) v36 = asuint(mul_legacy(asfloat(v36), asfloat(v35))); // 05300
        vcc = ex && (asfloat(v27) > asfloat(v33)); // 05304
        m10 = ex && (!(2.0f < asfloat(v36))); // 05308
        m10 = m10 || vcc; scc = m10; // 05310
        if (ex) v36 = m10 ? 0xffffffffu : 0x0u; // 05314
    }
    live = live || j_0531c; // 0531c
    if (live) {
        ex = m24; // 0531c
        vcc = ex && (0xffffffffu == v36); // 05320
        if (ex) v39 = vcc ? 0x1u : 0x0u; // 05324
    }
    live = live || j_0532c; // 0532c
    if (live) {
        if (ex) v33 = asuint(fadd(asfloat(v29), asfloat(v29))); // 05338
        if (ex) v36 = asuint(mul_legacy(0.5f, asfloat(v31))); // 0533c
        if (ex) v37 = asuint(mul_legacy(0.25f, asfloat(v29))); // 05340
        if (ex) v41 = asuint(mul_legacy(0.5f, asfloat(v29))); // 05348
        if (ex) v42 = asuint(mul_legacy(-0.125f, asfloat(v31))); // 0534c
        if (ex) v33 = asuint(fmad(asfloat(s54), asfloat(v33), asfloat(v25))); // 05354
        if (ex) v36 = asuint(fmad(asfloat(s55), asfloat(v36), asfloat(v26))); // 0535c
        if (ex) v40 = asuint(fmad(asfloat(s54), fneg(asfloat(v31)), asfloat(v25))); // 05364
        if (ex) v37 = asuint(fmad(asfloat(s55), asfloat(v37), asfloat(v26))); // 0536c
        s20 = 0x3092u; // 05374
        s21 = 0xc00000u; // 05378
        s22 = 0x18500000u; // 05380
        s23 = 0x0u; // 05388
        if (ex) v41 = asuint(fmad(asfloat(s54), asfloat(v41), asfloat(v25))); // 0538c
        if (ex) v42 = asuint(fmad(asfloat(s55), asfloat(v42), asfloat(v26))); // 05394
        m44 = ex; // 0539c
        if (ex) { float4 t = float4(tex(e_0_360).SampleCmpLevelZero(SAMPLER_00003092_00c00000_18500000_00000000, float2(asfloat(v33), asfloat(v36)), asfloat(v27)), 0.0f, 0.0f, 0.0f); v33 = asuint(t.x); } // 053a4
        if (ex) { float4 t = float4(tex(e_0_360).SampleCmpLevelZero(SAMPLER_00003092_00c00000_18500000_00000000, float2(asfloat(v40), asfloat(v37)), asfloat(v27)), 0.0f, 0.0f, 0.0f); v36 = asuint(t.x); } // 053b0
        if (ex) { float4 t = float4(tex(e_0_360).SampleCmpLevelZero(SAMPLER_00003092_00c00000_18500000_00000000, float2(asfloat(v41), asfloat(v42)), asfloat(v27)), 0.0f, 0.0f, 0.0f); v37 = asuint(t.x); } // 053bc
        if (ex) v33 = asuint(fadd(asfloat(v33), asfloat(v36))); // 053cc
        if (ex) v36 = asuint(fadd(asfloat(v33), asfloat(v37))); // 053d4
        if (ex) v37 = 0x0u; // 053d8
        if (ex) v33 = asuint(mul_legacy(0.333333343f, asfloat(v36))); // 053dc
        ex = ex && (0x0u == v39); // 053e4
        j_05bf0 = j_05bf0 || (!ex); live = !(!ex); // 053e8
    }
    if (live) {
        vcc = ex && (0.0001f <= asfloat(v33)); // 053ec
        if (ex) v39 = 0x0u; // 053f4
        m10 = m8 != true; scc = m10; // 053f8
        m10 = m10 || vcc; scc = m10; // 053fc
        { bool t = m10; m46 = ex; ex = ex && t; scc = ex; } // 05400
        j_05be4 = j_05be4 || (!ex); live = !(!ex); // 05404
    }
    if (live) {
        if (ex) v37 = asuint(fmul(fmad(asfloat(v30), 0.5f, 0.5f), 2.0f)); // 05408
        if (ex) v29 = asuint(mul_legacy(asfloat(v38), asfloat(v29))); // 05410
        if (ex) v39 = asuint(rcp_(asfloat(v38))); // 05414
        if (ex) v31 = asuint(mul_legacy(asfloat(v38), asfloat(v31))); // 05418
        if (ex) v37 = asuint(mul_legacy(asfloat(v38), asfloat(v37))); // 05424
        if (ex) v38 = asuint(mul_legacy(asfloat(s54), asfloat(v29))); // 05428
        if (ex) v29 = asuint(mul_legacy(asfloat(v29), asfloat(v55))); // 0542c
        if (ex) v42 = v25; // 05430
        s40 = 0x92u; // 05434
        if (ex) v32 = asuint(mul_legacy(asfloat(v37), asfloat(v32))); // 05438
        if (ex) v37 = asuint(mul_legacy(asfloat(s54), asfloat(v31))); // 0543c
        if (ex) v40 = asuint(mul_legacy(0.965925813f, asfloat(v38))); // 05440
        if (ex) v31 = asuint(mul_legacy(asfloat(v31), asfloat(v55))); // 05448
        s41 = 0xc00000u; // 0544c
        s42 = 0x14000000u; // 05454
        s43 = 0x0u; // 05458
        if (ex) v40 = asuint(fmad(0.258819073f, asfloat(v37), fneg(asfloat(v40)))); // 0545c
        if (ex) v41 = asuint(mul_legacy(0.965925813f, asfloat(v31))); // 05468
        if (ex) v43 = asuint(mul_legacy(0.70710665f, asfloat(v29))); // 05470
        if (ex) v44 = v25; // 05478
        if (ex) v42 = asuint(fmad(0.0441941731f, asfloat(v40), asfloat(v42))); // 0547c
        if (ex) v41 = asuint(fmad(0.258819073f, asfloat(v29), asfloat(v41))); // 05484
        if (ex) v40 = v26; // 0548c
        if (ex) v43 = asuint(fmad(-0.707106888f, asfloat(v31), fneg(asfloat(v43)))); // 05490
        if (ex) v40 = asuint(fmad(0.0441941731f, asfloat(v41), asfloat(v40))); // 0549c
        if (ex) v41 = v27; // 054a4
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v42), asfloat(v40)), 0.0f); v40 = asuint(t.x); } // 054ac
        if (ex) v42 = asuint(mul_legacy(0.70710665f, asfloat(v37))); // 054b8
        if (ex) v41 = asuint(fmad(-0.0441941731f, asfloat(v32), asfloat(v41))); // 054c0
        if (ex) v42 = asuint(fmad(0.707106888f, asfloat(v38), fneg(asfloat(v42)))); // 054c8
        if (ex) v44 = asuint(fmad(0.0950907245f, asfloat(v42), asfloat(v44))); // 054d4
        if (ex) v42 = v26; // 054dc
        if (ex) v42 = asuint(fmad(0.0950907245f, asfloat(v43), asfloat(v42))); // 054e0
        if (ex) v43 = v27; // 054e8
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v44), asfloat(v42)), 0.0f); v42 = asuint(t.x); } // 054ec
        if (ex) v43 = asuint(fmad(-0.0950907245f, asfloat(v32), asfloat(v43))); // 054f8
        if (ex) v44 = v25; // 05500
        vcc = ex && (asfloat(v41) > asfloat(v40)); // 05508
        if (ex) v41 = vcc ? 0x3f74afb1u : 0x0u; // 0550c
        if (ex) v40 = asuint(mul_legacy(asfloat(v41), asfloat(v40))); // 05518
        m10 = ex && (asfloat(v43) > asfloat(v42)); // 05520
        if (ex) v43 = m10 ? 0x3f67a822u : 0x0u; // 05528
        if (ex) v40 = asuint(fmad(asfloat(v43), asfloat(v42), asfloat(v40))); // 05534
        if (ex) v42 = asuint(mul_legacy(0.258819163f, asfloat(v38))); // 05538
        if (ex) v41 = asuint(fadd(asfloat(v43), asfloat(v41))); // 05540
        if (ex) v43 = asuint(mul_legacy(0.258819163f, asfloat(v31))); // 05544
        if (ex) v42 = asuint(fmad(0.965925813f, asfloat(v37), fneg(asfloat(v42)))); // 0554c
        if (ex) v43 = asuint(fmad(0.965925813f, asfloat(v29), asfloat(v43))); // 05558
        if (ex) v44 = asuint(fmad(0.157518f, asfloat(v42), asfloat(v44))); // 05560
        if (ex) v42 = v26; // 05568
        if (ex) v42 = asuint(fmad(0.157518f, asfloat(v43), asfloat(v42))); // 0556c
        if (ex) v43 = v27; // 05574
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v44), asfloat(v42)), 0.0f); v42 = asuint(t.x); } // 05578
        if (ex) v43 = asuint(fmad(-0.157518f, asfloat(v32), asfloat(v43))); // 05584
        if (ex) v44 = v25; // 0558c
        m12 = ex && (asfloat(v43) > asfloat(v42)); // 05594
        if (ex) v43 = m12 ? 0x3f57ace6u : 0x0u; // 0559c
        if (ex) v40 = asuint(fmad(asfloat(v43), asfloat(v42), asfloat(v40))); // 055a8
        if (ex) v42 = asuint(mul_legacy(0.965925694f, asfloat(v37))); // 055ac
        if (ex) v41 = asuint(fadd(asfloat(v41), asfloat(v43))); // 055b4
        if (ex) v43 = asuint(mul_legacy(0.965925694f, asfloat(v29))); // 055b8
        if (ex) v42 = asuint(fmad(-0.258819431f, asfloat(v38), fneg(asfloat(v42)))); // 055c0
        if (ex) v43 = asuint(fmad(0.258819431f, asfloat(v31), fneg(asfloat(v43)))); // 055cc
        if (ex) v44 = asuint(fmad(0.229639664f, asfloat(v42), asfloat(v44))); // 055d8
        if (ex) v42 = v26; // 055e0
        if (ex) v42 = asuint(fmad(0.229639664f, asfloat(v43), asfloat(v42))); // 055e4
        if (ex) v43 = v27; // 055ec
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v44), asfloat(v42)), 0.0f); v42 = asuint(t.x); } // 055f0
        if (ex) v43 = asuint(fmad(-0.229639664f, asfloat(v32), asfloat(v43))); // 055fc
        if (ex) v44 = v25; // 05604
        m14 = ex && (asfloat(v43) > asfloat(v42)); // 0560c
        if (ex) v43 = m14 ? 0x3f453656u : 0x0u; // 05614
        if (ex) v40 = asuint(fmad(asfloat(v43), asfloat(v42), asfloat(v40))); // 05620
        if (ex) v42 = asuint(mul_legacy(0.707106769f, asfloat(v38))); // 05624
        if (ex) v41 = asuint(fadd(asfloat(v41), asfloat(v43))); // 0562c
        if (ex) v43 = asuint(mul_legacy(0.707106769f, asfloat(v31))); // 05630
        if (ex) v42 = asuint(fmad(0.707106829f, asfloat(v37), asfloat(v42))); // 05638
        if (ex) v43 = asuint(fmad(0.707106829f, asfloat(v29), fneg(asfloat(v43)))); // 05640
        if (ex) v44 = asuint(fmad(0.310293138f, asfloat(v42), asfloat(v44))); // 0564c
        if (ex) v42 = v26; // 05654
        if (ex) v42 = asuint(fmad(0.310293138f, asfloat(v43), asfloat(v42))); // 05658
        if (ex) v43 = v27; // 05660
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v44), asfloat(v42)), 0.0f); v42 = asuint(t.x); } // 05664
        if (ex) v43 = asuint(fmad(-0.310293138f, asfloat(v32), asfloat(v43))); // 05670
        if (ex) v44 = v25; // 05678
        m16 = ex && (asfloat(v43) > asfloat(v42)); // 05680
        if (ex) v43 = m16 ? 0x3f3090a1u : 0x0u; // 05688
        if (ex) v40 = asuint(fmad(asfloat(v43), asfloat(v42), asfloat(v40))); // 05694
        if (ex) v42 = asuint(mul_legacy(0.258819491f, asfloat(v37))); // 05698
        if (ex) v41 = asuint(fadd(asfloat(v41), asfloat(v43))); // 056a0
        if (ex) v43 = asuint(mul_legacy(0.258819491f, asfloat(v29))); // 056a4
        if (ex) v42 = asuint(fmad(-0.965925694f, asfloat(v38), fneg(asfloat(v42)))); // 056ac
        if (ex) v43 = asuint(fmad(0.965925694f, asfloat(v31), fneg(asfloat(v43)))); // 056b8
        if (ex) v44 = asuint(fmad(0.398655891f, asfloat(v42), asfloat(v44))); // 056c4
        if (ex) v42 = v26; // 056cc
        if (ex) v42 = asuint(fmad(0.398655891f, asfloat(v43), asfloat(v42))); // 056d0
        if (ex) v43 = v27; // 056d8
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v44), asfloat(v42)), 0.0f); v42 = asuint(t.x); } // 056dc
        if (ex) v43 = asuint(fmad(-0.398655891f, asfloat(v32), asfloat(v43))); // 056e8
        if (ex) v44 = v25; // 056f0
        m18 = ex && (asfloat(v43) > asfloat(v42)); // 056f8
        if (ex) v43 = m18 ? 0x3f19f1b0u : 0x0u; // 05700
        if (ex) v40 = asuint(fmad(asfloat(v43), asfloat(v42), asfloat(v40))); // 0570c
        if (ex) v42 = asuint(mul_legacy(0.258817255f, asfloat(v37))); // 05710
        if (ex) v41 = asuint(fadd(asfloat(v41), asfloat(v43))); // 05718
        if (ex) v43 = asuint(mul_legacy(0.258817255f, asfloat(v29))); // 0571c
        if (ex) v42 = asuint(fmad(0.96592629f, asfloat(v38), fneg(asfloat(v42)))); // 05724
        if (ex) v43 = asuint(fmad(-0.96592629f, asfloat(v31), fneg(asfloat(v43)))); // 05730
        if (ex) v44 = asuint(fmad(0.494105875f, asfloat(v42), asfloat(v44))); // 0573c
        if (ex) v42 = v26; // 05744
        if (ex) v42 = asuint(fmad(0.494105875f, asfloat(v43), asfloat(v42))); // 05748
        if (ex) v43 = v27; // 05750
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v44), asfloat(v42)), 0.0f); v42 = asuint(t.x); } // 05754
        if (ex) v43 = asuint(fmad(-0.494105875f, asfloat(v32), asfloat(v43))); // 05760
        if (ex) v44 = v25; // 05768
        m20 = ex && (asfloat(v43) > asfloat(v42)); // 05770
        if (ex) v43 = m20 ? 0x3f018247u : 0x0u; // 05778
        if (ex) v40 = asuint(fmad(asfloat(v43), asfloat(v42), asfloat(v40))); // 05784
        if (ex) v42 = asuint(mul_legacy(0.707107067f, asfloat(v38))); // 05788
        if (ex) v41 = asuint(fadd(asfloat(v41), asfloat(v43))); // 05790
        if (ex) v43 = asuint(mul_legacy(0.707107067f, asfloat(v31))); // 05794
        if (ex) v42 = asuint(fmad(0.707106531f, asfloat(v37), fneg(asfloat(v42)))); // 0579c
        if (ex) v43 = asuint(fmad(0.707106531f, asfloat(v29), asfloat(v43))); // 057a8
        if (ex) v44 = asuint(fmad(0.596151292f, asfloat(v42), asfloat(v44))); // 057b0
        if (ex) v42 = v26; // 057b8
        if (ex) v42 = asuint(fmad(0.596151292f, asfloat(v43), asfloat(v42))); // 057bc
        if (ex) v43 = v27; // 057c4
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v44), asfloat(v42)), 0.0f); v42 = asuint(t.x); } // 057c8
        if (ex) v43 = asuint(fmad(-0.596151292f, asfloat(v32), asfloat(v43))); // 057d4
        if (ex) v44 = v25; // 057dc
        m22 = ex && (asfloat(v43) > asfloat(v42)); // 057e4
        if (ex) v43 = m22 ? 0x3ecec542u : 0x0u; // 057ec
        if (ex) v40 = asuint(fmad(asfloat(v43), asfloat(v42), asfloat(v40))); // 057f8
        if (ex) v42 = asuint(mul_legacy(0.965925634f, asfloat(v37))); // 057fc
        if (ex) v41 = asuint(fadd(asfloat(v41), asfloat(v43))); // 05804
        if (ex) v43 = asuint(mul_legacy(0.965925634f, asfloat(v29))); // 05808
        if (ex) v42 = asuint(fmad(0.258819818f, asfloat(v38), fneg(asfloat(v42)))); // 05810
        if (ex) v43 = asuint(fmad(-0.258819818f, asfloat(v31), fneg(asfloat(v43)))); // 0581c
        if (ex) v44 = asuint(fmad(0.704390585f, asfloat(v42), asfloat(v44))); // 05828
        if (ex) v42 = v26; // 05830
        if (ex) v42 = asuint(fmad(0.704390585f, asfloat(v43), asfloat(v42))); // 05834
        if (ex) v43 = v27; // 0583c
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v44), asfloat(v42)), 0.0f); v42 = asuint(t.x); } // 05840
        if (ex) v43 = asuint(fmad(-0.704390585f, asfloat(v32), asfloat(v43))); // 0584c
        if (ex) v44 = v25; // 05854
        m24 = ex && (asfloat(v43) > asfloat(v42)); // 0585c
        if (ex) v43 = m24 ? 0x3e975a1eu : 0x0u; // 05864
        if (ex) v40 = asuint(fmad(asfloat(v43), asfloat(v42), asfloat(v40))); // 05870
        if (ex) v42 = asuint(mul_legacy(0.258816f, asfloat(v38))); // 05874
        if (ex) v41 = asuint(fadd(asfloat(v41), asfloat(v43))); // 0587c
        if (ex) v43 = asuint(mul_legacy(0.258816f, asfloat(v31))); // 05880
        if (ex) v42 = asuint(fmad(0.965926647f, asfloat(v37), asfloat(v42))); // 05888
        if (ex) v43 = asuint(fmad(0.965926647f, asfloat(v29), fneg(asfloat(v43)))); // 05890
        if (ex) v44 = asuint(fmad(0.818487585f, asfloat(v42), asfloat(v44))); // 0589c
        if (ex) v42 = v26; // 058a4
        if (ex) v42 = asuint(fmad(0.818487585f, asfloat(v43), asfloat(v42))); // 058a8
        if (ex) v43 = v27; // 058b0
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v44), asfloat(v42)), 0.0f); v42 = asuint(t.x); } // 058b4
        if (ex) v43 = asuint(fmad(-0.818487585f, asfloat(v32), asfloat(v43))); // 058c0
        if (ex) v44 = v25; // 058c8
        m26 = ex && (asfloat(v43) > asfloat(v42)); // 058d0
        if (ex) v43 = m26 ? 0x3e39de64u : 0x0u; // 058d8
        if (ex) v40 = asuint(fmad(asfloat(v43), asfloat(v42), asfloat(v40))); // 058e4
        if (ex) v42 = asuint(mul_legacy(0.707107961f, asfloat(v37))); // 058e8
        if (ex) v41 = asuint(fadd(asfloat(v41), asfloat(v43))); // 058f0
        if (ex) v43 = asuint(mul_legacy(0.707107961f, asfloat(v29))); // 058f4
        if (ex) v42 = asuint(fmad(-0.707105637f, asfloat(v38), fneg(asfloat(v42)))); // 058fc
        if (ex) v38 = asuint(mul_legacy(0.965925753f, asfloat(v38))); // 05908
        if (ex) v43 = asuint(fmad(0.707105637f, asfloat(v31), fneg(asfloat(v43)))); // 05910
        if (ex) v31 = asuint(mul_legacy(0.965925753f, asfloat(v31))); // 0591c
        if (ex) v44 = asuint(fmad(0.938155591f, asfloat(v42), asfloat(v44))); // 05924
        if (ex) v42 = v26; // 0592c
        if (ex) v38 = asuint(fmad(0.258819222f, asfloat(v37), asfloat(v38))); // 05930
        if (ex) v29 = asuint(fmad(0.258819222f, asfloat(v29), fneg(asfloat(v31)))); // 05938
        if (ex) v31 = v25; // 05944
        if (ex) v37 = v26; // 05948
        if (ex) v42 = asuint(fmad(0.938155591f, asfloat(v43), asfloat(v42))); // 0594c
        if (ex) v43 = v27; // 05954
        if (ex) v31 = asuint(fmad(1.06314647f, asfloat(v38), asfloat(v31))); // 05958
        if (ex) v37 = asuint(fmad(1.06314647f, asfloat(v29), asfloat(v37))); // 05960
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v44), asfloat(v42)), 0.0f); v42 = asuint(t.x); } // 05968
        if (ex) v43 = asuint(fmad(-0.938155591f, asfloat(v32), asfloat(v43))); // 05974
        if (ex) { float4 t = tex(e_0_360).SampleLevel(SAMPLER_00000092_00c00000_14000000_00000000, float2(asfloat(v31), asfloat(v37)), 0.0f); v29 = asuint(t.x); } // 0597c
        if (ex) v31 = v27; // 05988
        if (ex) v31 = asuint(fmad(-1.06314647f, asfloat(v32), asfloat(v31))); // 0598c
        m28 = ex && (asfloat(v43) > asfloat(v42)); // 05998
        m30 = ex && (asfloat(v31) > asfloat(v29)); // 059a4
        if (ex) v43 = m28 ? 0x3d7d5090u : 0x0u; // 059ac
        if (ex) v31 = m30 ? 0xbd8152f0u : 0x0u; // 059b8
        if (ex) v40 = asuint(fmad(asfloat(v43), asfloat(v42), asfloat(v40))); // 059c4
        if (ex) v41 = asuint(fadd(asfloat(v41), asfloat(v43))); // 059c8
        if (ex) v40 = asuint(fmad(asfloat(v31), asfloat(v29), asfloat(v40))); // 059cc
        if (ex) v29 = asuint(fadd(asfloat(v41), asfloat(v31))); // 059d0
        if (ex) v31 = asuint(pmax(0.000010f, asfloat(v29))); // 059d4
        m32 = ex && ((0.0f < asfloat(v29)) || (0.0f > asfloat(v29))); // 059dc
        if (ex) v31 = asuint(rcp_(asfloat(v31))); // 059e4
        if (ex) v31 = asuint(fmad(asfloat(v31), fneg(asfloat(v40)), asfloat(v27))); // 059e8
        if (ex) v31 = asuint(mul_legacy(asfloat(v31), asfloat(v35))); // 059f0
        if (ex) v35 = asuint(mul_legacy(0.000325520843f, asfloat(v36))); // 059f4
        if (ex) v29 = m32 ? v31 : 0x0u; // 059fc
        if (ex) v35 = m8 ? 0x3a800000u : v35; // 05a04
        if (ex) v29 = asuint(saturate(mul_legacy(asfloat(v29), asfloat(v39)))); // 05a10
        if (ex) v29 = asuint(pmax(0.031250f, asfloat(v29))); // 05a18
        if (ex) v31 = asuint(mul_legacy(asfloat(v29), asfloat(v29))); // 05a20
        if (ex) v29 = asuint(saturate(mul_legacy(3.0f, asfloat(v29)))); // 05a24
        if (ex) v36 = asuint(pmin(0.00195312488f, asfloat(v31))); // 05a30
        if (ex) v32 = asuint(rcp_(asfloat(v31))); // 05a38
        if (ex) v29 = asuint(mul_legacy(asfloat(v29), asfloat(v30))); // 05a3c
        if (ex) v36 = asuint(saturate(fadd(-0.0009765625f, asfloat(v36)))); // 05a40
        if (ex) v36 = vcc ? 0x0u : v36; // 05a4c
        if (ex) v35 = asuint(fadd(asfloat(v36), asfloat(v35))); // 05a54
        if (ex) v36 = asuint(pmin(0.00904224627f, asfloat(v31))); // 05a58
        if (ex) v36 = asuint(saturate(fadd(-0.00195312488f, asfloat(v36)))); // 05a60
        if (ex) v36 = m10 ? 0x0u : v36; // 05a6c
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v36))); // 05a74
        if (ex) v36 = asuint(pmin(0.0248119198f, asfloat(v31))); // 05a78
        if (ex) v36 = asuint(saturate(fadd(-0.00904224627f, asfloat(v36)))); // 05a80
        if (ex) v36 = m12 ? 0x0u : v36; // 05a8c
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v36))); // 05a94
        if (ex) v36 = asuint(pmin(0.052734375f, asfloat(v31))); // 05a98
        if (ex) v36 = asuint(saturate(fadd(-0.0248119198f, asfloat(v36)))); // 05aa0
        if (ex) v36 = m14 ? 0x0u : v36; // 05aac
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v36))); // 05ab4
        if (ex) v36 = asuint(pmin(0.0962818339f, asfloat(v31))); // 05ab8
        if (ex) v36 = asuint(saturate(fadd(-0.052734375f, asfloat(v36)))); // 05ac0
        if (ex) v36 = m16 ? 0x0u : v36; // 05acc
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v36))); // 05ad4
        if (ex) v36 = asuint(pmin(0.158926517f, asfloat(v31))); // 05ad8
        if (ex) v36 = asuint(saturate(fadd(-0.0962818339f, asfloat(v36)))); // 05ae0
        if (ex) v36 = m18 ? 0x0u : v36; // 05aec
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v36))); // 05af4
        if (ex) v36 = asuint(pmin(0.24414061f, asfloat(v31))); // 05af8
        if (ex) v36 = asuint(saturate(fadd(-0.158926517f, asfloat(v36)))); // 05b00
        if (ex) v36 = m20 ? 0x0u : v36; // 05b0c
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v36))); // 05b14
        if (ex) v36 = asuint(pmin(0.35539636f, asfloat(v31))); // 05b18
        if (ex) v36 = asuint(saturate(fadd(-0.24414061f, asfloat(v36)))); // 05b20
        if (ex) v36 = m22 ? 0x0u : v36; // 05b2c
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v36))); // 05b34
        if (ex) v36 = asuint(pmin(0.49616611f, asfloat(v31))); // 05b38
        if (ex) v36 = asuint(saturate(fadd(-0.35539636f, asfloat(v36)))); // 05b40
        if (ex) v36 = m24 ? 0x0u : v36; // 05b4c
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v36))); // 05b54
        if (ex) v36 = asuint(pmin(0.669921935f, asfloat(v31))); // 05b58
        if (ex) v36 = asuint(saturate(fadd(-0.49616611f, asfloat(v36)))); // 05b60
        if (ex) v36 = m26 ? 0x0u : v36; // 05b6c
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v36))); // 05b74
        if (ex) v36 = asuint(pmin(0.880135894f, asfloat(v31))); // 05b78
        if (ex) v31 = asuint(pmin(1.13028038f, asfloat(v31))); // 05b80
        if (ex) v36 = asuint(saturate(fadd(-0.669921935f, asfloat(v36)))); // 05b88
        if (ex) v31 = asuint(saturate(fadd(-0.880135894f, asfloat(v31)))); // 05b94
        if (ex) v36 = m28 ? 0x0u : v36; // 05ba0
        if (ex) v31 = m30 ? 0x0u : v31; // 05ba8
        if (ex) v35 = asuint(fadd(asfloat(v35), asfloat(v36))); // 05bb0
        if (ex) v31 = asuint(fadd(asfloat(v35), asfloat(v31))); // 05bb4
        if (ex) v31 = asuint(mul_legacy(asfloat(v31), asfloat(v32))); // 05bb8
        if (ex) v32 = asuint(mul_legacy(asfloat(v31), asfloat(v33))); // 05bbc
        if (ex) v31 = m8 ? v32 : v31; // 05bc0
        if (ex) v39 = asuint(mul_legacy(asfloat(v31), asfloat(v31))); // 05bc8
        if (ex) v30 = asuint(fmad(asfloat(v31), -2.0f, 3.0f)); // 05bcc
        if (ex) v30 = asuint(fmad(asfloat(v39), asfloat(v30), fneg(asfloat(v39)))); // 05bd8
        if (ex) v39 = asuint(fmad(asfloat(v29), asfloat(v30), asfloat(v39))); // 05be0
    }
    live = live || j_05be4; // 05be4
    if (live) {
        ex = m46; // 05be4
        if (ex) v37 = 0x1u; // 05be8
        if (ex) v33 = v39; // 05bec
    }
    live = live || j_05bf0; // 05bf0
    if (live) {
        ex = m44; // 05bf0
        if (ex) v29 = 0x3f800000u; // 05bf4
        m20 = ex; // 05bf8
        if (ex) v30 = v29; // 05bfc
        if (ex) v31 = v29; // 05c00
        ex = ex && (asfloat(v28) < asfloat(v27)); // 05c04
        j_05c3c = j_05c3c || (!ex); live = !(!ex); // 05c08
    }
    if (live) {
        s16 = 0x92u; // 05c14
        s17 = 0xc00000u; // 05c18
        s18 = 0x14500000u; // 05c20
        s19 = 0x0u; // 05c28
        if (ex) { float4 t = tex(e_0_3e0).SampleLevel(SAMPLER_00000092_00c00000_14500000_00000000, float2(asfloat(v25), asfloat(v26)), 0.0f); v29 = asuint(t.x); v30 = asuint(t.y); v31 = asuint(t.z); } // 05c30
    }
    live = live || j_05c3c; // 05c3c
    if (live) {
        ex = m20; // 05c3c
        if (ex) v25 = 0x3f800000u; // 05c40
        if (ex) v26 = 0x0u; // 05c44
        vcc = ex && m62; scc = vcc; // 05c48
        j_05c9c = j_05c9c || (!vcc); live = !(!vcc); // 05c4c
    }
    if (live) {
        if (ex) v3 = asuint(vmin(vmin(asfloat(v3), asfloat(v4)), asfloat(v5))); // 05c50
        if (ex) v4 = uint(int(asfloat(s49))); // 05c58
        if (ex) v3 = asuint(pmin(1.0f, asfloat(v3))); // 05c5c
        s8 = v4; // v_readfirstlane: this lane // 05c60
        if (ex) v4 = asuint(vmin(asfloat(v3), asfloat(v6))); // 05c64
        scc = s8 == 0x3u; // 05c68
        m8 = scc ? ex : false; // 05c6c
        if (ex) v3 = m8 ? v3 : v4; // 05c70
        s8 = 0x41855556u; // 05c78
        if (ex) v4 = asuint(saturate(fmad(asfloat(v3), asfloat(s8), -7.0f))); // 05c80
        if (ex) v25 = asuint(saturate(fmad(asfloat(v3), asfloat(s8), -6.0f))); // 05c8c
        if (ex) v26 = asuint(mul_legacy(asfloat(v4), asfloat(v4))); // 05c98
    }
    live = live || j_05c9c; // 05c9c
    if (live) {
        if (ex) v6 = asuint(saturate(fadd(asfloat(v26), asfloat(v33)))); // 05c9c
        if (ex) v27 = asuint(saturate(fadd(asfloat(v26), 1.0f))); // 05ca4
        if (ex) v4 = asuint(saturate(fadd(asfloat(v26), asfloat(v30)))); // 05cb0
        if (ex) v3 = asuint(saturate(fadd(asfloat(v26), asfloat(v29)))); // 05cb8
        if (ex) v5 = asuint(saturate(fadd(asfloat(v26), asfloat(v31)))); // 05cc0
        if (ex) v30 = asuint(mul_legacy(asfloat(v27), asfloat(v6))); // 05cc8
        j_05ce0 = j_05ce0 || (true); live = !(true); // 05ccc
    }
    live = live || j_05cd0; // 05cd0
    if (live) {
        if (ex) v25 = v30; // 05cd0
        if (ex) v5 = v3; // 05cd4
        if (ex) v4 = v3; // 05cd8
        if (ex) v37 = 0x0u; // 05cdc
    }
    live = live || j_05ce0; // 05ce0
    if (live) {
        vcc = ex && (0x0u != v37); // 05ce0
        if (ex) v6 = vcc ? 0xffffffffu : 0x0u; // 05ce4
        { bool t = m2; m2 = ex; ex = ex && t; scc = ex; } // 05cec
        j_05d3c = j_05d3c || (!ex); live = !(!ex); // 05cf0
    }
    if (live) {
        { s8 = c_1_0_272_0; s9 = c_1_0_272_1; s10 = c_1_0_272_2; s11 = c_1_0_272_3; } // 05d00
        if (ex) v26 = asuint(mul_legacy(asfloat(s9), asfloat(v12))); // 05d0c
        if (ex) v26 = asuint(fmad(asfloat(s8), asfloat(v11), asfloat(v26))); // 05d10
        if (ex) v26 = asuint(fmad(asfloat(s10), asfloat(v10), asfloat(v26))); // 05d14
        if (ex) v26 = asuint(saturate(mul_legacy(5.0f, asfloat(v26)))); // 05d18
        if (ex) v27 = asuint(fadd(fmul(-2.0f, asfloat(v26)), 3.0f)); // 05d24
        if (ex) v26 = asuint(mul_legacy(asfloat(v26), asfloat(v26))); // 05d2c
        if (ex) v26 = asuint(saturate(fmad(fneg(asfloat(v26)), asfloat(v27), 1.0f))); // 05d30
        if (ex) v30 = asuint(mul_legacy(asfloat(v26), asfloat(v30))); // 05d38
    }
    live = live || j_05d3c; // 05d3c
    if (live) {
        ex = m2; // 05d3c
        if (ex) v8 = asuint(mul_legacy(asfloat(v30), asfloat(v8))); // 05d40
        vcc = ex && (0.0001f < asfloat(v30)); // 05d44
        m24 = ex; // 05d4c
        if (ex) v8 = vcc ? v8 : v30; // 05d50
        ex = ex && (0.0001f < asfloat(v8)); // 05d54
        j_07d3c = j_07d3c || (!ex); live = !(!ex); // 05d5c
    }
    if (live) {
        if (ex) v25 = asuint(fsub(1.0f, asfloat(v25))); // 05d60
        vcc = ex && !m76; scc = vcc; // 05d64
        j_060f4 = j_060f4 || (!vcc); live = !(!vcc); // 05d68
    }
    if (live) {
        if (ex) v26 = m60 ? 0x0u : v25; // 05d74
        scc = s74 == 0x0u; // 05d7c
        j_060fc = j_060fc || (!scc); live = !(!scc); // 05d80
    }
    if (live) {
        { uint2 w = raw_const(e_0_140, sh_0_140, 1532u); s2 = view_dword(w, 0u); s3 = view_dword(w, 1u); } // 05d90
        if (ex) v27 = s2 + v22; // 05d9c
        if (ex) v28 = s3 + v21; // 05da0
        m2 = ex; // 05da4
        if (ex) v27 = asuint(float(v27)); // 05da8
        if (ex) v28 = asuint(float(v28)); // 05dac
        if (ex) v27 = asuint(mul_legacy(0.333333343f, asfloat(v27))); // 05db0
        if (ex) v28 = asuint(mul_legacy(0.333333343f, asfloat(v28))); // 05db8
        if (ex) v29 = asuint(fract_(asfloat(v27))); // 05dc0
        vcc = ex && (asfloat(v27) >= fneg(asfloat(v27))); // 05dc4
        if (ex) v27 = vcc ? asuint(asfloat(v29)) : asuint(fneg(asfloat(v29))); // 05dcc
        if (ex) v29 = asuint(fract_(asfloat(v28))); // 05dd4
        vcc = ex && (asfloat(v28) >= fneg(asfloat(v28))); // 05dd8
        if (ex) v27 = asuint(mul_legacy(3.0f, asfloat(v27))); // 05de0
        if (ex) v28 = vcc ? asuint(asfloat(v29)) : asuint(fneg(asfloat(v29))); // 05de8
        if (ex) v27 = asuint(fmad(9.0f, asfloat(v28), asfloat(v27))); // 05df0
        if (ex) v27 = uint(int(asfloat(v27))); // 05df8
        if (ex) v27 = s50 + v27; // 05dfc
        if (ex) v28 = mul_hi_u32(0x38e38e39u, v27); // 05e00
        if (ex) v28 = v28 >> (0x1u & 31u); // 05e0c
        if (ex) v28 = (v28 << (0x3u & 31u)) + v28; // 05e10
        if (ex) v28 = v27 - v28; // 05e18
        if (ex) v27 = 0x3f666666u; // 05e1c
        ex = ex && (0x0u != v28); // 05e24
        if (ex) v27 = (v28 << (0x2u & 31u)) + 0x1cu; // 05e28
        if (ex) v27 = 0x1cu & v27; // 05e30
        if (ex) v27 = bfe_u32(0x18476352u, v27, 0x4u); // 05e34
        if (ex) v27 = asuint(float(v27 & 0xffu)); // 05e40
        if (ex) v27 = asuint(mul_legacy(0.1f, asfloat(v27))); // 05e44
        ex = m2; // 05e4c
        if (ex) v28 = asuint(mul_legacy(0.5f, asfloat(v27))); // 05e50
        if (ex) v29 = asuint(float(v22)); // 05e54
        if (ex) v22 = v22 >> (0x1u & 31u); // 05e60
        if (ex) v28 = asuint(trunc_(asfloat(v28))); // 05e64
        if (ex) v31 = v29; // 05e68
        if (ex) v33 = v29; // 05e6c
        if (ex) v27 = asuint(fmad(asfloat(v27), 0.5f, fneg(asfloat(v28)))); // 05e70
        if (ex) v28 = asuint(float(v21)); // 05e78
        if (ex) v21 = v21 >> (0x1u & 31u); // 05e7c
        if (ex) v30 = asuint(sin_turns(asfloat(v27))); // 05e80
        if (ex) v32 = v28; // 05e84
        if (ex) v35 = v28; // 05e88
        if (ex) v27 = asuint(cos_turns(asfloat(v27))); // 05e8c
        if (ex) v33 = asuint(fmad(1.05f, asfloat(v30), asfloat(v33))); // 05e90
        if (ex) v32 = asuint(fmad(1.05f, asfloat(v30), asfloat(v32))); // 05e98
        if (ex) v28 = asuint(fmad(-1.05f, asfloat(v30), asfloat(v28))); // 05ea0
        if (ex) v35 = asuint(fmad(1.05f, asfloat(v27), asfloat(v35))); // 05ea8
        if (ex) v31 = asuint(fmad(-1.05f, asfloat(v27), asfloat(v31))); // 05eb0
        if (ex) v29 = asuint(fmad(1.05f, asfloat(v27), asfloat(v29))); // 05eb8
        if (ex) v30 = uint(asfloat(v32)); // 05ec0
        if (ex) v28 = uint(asfloat(v28)); // 05ec4
        if (ex) v32 = uint(asfloat(v35)); // 05ec8
        if (ex) v27 = uint(asfloat(v31)); // 05ecc
        if (ex) v31 = uint(asfloat(v33)); // 05ed0
        if (ex) v29 = uint(asfloat(v29)); // 05ed4
        if (ex) v30 = v30 >> (0x1u & 31u); // 05ed8
        if (ex) v32 = v32 >> (0x1u & 31u); // 05edc
        if (ex) v27 = v27 >> (0x1u & 31u); // 05ee0
        if (ex) v31 = v31 >> (0x1u & 31u); // 05ee4
        if (ex) v28 = v28 >> (0x1u & 31u); // 05ee8
        if (ex) v29 = v29 >> (0x1u & 31u); // 05eec
        if (ex) { float4 t = tex(e_0_6a0).Load(int3(uint2(v27, v30), 0)); v33 = asuint(t.x); } // 05ef4
        if (ex) { float4 t = tex(e_0_6a0).Load(int3(uint2(v31, v32), 0)); v35 = asuint(t.x); } // 05f00
        if (ex) { float4 t = tex(e_0_6a0).Load(int3(uint2(v29, v28), 0)); v36 = asuint(t.x); } // 05f0c
        if (ex) { float4 t = tex(e_0_6a0).Load(int3(uint2(v27, v28), 0)); v37 = asuint(t.x); } // 05f18
        if (ex) { float4 t = tex(e_0_6e0).Load(int3(uint2(v31, v32), 0)); v31 = asuint(t.x); } // 05f24
        if (ex) { float4 t = tex(e_0_6e0).Load(int3(uint2(v27, v30), 0)); v30 = asuint(t.x); } // 05f30
        if (ex) { float4 t = tex(e_0_6e0).Load(int3(uint2(v29, v28), 0)); v29 = asuint(t.x); } // 05f3c
        if (ex) { float4 t = tex(e_0_6e0).Load(int3(uint2(v27, v28), 0)); v27 = asuint(t.x); } // 05f48
        if (ex) { float4 t = tex(e_0_6e0).Load(int3(uint2(v22, v21), 0)); v21 = asuint(t.x); } // 05f54
        if (ex) v28 = asuint(rcp_(abs(asfloat(v33)))); // 05f64
        if (ex) v22 = asuint(rcp_(abs(asfloat(v35)))); // 05f70
        if (ex) v35 = asuint(float(v31 & 0xffu)); // 05f7c
        if (ex) v31 = bfe_u32(v31, 0xdu, 0x1u); // 05f80
        if (ex) v38 = bfe_u32(v27, 0xdu, 0x1u); // 05f8c
        if (ex) v27 = asuint(float(v27 & 0xffu)); // 05f94
        if (ex) v32 = asuint(rcp_(abs(asfloat(v36)))); // 05f98
        if (ex) v28 = asuint(fmad(fneg(abs(asfloat(v34))), asfloat(v28), 1.0f)); // 05fa0
        if (ex) v36 = bfe_u32(v30, 0xdu, 0x1u); // 05fa8
        if (ex) v31 = asuint(float(v31 & 0xffu)); // 05fb0
        if (ex) v27 = asuint(mul_legacy(0.00392156886f, asfloat(v27))); // 05fb4
        if (ex) v33 = asuint(rcp_(abs(asfloat(v37)))); // 05fbc
        if (ex) v22 = asuint(fmad(fneg(abs(asfloat(v34))), asfloat(v22), 1.0f)); // 05fc4
        m8 = ex && (0.075f > abs(asfloat(v28))); // 05fcc
        if (ex) v28 = asuint(mul_legacy(0.00392156886f, asfloat(v35))); // 05fd8
        if (ex) v37 = bfe_u32(v29, 0xdu, 0x1u); // 05fe0
        if (ex) v36 = asuint(float(v36 & 0xffu)); // 05fe8
        m2 = ex && (0.075f > abs(asfloat(v22))); // 05fec
        if (ex) v22 = asuint(float(v30 & 0xffu)); // 05ff8
        if (ex) v30 = asuint(fmad(fneg(abs(asfloat(v34))), asfloat(v32), 1.0f)); // 05ffc
        if (ex) v32 = m8 ? 0x3f800000u : 0x0u; // 06004
        if (ex) v29 = asuint(float(v29 & 0xffu)); // 0600c
        if (ex) v35 = m2 ? 0x3f800000u : 0x0u; // 06010
        if (ex) v22 = asuint(mul_legacy(0.00392156886f, asfloat(v22))); // 06018
        m2 = ex && (0.075f > abs(asfloat(v30))); // 06020
        if (ex) v30 = asuint(fmad(fneg(abs(asfloat(v34))), asfloat(v33), 1.0f)); // 0602c
        if (ex) v28 = asuint(mul_legacy(asfloat(v28), asfloat(v28))); // 06034
        if (ex) v33 = asuint(fadd(asfloat(v32), asfloat(v35))); // 06038
        if (ex) v31 = asuint(fadd(asfloat(v36), asfloat(v31))); // 0603c
        if (ex) v34 = m2 ? 0x3f800000u : 0x0u; // 06040
        m2 = ex && (0.075f > abs(asfloat(v30))); // 06048
        if (ex) v36 = asuint(float(v37 & 0xffu)); // 06054
        if (ex) v29 = asuint(mul_legacy(0.00392156886f, asfloat(v29))); // 06058
        if (ex) v28 = asuint(mul_legacy(asfloat(v28), asfloat(v35))); // 06060
        if (ex) v22 = asuint(mul_legacy(asfloat(v22), asfloat(v22))); // 06064
        if (ex) v30 = m2 ? 0x3f800000u : 0x0u; // 06068
        if (ex) v33 = asuint(fadd(asfloat(v33), asfloat(v34))); // 06070
        if (ex) v35 = v21 >> (0xdu & 31u); // 06078
        if (ex) v37 = asuint(float(v38 & 0xffu)); // 0607c
        if (ex) v31 = asuint(fadd(asfloat(v31), asfloat(v36))); // 06080
        if (ex) v21 = asuint(float(v21 & 0xffu)); // 06084
        if (ex) v28 = asuint(fmad(asfloat(v22), asfloat(v32), asfloat(v28))); // 06088
        if (ex) v22 = asuint(fadd(asfloat(v33), asfloat(v30))); // 0608c
        if (ex) v29 = asuint(mul_legacy(asfloat(v29), asfloat(v29))); // 06090
        if (ex) v32 = 0x1u & v35; // 06094
        if (ex) v31 = asuint(fadd(asfloat(v31), asfloat(v37))); // 06098
        if (ex) v21 = asuint(mul_legacy(0.00392156886f, asfloat(v21))); // 0609c
        if (ex) v27 = asuint(mul_legacy(asfloat(v27), asfloat(v27))); // 060a4
        if (ex) v28 = asuint(fmad(asfloat(v29), asfloat(v34), asfloat(v28))); // 060a8
        if (ex) v33 = asuint(rcp_(asfloat(v22))); // 060ac
        vcc = ex && (0x1u == v32); // 060b0
        m2 = ex && (0.0f < asfloat(v31)); // 060b4
        if (ex) v21 = asuint(mul_legacy(asfloat(v21), asfloat(v21))); // 060bc
        if (ex) v28 = asuint(fmad(asfloat(v27), asfloat(v30), asfloat(v28))); // 060c0
        vcc = vcc || m2; scc = vcc; // 060c4
        m2 = ex && (0.0f == asfloat(v22)); // 060c8
        if (ex) v21 = vcc ? 0x0u : v21; // 060d0
        if (ex) v27 = asuint(mul_legacy(asfloat(v28), asfloat(v33))); // 060d8
        if (ex) v21 = m2 ? v21 : v27; // 060dc
        if (ex) v22 = asuint(saturate(fadd(asfloat(v21), asfloat(v26)))); // 060e4
        if (ex) v26 = vcc ? v21 : v22; // 060ec
        j_06128 = j_06128 || (true); live = !(true); // 060f0
    }
    live = live || j_060f4; // 060f4
    if (live) {
        if (ex) v21 = v8; // 060f4
        j_06138 = j_06138 || (true); live = !(true); // 060f8
    }
    live = live || j_060fc; // 060fc
    if (live) {
        if (ex) { float4 t = tex(e_0_6e0).Load(int3(uint2(v22, v21), 0)); v21 = asuint(t.x); } // 06100
        if (ex) v21 = asuint(float(v21 & 0xffu)); // 06110
        if (ex) v21 = asuint(mul_legacy(0.00392156886f, asfloat(v21))); // 06114
        if (ex) v26 = asuint(saturate(fmad(asfloat(v21), asfloat(v21), asfloat(v26)))); // 0611c
    }
    live = live || j_06128; // 06128
    if (live) {
        if (ex) v22 = asuint(mul_legacy(asfloat(v26), asfloat(v8))); // 06128
        if (ex) v21 = asuint(mul_legacy(asfloat(v26), asfloat(v8))); // 0612c
        if (ex) v8 = v22; // 06130
    }
    live = live || j_06138; // 06138
    if (live) {
        vcc = ex && (0.0001f < asfloat(v8)); // 06138
        m2 = ex && (0.0001f < asfloat(v21)); // 06140
        m2 = vcc || m2; scc = m2; // 0614c
        { bool t = m2; m26 = ex; ex = ex && t; scc = ex; } // 06150
        j_07d3c = j_07d3c || (!ex); live = !(!ex); // 06154
    }
    if (live) {
        if (ex) v21 = v13 >> (0x3u & 31u); // 06168
        if (ex) v22 = 0x3u & v13; // 0616c
        if (ex) v25 = asuint(saturate(fadd(fmul(asfloat(v25), -2.0f), 1.0f))); // 06170
        if (ex) v26 = asuint(mul_legacy(asfloat(v11), asfloat(v2))); // 06178
        if (ex) v21 = 0x1u & v21; // 0617c
        vcc = ex && (0x1u == v22); // 06180
        m2 = ex && (0.0f == asfloat(v25)); // 06184
        if (ex) v22 = asuint(mul_legacy(asfloat(v10), asfloat(v2))); // 0618c
        { uint2 w = cbv_at(e_1_120, 96u); s16 = view_dword(w, 0u); s17 = view_dword(w, 1u); s18 = view_dword(w, 2u); s19 = view_dword(w, 3u); } // 06194
        { uint2 w = cbv_at(e_1_120, 296u); s20 = view_dword(w, 0u); } // 0619c
        { s12 = c_1_0_272_0; s13 = c_1_0_272_1; s14 = c_1_0_272_2; s15 = c_1_0_272_3; } // 061a4
        m8 = ex && (0x1u == v21); // 061b0
        if (ex) v21 = asuint(mul_legacy(asfloat(v12), asfloat(v2))); // 061b8
        m10 = vcc || m8; scc = m10; // 061bc
        vcc = m10 && m2; scc = vcc; // 061c0
        if (ex) v16 = asuint(fmad(asfloat(s19), asfloat(v26), asfloat(v16))); // 061c8
        if (ex) v14 = asuint(fmad(asfloat(s19), asfloat(v21), asfloat(v14))); // 061cc
        if (ex) v15 = asuint(fmad(asfloat(s19), asfloat(v22), asfloat(v15))); // 061d0
        scc = s20 != 0x0u; // 061d4
        m28 = scc ? ex : false; // 061d8
        { bool t = vcc; m10 = ex; ex = ex && t; scc = ex; } // 061dc
        j_06200 = j_06200 || (!ex); live = !(!ex); // 061e0
    }
    if (live) {
        { uint2 w = cbv_at(e_1_120, 184u); s15 = view_dword(w, 0u); } // 061f0
        if (ex) v21 = s15; // 061fc
    }
    live = live || j_06200; // 06200
    if (live) {
        ex = m10 && !ex; scc = ex; // 06200
        j_06228 = j_06228 || (!ex); live = !(!ex); // 06204
    }
    if (live) {
        { uint2 w = cbv_at(e_1_120, 116u); s15 = view_dword(w, 0u); } // 06214
        if (ex) v21 = asuint(fmad(asfloat(s15), asfloat(v25), asfloat(s17))); // 06220
    }
    live = live || j_06228; // 06228
    if (live) {
        ex = m10; // 06228
        if (ex) v26 = s16; // 0622c
        if (ex) v27 = s18; // 06230
        { bool t = vcc; m10 = ex; ex = ex && t; scc = ex; } // 06234
        j_06258 = j_06258 || (!ex); live = !(!ex); // 06238
    }
    if (live) {
        { uint2 w = cbv_at(e_1_120, 152u); s15 = view_dword(w, 0u); } // 06248
        if (ex) v27 = s15; // 06254
    }
    live = live || j_06258; // 06258
    if (live) {
        ex = m10 && !ex; scc = ex; // 06258
        j_0627c = j_0627c || (!ex); live = !(!ex); // 0625c
    }
    if (live) {
        { uint2 w = cbv_at(e_1_120, 120u); s15 = view_dword(w, 0u); } // 0626c
        if (ex) v27 = asuint(fmad(asfloat(s15), asfloat(v25), asfloat(v27))); // 06278
    }
    live = live || j_0627c; // 0627c
    if (live) {
        ex = m10; // 0627c
        { uint2 w = cbv_at(e_1_120, 240u); s16 = view_dword(w, 0u); s17 = view_dword(w, 1u); s18 = view_dword(w, 2u); s19 = view_dword(w, 3u); } // 0628c
        { bool t = vcc; m10 = ex; ex = ex && t; scc = ex; } // 06294
        j_062a4 = j_062a4 || (!ex); live = !(!ex); // 06298
    }
    if (live) {
        if (ex) v22 = s18; // 062a0
    }
    live = live || j_062a4; // 062a4
    if (live) {
        ex = m10 && !ex; scc = ex; // 062a4
        j_062b8 = j_062b8 || (!ex); live = !(!ex); // 062a8
    }
    if (live) {
        if (ex) v22 = asuint(fmad(asfloat(s17), asfloat(v25), asfloat(s16))); // 062b0
    }
    live = live || j_062b8; // 062b8
    if (live) {
        ex = m10; // 062b8
        { bool t = vcc; m10 = ex; ex = ex && t; scc = ex; } // 062bc
        j_062e4 = j_062e4 || (!ex); live = !(!ex); // 062c0
    }
    if (live) {
        { uint2 w = cbv_at(e_1_120, 180u); s15 = view_dword(w, 0u); } // 062d4
        if (ex) v28 = s15; // 062e0
    }
    live = live || j_062e4; // 062e4
    if (live) {
        ex = m10 && !ex; scc = ex; // 062e4
        j_06310 = j_06310 || (!ex); live = !(!ex); // 062e8
    }
    if (live) {
        { uint2 w = cbv_at(e_1_120, 112u); s15 = view_dword(w, 0u); } // 062fc
        if (ex) v28 = asuint(fmad(asfloat(s15), asfloat(v25), asfloat(v26))); // 06308
    }
    live = live || j_06310; // 06310
    if (live) {
        ex = m10; // 06310
        m10 = m2 != true; scc = m10; // 06314
        { bool t = m10; m10 = ex; ex = ex && t; scc = ex; } // 06318
        j_06380 = j_06380 || (!ex); live = !(!ex); // 0631c
    }
    if (live) {
        { uint2 w = cbv_at(e_1_120, 256u); s16 = view_dword(w, 0u); s17 = view_dword(w, 1u); s18 = view_dword(w, 2u); s19 = view_dword(w, 3u); } // 0632c
        { uint2 w = cbv_at(e_1_120, 272u); s15 = view_dword(w, 0u); } // 06334
        if (ex) v26 = asuint(fsub(asfloat(s17), asfloat(s16))); // 06340
        if (ex) v29 = asuint(fsub(asfloat(v2), asfloat(s16))); // 06348
        if (ex) v30 = asuint(fsub(asfloat(s18), asfloat(v22))); // 0634c
        if (ex) v31 = asuint(fsub(asfloat(s19), asfloat(v28))); // 06350
        if (ex) v32 = asuint(fsub(asfloat(s15), asfloat(v27))); // 06354
        if (ex) v26 = asuint(rcp_(asfloat(v26))); // 06358
        if (ex) v26 = asuint(saturate(mul_legacy(asfloat(v29), asfloat(v26)))); // 0635c
        if (ex) v29 = asuint(mul_legacy(asfloat(v26), asfloat(v26))); // 06364
        if (ex) v26 = asuint(fadd(fmul(-2.0f, asfloat(v26)), 3.0f)); // 06368
        if (ex) v26 = asuint(mul_legacy(asfloat(v29), asfloat(v26))); // 06370
        if (ex) v27 = asuint(fmad(asfloat(v32), asfloat(v26), asfloat(v27))); // 06374
        if (ex) v28 = asuint(fmad(asfloat(v31), asfloat(v26), asfloat(v28))); // 06378
        if (ex) v22 = asuint(fmad(asfloat(v26), asfloat(v30), asfloat(v22))); // 0637c
    }
    live = live || j_06380; // 06380
    if (live) {
        ex = m10; // 06380
        if (ex) v26 = 0x3f666666u; // 06384
        m8 = m8 != true; scc = m8; // 0638c
        { bool t = m8; m16 = ex; ex = ex && t; scc = ex; } // 06394
        j_063b8 = j_063b8 || (!ex); live = !(!ex); // 06398
    }
    if (live) {
        { uint2 w = cbv_at(e_1_120, 276u); s8 = view_dword(w, 0u); } // 063a8
        if (ex) v26 = s8; // 063b4
    }
    live = live || j_063b8; // 063b8
    if (live) {
        ex = m16; // 063b8
        if (ex) v13 = v13 >> (0x6u & 31u); // 063bc
        if (ex) v13 = 0x1u & v13; // 063c0
        m8 = ex && (0x1u == v13); // 063c4
        m8 = m8 || vcc; scc = m8; // 063cc
        { bool t = m8; m16 = ex; ex = ex && t; scc = ex; } // 063d0
        j_06414 = j_06414 || (!ex); live = !(!ex); // 063d4
    }
    if (live) {
        if (ex) v13 = asuint(mul_legacy(asfloat(v18), asfloat(v12))); // 063d8
        s8 = 0x3ba3d70au; // 063dc
        if (ex) v17 = asuint(fmad(0.005f, asfloat(v24), asfloat(s8))); // 063e4
        if (ex) v13 = asuint(fmad(asfloat(v20), asfloat(v11), asfloat(v13))); // 063f0
        if (ex) v13 = asuint(fmad(asfloat(v19), asfloat(v10), asfloat(v13))); // 063f4
        if (ex) v13 = asuint(mul_legacy(asfloat(v13), asfloat(v13))); // 063f8
        if (ex) v13 = asuint(saturate(fmad(fneg(asfloat(v13)), asfloat(v13), 1.0f))); // 063fc
        if (ex) v13 = asuint(mul_legacy(asfloat(v13), asfloat(v17))); // 06404
        if (ex) v16 = asuint(fmad(asfloat(v13), asfloat(v20), asfloat(v16))); // 06408
        if (ex) v14 = asuint(fmad(asfloat(v13), asfloat(v18), asfloat(v14))); // 0640c
        if (ex) v15 = asuint(fmad(asfloat(v13), asfloat(v19), asfloat(v15))); // 06410
    }
    live = live || j_06414; // 06414
    if (live) {
        ex = m16 && !ex; scc = ex; // 06414
        j_0647c = j_0647c || (!ex); live = !(!ex); // 06418
    }
    if (live) {
        if (ex) v13 = 0xc20u & v17; // 0641c
        m10 = ex && (0x5u != v23); // 06424
        m8 = ex && (0x0u == v13); // 0642c
        m0 = m0 && m8; scc = m0; // 06434
        m0 = m0 && m10; scc = m0; // 06438
        { bool t = m0; m0 = ex; ex = ex && t; scc = ex; } // 0643c
        if (ex) v13 = asuint(mul_legacy(asfloat(v18), asfloat(v12))); // 06440
        s8 = 0x3ba3d70au; // 06444
        if (ex) v17 = asuint(fmad(0.005f, asfloat(v24), asfloat(s8))); // 0644c
        if (ex) v13 = asuint(fmad(asfloat(v20), asfloat(v11), asfloat(v13))); // 06458
        if (ex) v13 = asuint(fmad(asfloat(v19), asfloat(v10), asfloat(v13))); // 0645c
        if (ex) v13 = asuint(mul_legacy(asfloat(v13), asfloat(v13))); // 06460
        if (ex) v13 = asuint(saturate(fmad(fneg(asfloat(v13)), asfloat(v13), 1.0f))); // 06464
        if (ex) v13 = asuint(mul_legacy(asfloat(v13), asfloat(v17))); // 0646c
        if (ex) v16 = asuint(fmad(asfloat(v13), asfloat(v20), asfloat(v16))); // 06470
        if (ex) v14 = asuint(fmad(asfloat(v13), asfloat(v18), asfloat(v14))); // 06474
        if (ex) v15 = asuint(fmad(asfloat(v13), asfloat(v19), asfloat(v15))); // 06478
    }
    live = live || j_0647c; // 0647c
    if (live) {
        ex = m16; // 0647c
        if (ex) v13 = 0x3ecccccdu; // 06488
        if (ex) v13 = vcc ? v13 : 0x40200000u; // 06490
        if (ex) v13 = asuint(vmax(asfloat(v2), asfloat(v13))); // 06498
        if (ex) v17 = asuint(mul_legacy(asfloat(v13), asfloat(v28))); // 0649c
        if (ex) v13 = asuint(sqrt_(asfloat(v27))); // 064a0
        { uint2 w = cbv_at(e_1_120, 252u); s8 = view_dword(w, 0u); } // 064a8
        { bool t = m2; m2 = ex; ex = ex && t; scc = ex; } // 064b0
        j_064d4 = j_064d4 || (!ex); live = !(!ex); // 064b4
    }
    if (live) {
        if (ex) v18 = 0x3e4ccccdu; // 064b8
        if (ex) v18 = vcc ? v18 : 0x41000000u; // 064c0
        if (ex) v19 = asuint(vmin(asfloat(v18), asfloat(v17))); // 064c8
        if (ex) v18 = s8; // 064d0
    }
    live = live || j_064d4; // 064d4
    if (live) {
        ex = m2 && !ex; scc = ex; // 064d4
        j_06518 = j_06518 || (!ex); live = !(!ex); // 064d8
    }
    if (live) {
        if (ex) v18 = asuint(fmad(0.65f, asfloat(v25), 1.0f)); // 064dc
        s0 = s8 & 0xffffffefu; scc = s0 != 0u; // 064ec
        if (ex) v19 = s0; // 064f4
        m0 = ex && (asfloat(v25) > asfloat(v24)); // 064f8
        if (ex) v20 = asuint(fmad(asfloat(v17), asfloat(v18), -8.0f)); // 06500
        if (ex) v18 = m0 ? v19 : s8; // 06508
        if (ex) v19 = asuint(fmad(asfloat(v20), asfloat(v25), 8.0f)); // 06510
    }
    live = live || j_06518; // 06518
    if (live) {
        ex = m2; // 06518
        if (ex) v20 = asuint(mul_legacy(asfloat(s13), asfloat(v12))); // 0651c
        if (ex) v12 = asuint(mul_legacy(asfloat(s12), asfloat(v19))); // 06520
        if (ex) v17 = asuint(mul_legacy(asfloat(s13), asfloat(v19))); // 06524
        if (ex) v19 = asuint(mul_legacy(asfloat(s14), asfloat(v19))); // 06528
        m8 = vcc != true; scc = m8; // 06530
        if (ex) v20 = asuint(fmad(asfloat(s12), asfloat(v11), asfloat(v20))); // 06534
        if (ex) v11 = 0xfffffffdu + v23; // 06538
        if (ex) v20 = asuint(fmad(asfloat(s14), asfloat(v10), asfloat(v20))); // 0653c
        m0 = ex && (0x1u < v11); // 06540
        if (ex) v11 = 0x3c4ccccdu; // 06548
        m2 = ex && (-0.0f > asfloat(v20)); // 06550
        m0 = m0 && m8; scc = m0; // 0655c
        if (ex) v10 = m2 ? 0x3f800000u : 0x0u; // 06560
        { bool t = m0; m8 = ex; ex = ex && t; scc = ex; } // 06568
        j_0658c = j_0658c || (!ex); live = !(!ex); // 0656c
    }
    if (live) {
        { uint2 w = cbv_at(e_1_120, 156u); s0 = view_dword(w, 0u); } // 0657c
        if (ex) v11 = s0; // 06588
    }
    live = live || j_0658c; // 0658c
    if (live) {
        ex = m8; // 0658c
        if (ex) v20 = 0x3f933333u; // 065a0
        if (ex) v25 = asuint(fsub(asfloat(v16), asfloat(v12))); // 065a8
        if (ex) v17 = asuint(fsub(asfloat(v14), asfloat(v17))); // 065ac
        if (ex) v30 = m28 ? 0x40000000u : 0x3f800000u; // 065b0
        if (ex) v19 = asuint(fsub(asfloat(v15), asfloat(v19))); // 065b8
        if (ex) v12 = vcc ? v20 : 0x3fa00000u; // 065bc
        if (ex) v23 = 0x40c00000u; // 065c4
        if (ex) v28 = v18 >> (0x2u & 31u); // 065cc
        if (ex) v31 = v18 >> (0x9u & 31u); // 065d0
        if (ex) v23 = vcc ? v23 : 0x42000000u; // 065d4
        if (ex) v31 = 0x1u & v31; // 065dc
        if (ex) v23 = asuint(rcp_(asfloat(v23))); // 065e0
        { uint2 w = cbv_at(e_1_100, 360u); s30 = view_dword(w, 0u); s31 = view_dword(w, 1u); } // 065e8
        { uint2 w = cbv_at(e_1_120, 496u); s8 = view_dword(w, 0u); s9 = view_dword(w, 1u); s10 = view_dword(w, 2u); s11 = view_dword(w, 3u); s12 = view_dword(w, 4u); s13 = view_dword(w, 5u); s14 = view_dword(w, 6u); s15 = view_dword(w, 7u); s16 = view_dword(w, 8u); s17 = view_dword(w, 9u); s18 = view_dword(w, 10u); s19 = view_dword(w, 11u); s20 = view_dword(w, 12u); s21 = view_dword(w, 13u); s22 = view_dword(w, 14u); s23 = view_dword(w, 15u); } // 065f0
        { uint2 w = cbv_at(e_1_100, 376u); s28 = view_dword(w, 0u); s29 = view_dword(w, 1u); } // 065f8
        if (ex) v33 = asuint(mul_legacy(asfloat(s31), asfloat(v16))); // 06604
        if (ex) v20 = asuint(mul_legacy(asfloat(s11), asfloat(v25))); // 06608
        if (ex) v27 = asuint(mul_legacy(asfloat(s9), asfloat(v25))); // 0660c
        if (ex) v29 = asuint(mul_legacy(asfloat(s8), asfloat(v25))); // 06610
        { uint2 w = cbv_at(e_1_100, 392u); s8 = view_dword(w, 0u); s9 = view_dword(w, 1u); } // 06614
        { uint2 w = cbv_at(e_1_100, 408u); s0 = view_dword(w, 0u); s1 = view_dword(w, 1u); } // 0661c
        if (ex) v20 = asuint(fmad(asfloat(s15), asfloat(v17), asfloat(v20))); // 06624
        if (ex) v27 = asuint(fmad(asfloat(s13), asfloat(v17), asfloat(v27))); // 06628
        if (ex) v29 = asuint(fmad(asfloat(s12), asfloat(v17), asfloat(v29))); // 0662c
        if (ex) v35 = asuint(mul_legacy(asfloat(s10), asfloat(v25))); // 06630
        if (ex) v33 = asuint(fmad(asfloat(s29), asfloat(v14), asfloat(v33))); // 06634
        if (ex) v20 = asuint(fmad(asfloat(s19), asfloat(v19), asfloat(v20))); // 06638
        if (ex) v27 = asuint(fmad(asfloat(s17), asfloat(v19), asfloat(v27))); // 0663c
        if (ex) v29 = asuint(fmad(asfloat(s16), asfloat(v19), asfloat(v29))); // 06640
        if (ex) v16 = asuint(mul_legacy(asfloat(s30), asfloat(v16))); // 06644
        if (ex) v35 = asuint(fmad(asfloat(s14), asfloat(v17), asfloat(v35))); // 06648
        if (ex) v20 = asuint(fadd(asfloat(s23), asfloat(v20))); // 0664c
        if (ex) v27 = asuint(fsub(fneg(asfloat(s21)), asfloat(v27))); // 06650
        if (ex) v29 = asuint(fadd(asfloat(s20), asfloat(v29))); // 06658
        if (ex) v16 = asuint(fmad(asfloat(s28), asfloat(v14), asfloat(v16))); // 0665c
        if (ex) v35 = asuint(fmad(asfloat(s18), asfloat(v19), asfloat(v35))); // 06660
        if (ex) v32 = asuint(rcp_(asfloat(v20))); // 06664
        if (ex) v34 = asuint(fmul(fadd(asfloat(v27), asfloat(v20)), 0.5f)); // 06668
        if (ex) v20 = asuint(fmul(fadd(asfloat(v29), asfloat(v20)), 0.5f)); // 06670
        if (ex) v33 = asuint(fmad(asfloat(s9), asfloat(v15), asfloat(v33))); // 0667c
        if (ex) v16 = asuint(fmad(asfloat(s8), asfloat(v15), asfloat(v16))); // 06680
        if (ex) v15 = asuint(fadd(asfloat(s22), asfloat(v35))); // 06684
        if (ex) v17 = asuint(fadd(asfloat(s1), asfloat(v33))); // 06688
        if (ex) v33 = asuint(fadd(asfloat(s0), asfloat(v16))); // 0668c
        if (ex) v25 = asuint(fmad(asfloat(v34), asfloat(v32), fneg(asfloat(v9)))); // 06690
        if (ex) v14 = asuint(fmad(asfloat(v20), asfloat(v32), fneg(asfloat(v7)))); // 06698
        if (ex) v29 = asuint(mul_legacy(asfloat(v15), asfloat(v32))); // 066a0
        if (ex) v19 = asuint(rcp_(asfloat(v17))); // 066a4
        if (ex) v17 = 0x1u & v28; // 066a8
        if (ex) v25 = asuint(mul_legacy(asfloat(v25), asfloat(v23))); // 066ac
        if (ex) v27 = asuint(mul_legacy(asfloat(v14), asfloat(v23))); // 066b0
        if (ex) v16 = 0xffffffffu; // 066b4
        if (ex) v20 = asuint(mul_legacy(asfloat(v20), asfloat(v32))); // 066b8
        vcc = ex && (0x1u == v17); // 066bc
        if (ex) v14 = asuint(mul_legacy(asfloat(s65), asfloat(v25))); // 066c0
        if (ex) v28 = asuint(mul_legacy(asfloat(s64), asfloat(v27))); // 066c4
        m0 = ex; // 066c8
        if (ex) v17 = asuint(fmad(asfloat(v19), fneg(asfloat(v33)), asfloat(v29))); // 066cc
        if (ex) v15 = vcc ? v22 : v21; // 066d4
        if (ex) v14 = asuint(mul_legacy(asfloat(v14), asfloat(v14))); // 066d8
        if (ex) v22 = asuint(mul_legacy(asfloat(v33), asfloat(v19))); // 066dc
        if (ex) v33 = asuint(mul_legacy(asfloat(v25), asfloat(v30))); // 066e0
        if (ex) v19 = asuint(mul_legacy(asfloat(v34), asfloat(v32))); // 066e4
        if (ex) v14 = asuint(fmad(asfloat(v28), asfloat(v28), asfloat(v14))); // 066e8
        if (ex) v28 = asuint(mul_legacy(asfloat(v17), asfloat(v23))); // 066ec
        if (ex) v17 = vcc ? v26 : v13; // 066f0
        if (ex) v26 = asuint(mul_legacy(asfloat(v27), asfloat(v30))); // 066f4
        if (ex) v14 = asuint(rsq_(asfloat(v14))); // 066f8
        if (ex) v30 = asuint(mul_legacy(asfloat(v28), asfloat(v30))); // 066fc
        if (ex) v7 = asuint(fmad(asfloat(v26), asfloat(v14), asfloat(v7))); // 06700
        if (ex) v9 = asuint(fmad(asfloat(v33), asfloat(v14), asfloat(v9))); // 06704
        if (ex) v22 = asuint(fmad(asfloat(v30), asfloat(v14), asfloat(v22))); // 06708
        if (ex) v14 = 0x3f800000u; // 0670c
        ex = ex && (0x1u == v31); // 06710
        if (ex) v14 = asuint(fsub(asfloat(v29), asfloat(v22))); // 06714
        if (ex) v16 = asuint(fsub(asfloat(v22), asfloat(v14))); // 06718
        if (ex) v14 = asuint(vmax(abs(asfloat(v14)), asfloat(v16))); // 0671c
        if (ex) v16 = 0x0u; // 06724
        ex = m0; // 06728
        if (ex) v29 = asuint(fmad(asfloat(v27), asfloat(v24), asfloat(v7))); // 06734
        if (ex) v30 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v9))); // 0673c
        if (ex) v31 = 0x20u & v18; // 06744
        if (ex) v26 = asuint(fmad(asfloat(v28), asfloat(v24), asfloat(v22))); // 06748
        { uint2 w = cbv_at(e_0_880, 536u); s0 = view_dword(w, 0u); } // 06754
        s1 = 0xc00000u; // 0675c
        s2 = 0x14000000u; // 06764
        s3 = 0x0u; // 06768
        s0 = s0 << (0x5u & 31u); scc = s0 != 0u; // 06770
        heap1 = s0; // the heap view at that byte offset // 06774
        s0 = 0x1b6u; // 0677c
        m6 = ex; // 06780
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v29), asfloat(v30)), 0.0f); v29 = asuint(t.x); } // 06788
        vcc = ex && (0.0f > asfloat(v29)); // 06798
        if (ex) v30 = 0x7fffffffu & v29; // 0679c
        if (ex) v29 = vcc ? v13 : v17; // 067a4
        ex = ex && (0x0u == v31); // 067a8
        j_072c0 = j_072c0 || (!ex); live = !(!ex); // 067ac
    }
    if (live) {
        m2 = ex; // 067b0
        ex = ex && (0xffffffffu == v16); // 067b4
        j_067fc = j_067fc || (!ex); live = !(!ex); // 067b8
    }
    if (live) {
        if (ex) v19 = asuint(fadd(asfloat(s51), 1.0f)); // 067bc
        if (ex) v20 = vcc ? v15 : v21; // 067c4
        m16 = ex; // 067c8
        if (ex) v31 = asuint(fsub(asfloat(v19), asfloat(v30))); // 067cc
        if (ex) v32 = asuint(fsub(asfloat(v19), asfloat(v26))); // 067d0
        if (ex) v19 = 0x3f800000u; // 067d4
        if (ex) v20 = asuint(mul_legacy(asfloat(v20), asfloat(v31))); // 067d8
        ex = ex && (asfloat(v32) < asfloat(v20)); // 067dc
        m0 = ex && (asfloat(v30) < asfloat(v26)); // 067e0
        if (ex) v19 = m0 ? 0x0u : 0xbf800000u; // 067e8
        if (ex) v19 = asuint(fmad(asfloat(v19), asfloat(v29), 1.0f)); // 067f0
        ex = m16; // 067f8
    }
    live = live || j_067fc; // 067fc
    if (live) {
        ex = m2 && !ex; scc = ex; // 067fc
        if (ex) v26 = asuint(fmad(asfloat(v14), asfloat(v23), asfloat(v26))); // 06800
        if (ex) v19 = asuint(mul_legacy(asfloat(v14), asfloat(v23))); // 06804
        if (ex) v20 = asuint(fsub(asfloat(v26), asfloat(v30))); // 06808
        if (ex) v26 = asuint(fsub(1.0f, asfloat(v29))); // 0680c
        m0 = ex && (abs(asfloat(v20)) < asfloat(v19)); // 06810
        if (ex) v19 = m0 ? v26 : 0x3f800000u; // 06818
        ex = m2; // 06820
        if (ex) v20 = asuint(fadd(asfloat(v7), asfloat(v27))); // 06824
        if (ex) v29 = asuint(mul_legacy(asfloat(v27), asfloat(v12))); // 06828
        if (ex) v26 = asuint(fadd(asfloat(v9), asfloat(v25))); // 0682c
        if (ex) v30 = asuint(mul_legacy(asfloat(v25), asfloat(v12))); // 06830
        s0 = 0x1b6u; // 06834
        s1 = 0xc00000u; // 06838
        if (ex) v7 = asuint(fmad(asfloat(v29), asfloat(v24), asfloat(v20))); // 06840
        s2 = 0x14000000u; // 06848
        if (ex) v9 = asuint(fmad(asfloat(v30), asfloat(v24), asfloat(v26))); // 0684c
        s3 = 0x0u; // 06854
        if (ex) v27 = asuint(fadd(asfloat(v22), asfloat(v28))); // 06858
        if (ex) v28 = asuint(mul_legacy(asfloat(v28), asfloat(v12))); // 0685c
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v7), asfloat(v9)), 0.0f); v9 = asuint(t.x); } // 06860
        if (ex) v7 = asuint(mul_legacy(asfloat(v23), asfloat(v12))); // 0686c
        m2 = ex; // 06870
        if (ex) v23 = asuint(fmad(asfloat(v28), asfloat(v24), asfloat(v27))); // 06874
        m0 = ex && (0.0f > asfloat(v9)); // 06880
        if (ex) v22 = 0x7fffffffu & v9; // 06888
        if (ex) v9 = m0 ? v13 : v17; // 06890
        ex = ex && (0xffffffffu == v16); // 06898
        j_068e4 = j_068e4 || (!ex); live = !(!ex); // 0689c
    }
    if (live) {
        if (ex) v25 = asuint(fadd(asfloat(s51), 1.0f)); // 068a0
        if (ex) v31 = m0 ? v15 : v21; // 068a8
        m16 = ex; // 068b0
        if (ex) v32 = asuint(fsub(asfloat(v25), asfloat(v22))); // 068b4
        if (ex) v25 = asuint(fsub(asfloat(v25), asfloat(v23))); // 068b8
        if (ex) v32 = asuint(mul_legacy(asfloat(v31), asfloat(v32))); // 068bc
        if (ex) v31 = 0x3f800000u; // 068c0
        ex = ex && (asfloat(v25) < asfloat(v32)); // 068c4
        m0 = ex && (asfloat(v22) < asfloat(v23)); // 068c8
        if (ex) v22 = m0 ? 0x0u : 0xbf800000u; // 068d0
        if (ex) v31 = asuint(fmad(asfloat(v22), asfloat(v9), 1.0f)); // 068d8
        ex = m16; // 068e0
    }
    live = live || j_068e4; // 068e4
    if (live) {
        ex = m2 && !ex; scc = ex; // 068e4
        if (ex) v23 = asuint(fmad(asfloat(v14), asfloat(v7), asfloat(v23))); // 068e8
        if (ex) v25 = asuint(mul_legacy(asfloat(v14), asfloat(v7))); // 068ec
        if (ex) v9 = asuint(fsub(1.0f, asfloat(v9))); // 068f0
        if (ex) v22 = asuint(fsub(asfloat(v23), asfloat(v22))); // 068f4
        m0 = ex && (abs(asfloat(v22)) < asfloat(v25)); // 068f8
        if (ex) v31 = m0 ? v9 : 0x3f800000u; // 06900
        ex = m2; // 06908
        if (ex) v22 = asuint(fadd(asfloat(v26), asfloat(v30))); // 0690c
        if (ex) v26 = asuint(mul_legacy(asfloat(v30), asfloat(v12))); // 06910
        if (ex) v9 = asuint(fadd(asfloat(v20), asfloat(v29))); // 06914
        if (ex) v25 = asuint(mul_legacy(asfloat(v29), asfloat(v12))); // 06918
        s0 = 0x1b6u; // 0691c
        s1 = 0xc00000u; // 06920
        if (ex) v23 = asuint(fmad(asfloat(v26), asfloat(v24), asfloat(v22))); // 06928
        s2 = 0x14000000u; // 06930
        if (ex) v20 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v9))); // 06934
        s3 = 0x0u; // 0693c
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v20), asfloat(v23)), 0.0f); v29 = asuint(t.x); } // 06940
        if (ex) v23 = asuint(fadd(asfloat(v27), asfloat(v28))); // 0694c
        if (ex) v27 = asuint(mul_legacy(asfloat(v28), asfloat(v12))); // 06950
        if (ex) v20 = asuint(mul_legacy(asfloat(v31), asfloat(v19))); // 06954
        if (ex) v28 = asuint(mul_legacy(asfloat(v7), asfloat(v12))); // 06958
        m2 = ex; // 0695c
        if (ex) v19 = asuint(fmad(asfloat(v27), asfloat(v24), asfloat(v23))); // 06960
        m0 = ex && (0.0f > asfloat(v29)); // 0696c
        if (ex) v29 = 0x7fffffffu & v29; // 06974
        if (ex) v7 = m0 ? v13 : v17; // 0697c
        ex = ex && (0xffffffffu == v16); // 06984
        j_069d0 = j_069d0 || (!ex); live = !(!ex); // 06988
    }
    if (live) {
        if (ex) v30 = asuint(fadd(asfloat(s51), 1.0f)); // 0698c
        if (ex) v31 = m0 ? v15 : v21; // 06994
        m16 = ex; // 0699c
        if (ex) v32 = asuint(fsub(asfloat(v30), asfloat(v29))); // 069a0
        if (ex) v30 = asuint(fsub(asfloat(v30), asfloat(v19))); // 069a4
        if (ex) v32 = asuint(mul_legacy(asfloat(v31), asfloat(v32))); // 069a8
        if (ex) v31 = 0x3f800000u; // 069ac
        ex = ex && (asfloat(v30) < asfloat(v32)); // 069b0
        m0 = ex && (asfloat(v29) < asfloat(v19)); // 069b4
        if (ex) v19 = m0 ? 0x0u : 0xbf800000u; // 069bc
        if (ex) v31 = asuint(fmad(asfloat(v19), asfloat(v7), 1.0f)); // 069c4
        ex = m16; // 069cc
    }
    live = live || j_069d0; // 069d0
    if (live) {
        ex = m2 && !ex; scc = ex; // 069d0
        if (ex) v19 = asuint(fmad(asfloat(v14), asfloat(v28), asfloat(v19))); // 069d4
        if (ex) v30 = asuint(mul_legacy(asfloat(v14), asfloat(v28))); // 069d8
        if (ex) v7 = asuint(fsub(1.0f, asfloat(v7))); // 069dc
        if (ex) v19 = asuint(fsub(asfloat(v19), asfloat(v29))); // 069e0
        m0 = ex && (abs(asfloat(v19)) < asfloat(v30)); // 069e4
        if (ex) v31 = m0 ? v7 : 0x3f800000u; // 069ec
        ex = m2; // 069f4
        if (ex) v29 = asuint(fadd(asfloat(v9), asfloat(v25))); // 069f8
        if (ex) v30 = asuint(fadd(asfloat(v22), asfloat(v26))); // 069fc
        if (ex) v25 = asuint(mul_legacy(asfloat(v25), asfloat(v12))); // 06a00
        if (ex) v26 = asuint(mul_legacy(asfloat(v26), asfloat(v12))); // 06a04
        s0 = 0x1b6u; // 06a08
        s1 = 0xc00000u; // 06a0c
        s2 = 0x14000000u; // 06a14
        if (ex) v7 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v29))); // 06a18
        if (ex) v9 = asuint(fmad(asfloat(v26), asfloat(v24), asfloat(v30))); // 06a20
        s3 = 0x0u; // 06a28
        if (ex) v19 = asuint(mul_legacy(asfloat(v27), asfloat(v12))); // 06a2c
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v7), asfloat(v9)), 0.0f); v22 = asuint(t.x); } // 06a30
        if (ex) v9 = asuint(fadd(asfloat(v23), asfloat(v27))); // 06a3c
        if (ex) v7 = asuint(mul_legacy(asfloat(v20), asfloat(v31))); // 06a40
        if (ex) v20 = asuint(mul_legacy(asfloat(v28), asfloat(v12))); // 06a44
        m2 = ex; // 06a48
        if (ex) v23 = asuint(fmad(asfloat(v19), asfloat(v24), asfloat(v9))); // 06a4c
        m0 = ex && (0.0f > asfloat(v22)); // 06a58
        if (ex) v28 = 0x7fffffffu & v22; // 06a60
        if (ex) v22 = m0 ? v13 : v17; // 06a68
        ex = ex && (0xffffffffu == v16); // 06a70
        j_06abc = j_06abc || (!ex); live = !(!ex); // 06a74
    }
    if (live) {
        if (ex) v27 = asuint(fadd(asfloat(s51), 1.0f)); // 06a78
        if (ex) v31 = m0 ? v15 : v21; // 06a80
        m16 = ex; // 06a88
        if (ex) v32 = asuint(fsub(asfloat(v27), asfloat(v28))); // 06a8c
        if (ex) v33 = asuint(fsub(asfloat(v27), asfloat(v23))); // 06a90
        if (ex) v27 = 0x3f800000u; // 06a94
        if (ex) v31 = asuint(mul_legacy(asfloat(v31), asfloat(v32))); // 06a98
        ex = ex && (asfloat(v33) < asfloat(v31)); // 06a9c
        m0 = ex && (asfloat(v28) < asfloat(v23)); // 06aa0
        if (ex) v23 = m0 ? 0x0u : 0xbf800000u; // 06aa8
        if (ex) v27 = asuint(fmad(asfloat(v23), asfloat(v22), 1.0f)); // 06ab0
        ex = m16; // 06ab8
    }
    live = live || j_06abc; // 06abc
    if (live) {
        ex = m2 && !ex; scc = ex; // 06abc
        if (ex) v23 = asuint(fmad(asfloat(v14), asfloat(v20), asfloat(v23))); // 06ac0
        if (ex) v27 = asuint(mul_legacy(asfloat(v14), asfloat(v20))); // 06ac4
        if (ex) v22 = asuint(fsub(1.0f, asfloat(v22))); // 06ac8
        if (ex) v23 = asuint(fsub(asfloat(v23), asfloat(v28))); // 06acc
        m0 = ex && (abs(asfloat(v23)) < asfloat(v27)); // 06ad0
        if (ex) v27 = m0 ? v22 : 0x3f800000u; // 06ad8
        ex = m2; // 06ae0
        if (ex) v22 = asuint(fadd(asfloat(v29), asfloat(v25))); // 06ae4
        if (ex) v23 = asuint(fadd(asfloat(v30), asfloat(v26))); // 06ae8
        if (ex) v25 = asuint(mul_legacy(asfloat(v25), asfloat(v12))); // 06aec
        if (ex) v26 = asuint(mul_legacy(asfloat(v26), asfloat(v12))); // 06af0
        s0 = 0x1b6u; // 06af4
        s1 = 0xc00000u; // 06af8
        s2 = 0x14000000u; // 06b00
        if (ex) v28 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v22))); // 06b04
        if (ex) v29 = asuint(fmad(asfloat(v26), asfloat(v24), asfloat(v23))); // 06b0c
        s3 = 0x0u; // 06b14
        if (ex) v18 = 0x10u & v18; // 06b18
        if (ex) v9 = asuint(fadd(asfloat(v9), asfloat(v19))); // 06b1c
        if (ex) v7 = asuint(mul_legacy(asfloat(v7), asfloat(v27))); // 06b20
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v28), asfloat(v29)), 0.0f); v28 = asuint(t.x); } // 06b24
        m0 = ex && (0x0u == v18); // 06b30
        if (ex) v18 = asuint(mul_legacy(asfloat(v19), asfloat(v12))); // 06b38
        if (ex) v19 = asuint(mul_legacy(asfloat(v20), asfloat(v12))); // 06b3c
        m2 = ex && (0.0f > asfloat(v28)); // 06b44
        if (ex) v28 = 0x7fffffffu & v28; // 06b4c
        m16 = m0 || m2; scc = m16; // 06b54
        if (ex) v29 = m16 ? 0x3f800000u : 0x0u; // 06b58
        m16 = ex; // 06b60
        if (ex) v30 = asuint(mul_legacy(asfloat(v29), asfloat(v17))); // 06b64
        if (ex) v29 = asuint(fmad(asfloat(v18), asfloat(v24), asfloat(v9))); // 06b68
        if (ex) v20 = m2 ? v13 : v30; // 06b70
        ex = ex && (0xffffffffu == v16); // 06b78
        j_06bc4 = j_06bc4 || (!ex); live = !(!ex); // 06b7c
    }
    if (live) {
        if (ex) v27 = asuint(fadd(asfloat(s51), 1.0f)); // 06b80
        if (ex) v30 = m2 ? v15 : v21; // 06b88
        m18 = ex; // 06b90
        if (ex) v31 = asuint(fsub(asfloat(v27), asfloat(v28))); // 06b94
        if (ex) v32 = asuint(fsub(asfloat(v27), asfloat(v29))); // 06b98
        if (ex) v27 = 0x3f800000u; // 06b9c
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 06ba0
        ex = ex && (asfloat(v32) < asfloat(v30)); // 06ba4
        m2 = ex && (asfloat(v28) < asfloat(v29)); // 06ba8
        if (ex) v27 = m2 ? 0x0u : 0xbf800000u; // 06bb0
        if (ex) v27 = asuint(fmad(asfloat(v20), asfloat(v27), 1.0f)); // 06bb8
        ex = m18; // 06bc0
    }
    live = live || j_06bc4; // 06bc4
    if (live) {
        ex = m16 && !ex; scc = ex; // 06bc4
        if (ex) v29 = asuint(fmad(asfloat(v14), asfloat(v19), asfloat(v29))); // 06bc8
        if (ex) v27 = asuint(mul_legacy(asfloat(v14), asfloat(v19))); // 06bcc
        if (ex) v20 = asuint(fsub(1.0f, asfloat(v20))); // 06bd0
        if (ex) v28 = asuint(fsub(asfloat(v29), asfloat(v28))); // 06bd4
        m2 = ex && (abs(asfloat(v28)) < asfloat(v27)); // 06bd8
        if (ex) v27 = m2 ? v20 : 0x3f800000u; // 06be0
        ex = m16; // 06be8
        if (ex) v20 = asuint(fadd(asfloat(v22), asfloat(v25))); // 06bec
        if (ex) v22 = asuint(fadd(asfloat(v23), asfloat(v26))); // 06bf0
        if (ex) v23 = asuint(mul_legacy(asfloat(v25), asfloat(v12))); // 06bf4
        if (ex) v25 = asuint(mul_legacy(asfloat(v26), asfloat(v12))); // 06bf8
        s16 = 0x1b6u; // 06bfc
        s17 = 0xc00000u; // 06c00
        s18 = 0x14000000u; // 06c08
        if (ex) v26 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v20))); // 06c0c
        if (ex) v28 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v22))); // 06c14
        s19 = 0x0u; // 06c1c
        if (ex) v9 = asuint(fadd(asfloat(v9), asfloat(v18))); // 06c20
        if (ex) v18 = asuint(mul_legacy(asfloat(v18), asfloat(v12))); // 06c24
        if (ex) v7 = asuint(mul_legacy(asfloat(v7), asfloat(v27))); // 06c28
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v26), asfloat(v28)), 0.0f); v26 = asuint(t.x); } // 06c2c
        if (ex) v19 = asuint(mul_legacy(asfloat(v19), asfloat(v12))); // 06c38
        if (ex) v27 = asuint(fmad(asfloat(v18), asfloat(v24), asfloat(v9))); // 06c3c
        m2 = ex && (0.0f > asfloat(v26)); // 06c48
        if (ex) v29 = 0x7fffffffu & v26; // 06c50
        m16 = m0 || m2; scc = m16; // 06c58
        if (ex) v28 = m16 ? 0x3f800000u : 0x0u; // 06c5c
        m16 = ex; // 06c64
        if (ex) v28 = asuint(mul_legacy(asfloat(v28), asfloat(v17))); // 06c68
        if (ex) v28 = m2 ? v13 : v28; // 06c6c
        ex = ex && (0xffffffffu == v16); // 06c74
        j_06cc0 = j_06cc0 || (!ex); live = !(!ex); // 06c78
    }
    if (live) {
        if (ex) v26 = asuint(fadd(asfloat(s51), 1.0f)); // 06c7c
        if (ex) v30 = m2 ? v15 : v21; // 06c84
        m18 = ex; // 06c8c
        if (ex) v31 = asuint(fsub(asfloat(v26), asfloat(v29))); // 06c90
        if (ex) v32 = asuint(fsub(asfloat(v26), asfloat(v27))); // 06c94
        if (ex) v26 = 0x3f800000u; // 06c98
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 06c9c
        ex = ex && (asfloat(v32) < asfloat(v30)); // 06ca0
        m2 = ex && (asfloat(v29) < asfloat(v27)); // 06ca4
        if (ex) v26 = m2 ? 0x0u : 0xbf800000u; // 06cac
        if (ex) v26 = asuint(fmad(asfloat(v28), asfloat(v26), 1.0f)); // 06cb4
        ex = m18; // 06cbc
    }
    live = live || j_06cc0; // 06cc0
    if (live) {
        ex = m16 && !ex; scc = ex; // 06cc0
        if (ex) v27 = asuint(fmad(asfloat(v14), asfloat(v19), asfloat(v27))); // 06cc4
        if (ex) v26 = asuint(mul_legacy(asfloat(v14), asfloat(v19))); // 06cc8
        if (ex) v28 = asuint(fsub(1.0f, asfloat(v28))); // 06ccc
        if (ex) v27 = asuint(fsub(asfloat(v27), asfloat(v29))); // 06cd0
        m2 = ex && (abs(asfloat(v27)) < asfloat(v26)); // 06cd4
        if (ex) v26 = m2 ? v28 : 0x3f800000u; // 06cdc
        ex = m16; // 06ce4
        if (ex) v20 = asuint(fadd(asfloat(v20), asfloat(v23))); // 06ce8
        if (ex) v22 = asuint(fadd(asfloat(v22), asfloat(v25))); // 06cec
        if (ex) v23 = asuint(mul_legacy(asfloat(v23), asfloat(v12))); // 06cf0
        if (ex) v25 = asuint(mul_legacy(asfloat(v25), asfloat(v12))); // 06cf4
        s16 = 0x1b6u; // 06cf8
        s17 = 0xc00000u; // 06cfc
        s18 = 0x14000000u; // 06d04
        if (ex) v27 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v20))); // 06d08
        if (ex) v28 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v22))); // 06d10
        s19 = 0x0u; // 06d18
        if (ex) v9 = asuint(fadd(asfloat(v9), asfloat(v18))); // 06d1c
        if (ex) v18 = asuint(mul_legacy(asfloat(v18), asfloat(v12))); // 06d20
        if (ex) v7 = asuint(mul_legacy(asfloat(v7), asfloat(v26))); // 06d24
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v27), asfloat(v28)), 0.0f); v27 = asuint(t.x); } // 06d28
        if (ex) v19 = asuint(mul_legacy(asfloat(v19), asfloat(v12))); // 06d34
        m2 = ex && (0.0f > asfloat(v27)); // 06d3c
        if (ex) v29 = 0x7fffffffu & v27; // 06d44
        m16 = m0 || m2; scc = m16; // 06d4c
        if (ex) v28 = m16 ? 0x3f800000u : 0x0u; // 06d50
        m16 = ex; // 06d58
        if (ex) v30 = asuint(mul_legacy(asfloat(v28), asfloat(v17))); // 06d5c
        if (ex) v28 = asuint(fmad(asfloat(v18), asfloat(v24), asfloat(v9))); // 06d60
        if (ex) v27 = m2 ? v13 : v30; // 06d68
        ex = ex && (0xffffffffu == v16); // 06d70
        j_06dbc = j_06dbc || (!ex); live = !(!ex); // 06d74
    }
    if (live) {
        if (ex) v26 = asuint(fadd(asfloat(s51), 1.0f)); // 06d78
        if (ex) v30 = m2 ? v15 : v21; // 06d80
        m18 = ex; // 06d88
        if (ex) v31 = asuint(fsub(asfloat(v26), asfloat(v29))); // 06d8c
        if (ex) v32 = asuint(fsub(asfloat(v26), asfloat(v28))); // 06d90
        if (ex) v26 = 0x3f800000u; // 06d94
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 06d98
        ex = ex && (asfloat(v32) < asfloat(v30)); // 06d9c
        m2 = ex && (asfloat(v29) < asfloat(v28)); // 06da0
        if (ex) v26 = m2 ? 0x0u : 0xbf800000u; // 06da8
        if (ex) v26 = asuint(fmad(asfloat(v27), asfloat(v26), 1.0f)); // 06db0
        ex = m18; // 06db8
    }
    live = live || j_06dbc; // 06dbc
    if (live) {
        ex = m16 && !ex; scc = ex; // 06dbc
        if (ex) v28 = asuint(fmad(asfloat(v14), asfloat(v19), asfloat(v28))); // 06dc0
        if (ex) v26 = asuint(mul_legacy(asfloat(v14), asfloat(v19))); // 06dc4
        if (ex) v27 = asuint(fsub(1.0f, asfloat(v27))); // 06dc8
        if (ex) v28 = asuint(fsub(asfloat(v28), asfloat(v29))); // 06dcc
        m2 = ex && (abs(asfloat(v28)) < asfloat(v26)); // 06dd0
        if (ex) v26 = m2 ? v27 : 0x3f800000u; // 06dd8
        ex = m16; // 06de0
        if (ex) v20 = asuint(fadd(asfloat(v20), asfloat(v23))); // 06de4
        if (ex) v22 = asuint(fadd(asfloat(v22), asfloat(v25))); // 06de8
        if (ex) v23 = asuint(mul_legacy(asfloat(v23), asfloat(v12))); // 06dec
        if (ex) v25 = asuint(mul_legacy(asfloat(v25), asfloat(v12))); // 06df0
        s16 = 0x1b6u; // 06df4
        s17 = 0xc00000u; // 06df8
        s18 = 0x14000000u; // 06e00
        if (ex) v27 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v20))); // 06e04
        if (ex) v28 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v22))); // 06e0c
        s19 = 0x0u; // 06e14
        if (ex) v9 = asuint(fadd(asfloat(v9), asfloat(v18))); // 06e18
        if (ex) v18 = asuint(mul_legacy(asfloat(v18), asfloat(v12))); // 06e1c
        if (ex) v7 = asuint(mul_legacy(asfloat(v7), asfloat(v26))); // 06e20
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v27), asfloat(v28)), 0.0f); v27 = asuint(t.x); } // 06e24
        if (ex) v19 = asuint(mul_legacy(asfloat(v19), asfloat(v12))); // 06e30
        if (ex) v29 = asuint(fmad(asfloat(v18), asfloat(v24), asfloat(v9))); // 06e34
        m2 = ex && (0.0f > asfloat(v27)); // 06e40
        m16 = m0 || m2; scc = m16; // 06e48
        if (ex) v28 = m16 ? 0x3f800000u : 0x0u; // 06e4c
        m16 = ex; // 06e54
        if (ex) v30 = asuint(mul_legacy(asfloat(v28), asfloat(v17))); // 06e58
        if (ex) v28 = 0x7fffffffu & v27; // 06e5c
        if (ex) v27 = m2 ? v13 : v30; // 06e64
        ex = ex && (0xffffffffu == v16); // 06e6c
        j_06eb8 = j_06eb8 || (!ex); live = !(!ex); // 06e70
    }
    if (live) {
        if (ex) v26 = asuint(fadd(asfloat(s51), 1.0f)); // 06e74
        if (ex) v30 = m2 ? v15 : v21; // 06e7c
        m18 = ex; // 06e84
        if (ex) v31 = asuint(fsub(asfloat(v26), asfloat(v28))); // 06e88
        if (ex) v32 = asuint(fsub(asfloat(v26), asfloat(v29))); // 06e8c
        if (ex) v26 = 0x3f800000u; // 06e90
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 06e94
        ex = ex && (asfloat(v32) < asfloat(v30)); // 06e98
        m2 = ex && (asfloat(v28) < asfloat(v29)); // 06e9c
        if (ex) v26 = m2 ? 0x0u : 0xbf800000u; // 06ea4
        if (ex) v26 = asuint(fmad(asfloat(v27), asfloat(v26), 1.0f)); // 06eac
        ex = m18; // 06eb4
    }
    live = live || j_06eb8; // 06eb8
    if (live) {
        ex = m16 && !ex; scc = ex; // 06eb8
        if (ex) v29 = asuint(fmad(asfloat(v14), asfloat(v19), asfloat(v29))); // 06ebc
        if (ex) v26 = asuint(mul_legacy(asfloat(v14), asfloat(v19))); // 06ec0
        if (ex) v27 = asuint(fsub(1.0f, asfloat(v27))); // 06ec4
        if (ex) v28 = asuint(fsub(asfloat(v29), asfloat(v28))); // 06ec8
        m2 = ex && (abs(asfloat(v28)) < asfloat(v26)); // 06ecc
        if (ex) v26 = m2 ? v27 : 0x3f800000u; // 06ed4
        ex = m16; // 06edc
        if (ex) v20 = asuint(fadd(asfloat(v20), asfloat(v23))); // 06ee0
        if (ex) v22 = asuint(fadd(asfloat(v22), asfloat(v25))); // 06ee4
        if (ex) v23 = asuint(mul_legacy(asfloat(v23), asfloat(v12))); // 06ee8
        if (ex) v25 = asuint(mul_legacy(asfloat(v25), asfloat(v12))); // 06eec
        s16 = 0x1b6u; // 06ef0
        s17 = 0xc00000u; // 06ef4
        s18 = 0x14000000u; // 06efc
        if (ex) v27 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v20))); // 06f00
        if (ex) v28 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v22))); // 06f08
        s19 = 0x0u; // 06f10
        if (ex) v9 = asuint(fadd(asfloat(v9), asfloat(v18))); // 06f14
        if (ex) v18 = asuint(mul_legacy(asfloat(v18), asfloat(v12))); // 06f18
        if (ex) v7 = asuint(mul_legacy(asfloat(v7), asfloat(v26))); // 06f1c
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v27), asfloat(v28)), 0.0f); v28 = asuint(t.x); } // 06f20
        if (ex) v19 = asuint(mul_legacy(asfloat(v19), asfloat(v12))); // 06f2c
        m2 = ex && (0.0f > asfloat(v28)); // 06f34
        if (ex) v29 = 0x7fffffffu & v28; // 06f3c
        m16 = m0 || m2; scc = m16; // 06f44
        if (ex) v27 = m16 ? 0x3f800000u : 0x0u; // 06f48
        m16 = ex; // 06f50
        if (ex) v30 = asuint(mul_legacy(asfloat(v27), asfloat(v17))); // 06f54
        if (ex) v27 = asuint(fmad(asfloat(v18), asfloat(v24), asfloat(v9))); // 06f58
        if (ex) v26 = m2 ? v13 : v30; // 06f60
        ex = ex && (0xffffffffu == v16); // 06f68
        j_06fb4 = j_06fb4 || (!ex); live = !(!ex); // 06f6c
    }
    if (live) {
        if (ex) v28 = asuint(fadd(asfloat(s51), 1.0f)); // 06f70
        if (ex) v30 = m2 ? v15 : v21; // 06f78
        m18 = ex; // 06f80
        if (ex) v31 = asuint(fsub(asfloat(v28), asfloat(v29))); // 06f84
        if (ex) v32 = asuint(fsub(asfloat(v28), asfloat(v27))); // 06f88
        if (ex) v28 = 0x3f800000u; // 06f8c
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 06f90
        ex = ex && (asfloat(v32) < asfloat(v30)); // 06f94
        m2 = ex && (asfloat(v29) < asfloat(v27)); // 06f98
        if (ex) v27 = m2 ? 0x0u : 0xbf800000u; // 06fa0
        if (ex) v28 = asuint(fmad(asfloat(v26), asfloat(v27), 1.0f)); // 06fa8
        ex = m18; // 06fb0
    }
    live = live || j_06fb4; // 06fb4
    if (live) {
        ex = m16 && !ex; scc = ex; // 06fb4
        if (ex) v27 = asuint(fmad(asfloat(v14), asfloat(v19), asfloat(v27))); // 06fb8
        if (ex) v28 = asuint(mul_legacy(asfloat(v14), asfloat(v19))); // 06fbc
        if (ex) v26 = asuint(fsub(1.0f, asfloat(v26))); // 06fc0
        if (ex) v27 = asuint(fsub(asfloat(v27), asfloat(v29))); // 06fc4
        m2 = ex && (abs(asfloat(v27)) < asfloat(v28)); // 06fc8
        if (ex) v28 = m2 ? v26 : 0x3f800000u; // 06fd0
        ex = m16; // 06fd8
        if (ex) v22 = asuint(fadd(asfloat(v22), asfloat(v25))); // 06fdc
        if (ex) v25 = asuint(mul_legacy(asfloat(v25), asfloat(v12))); // 06fe0
        if (ex) v20 = asuint(fadd(asfloat(v20), asfloat(v23))); // 06fe4
        if (ex) v26 = asuint(mul_legacy(asfloat(v23), asfloat(v12))); // 06fe8
        s16 = 0x1b6u; // 06fec
        s17 = 0xc00000u; // 06ff0
        if (ex) v27 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v22))); // 06ff8
        s18 = 0x14000000u; // 07000
        if (ex) v23 = asuint(fmad(asfloat(v26), asfloat(v24), asfloat(v20))); // 07004
        s19 = 0x0u; // 0700c
        if (ex) v7 = asuint(mul_legacy(asfloat(v7), asfloat(v28))); // 07010
        if (ex) v28 = asuint(mul_legacy(asfloat(v19), asfloat(v12))); // 07014
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v23), asfloat(v27)), 0.0f); v29 = asuint(t.x); } // 07018
        if (ex) v23 = asuint(fadd(asfloat(v9), asfloat(v18))); // 07024
        if (ex) v27 = asuint(mul_legacy(asfloat(v18), asfloat(v12))); // 07028
        if (ex) v19 = asuint(fmad(asfloat(v27), asfloat(v24), asfloat(v23))); // 0702c
        m2 = ex && (0.0f > asfloat(v29)); // 07038
        if (ex) v18 = 0x7fffffffu & v29; // 07040
        m16 = m0 || m2; scc = m16; // 07048
        if (ex) v30 = m16 ? 0x3f800000u : 0x0u; // 0704c
        m16 = ex; // 07054
        if (ex) v9 = asuint(mul_legacy(asfloat(v30), asfloat(v17))); // 07058
        if (ex) v9 = m2 ? v13 : v9; // 0705c
        ex = ex && (0xffffffffu == v16); // 07064
        j_070b0 = j_070b0 || (!ex); live = !(!ex); // 07068
    }
    if (live) {
        if (ex) v29 = asuint(fadd(asfloat(s51), 1.0f)); // 0706c
        if (ex) v30 = m2 ? v15 : v21; // 07074
        m18 = ex; // 0707c
        if (ex) v31 = asuint(fsub(asfloat(v29), asfloat(v18))); // 07080
        if (ex) v32 = asuint(fsub(asfloat(v29), asfloat(v19))); // 07084
        if (ex) v29 = 0x3f800000u; // 07088
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 0708c
        ex = ex && (asfloat(v32) < asfloat(v30)); // 07090
        m2 = ex && (asfloat(v18) < asfloat(v19)); // 07094
        if (ex) v18 = m2 ? 0x0u : 0xbf800000u; // 0709c
        if (ex) v29 = asuint(fmad(asfloat(v9), asfloat(v18), 1.0f)); // 070a4
        ex = m18; // 070ac
    }
    live = live || j_070b0; // 070b0
    if (live) {
        ex = m16 && !ex; scc = ex; // 070b0
        if (ex) v19 = asuint(fmad(asfloat(v14), asfloat(v28), asfloat(v19))); // 070b4
        if (ex) v29 = asuint(mul_legacy(asfloat(v14), asfloat(v28))); // 070b8
        if (ex) v9 = asuint(fsub(1.0f, asfloat(v9))); // 070bc
        if (ex) v18 = asuint(fsub(asfloat(v19), asfloat(v18))); // 070c0
        m2 = ex && (abs(asfloat(v18)) < asfloat(v29)); // 070c4
        if (ex) v29 = m2 ? v9 : 0x3f800000u; // 070cc
        ex = m16; // 070d4
        if (ex) v18 = asuint(fadd(asfloat(v20), asfloat(v26))); // 070d8
        if (ex) v9 = asuint(fadd(asfloat(v22), asfloat(v25))); // 070dc
        if (ex) v19 = asuint(mul_legacy(asfloat(v25), asfloat(v12))); // 070e0
        if (ex) v20 = asuint(mul_legacy(asfloat(v26), asfloat(v12))); // 070e4
        s16 = 0x1b6u; // 070e8
        s17 = 0xc00000u; // 070ec
        s18 = 0x14000000u; // 070f4
        if (ex) v25 = asuint(fmad(asfloat(v19), asfloat(v24), asfloat(v9))); // 070f8
        if (ex) v22 = asuint(fmad(asfloat(v20), asfloat(v24), asfloat(v18))); // 07100
        s19 = 0x0u; // 07108
        if (ex) v23 = asuint(fadd(asfloat(v23), asfloat(v27))); // 0710c
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v22), asfloat(v25)), 0.0f); v30 = asuint(t.x); } // 07110
        if (ex) v25 = asuint(mul_legacy(asfloat(v27), asfloat(v12))); // 0711c
        if (ex) v26 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v23))); // 07120
        m2 = ex && (0.0f > asfloat(v30)); // 0712c
        m16 = m0 || m2; scc = m16; // 07134
        if (ex) v22 = m16 ? 0x3f800000u : 0x0u; // 07138
        m16 = ex; // 07140
        if (ex) v27 = asuint(mul_legacy(asfloat(v22), asfloat(v17))); // 07144
        if (ex) v22 = asuint(mul_legacy(asfloat(v7), asfloat(v29))); // 07148
        if (ex) v7 = asuint(mul_legacy(asfloat(v28), asfloat(v12))); // 0714c
        if (ex) v28 = 0x7fffffffu & v30; // 07150
        if (ex) v27 = m2 ? v13 : v27; // 07158
        ex = ex && (0xffffffffu == v16); // 07160
        j_071ac = j_071ac || (!ex); live = !(!ex); // 07164
    }
    if (live) {
        if (ex) v29 = asuint(fadd(asfloat(s51), 1.0f)); // 07168
        if (ex) v30 = m2 ? v15 : v21; // 07170
        m18 = ex; // 07178
        if (ex) v31 = asuint(fsub(asfloat(v29), asfloat(v28))); // 0717c
        if (ex) v32 = asuint(fsub(asfloat(v29), asfloat(v26))); // 07180
        if (ex) v29 = 0x3f800000u; // 07184
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 07188
        ex = ex && (asfloat(v32) < asfloat(v30)); // 0718c
        m2 = ex && (asfloat(v28) < asfloat(v26)); // 07190
        if (ex) v26 = m2 ? 0x0u : 0xbf800000u; // 07198
        if (ex) v29 = asuint(fmad(asfloat(v27), asfloat(v26), 1.0f)); // 071a0
        ex = m18; // 071a8
    }
    live = live || j_071ac; // 071ac
    if (live) {
        ex = m16 && !ex; scc = ex; // 071ac
        if (ex) v26 = asuint(fmad(asfloat(v14), asfloat(v7), asfloat(v26))); // 071b0
        if (ex) v29 = asuint(mul_legacy(asfloat(v14), asfloat(v7))); // 071b4
        if (ex) v27 = asuint(fsub(1.0f, asfloat(v27))); // 071b8
        if (ex) v26 = asuint(fsub(asfloat(v26), asfloat(v28))); // 071bc
        m2 = ex && (abs(asfloat(v26)) < asfloat(v29)); // 071c0
        if (ex) v29 = m2 ? v27 : 0x3f800000u; // 071c8
        ex = m16; // 071d0
        if (ex) v24 = asuint(mul_legacy(asfloat(v12), asfloat(v24))); // 071d4
        s16 = 0x1b6u; // 071d8
        s17 = 0xc00000u; // 071dc
        s18 = 0x14000000u; // 071e4
        s19 = 0x0u; // 071e8
        if (ex) v19 = asuint(fmad(asfloat(v24), asfloat(v19), asfloat(v19))); // 071ec
        if (ex) v20 = asuint(fmad(asfloat(v24), asfloat(v20), asfloat(v20))); // 071f0
        if (ex) v25 = asuint(fmad(asfloat(v24), asfloat(v25), asfloat(v25))); // 071f4
        if (ex) v22 = asuint(mul_legacy(asfloat(v22), asfloat(v29))); // 071f8
        if (ex) v19 = asuint(fadd(asfloat(v19), asfloat(v9))); // 071fc
        if (ex) v18 = asuint(fadd(asfloat(v20), asfloat(v18))); // 07200
        if (ex) v9 = asuint(fadd(asfloat(v25), asfloat(v23))); // 07204
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v18), asfloat(v19)), 0.0f); v18 = asuint(t.x); } // 07208
        m16 = ex; // 07214
        m2 = ex && (0.0f > asfloat(v18)); // 0721c
        if (ex) v18 = 0x7fffffffu & v18; // 07224
        m0 = m0 || m2; scc = m0; // 0722c
        if (ex) v19 = m0 ? 0x3f800000u : 0x0u; // 07230
        if (ex) v19 = asuint(mul_legacy(asfloat(v19), asfloat(v17))); // 07238
        if (ex) v13 = m2 ? v13 : v19; // 0723c
        ex = ex && (0xffffffffu == v16); // 07244
        j_07290 = j_07290 || (!ex); live = !(!ex); // 07248
    }
    if (live) {
        if (ex) v7 = asuint(fadd(asfloat(s51), 1.0f)); // 0724c
        if (ex) v15 = m2 ? v15 : v21; // 07254
        m2 = ex; // 0725c
        if (ex) v16 = asuint(fsub(asfloat(v7), asfloat(v18))); // 07260
        if (ex) v17 = asuint(fsub(asfloat(v7), asfloat(v9))); // 07264
        if (ex) v7 = 0x3f800000u; // 07268
        if (ex) v15 = asuint(mul_legacy(asfloat(v15), asfloat(v16))); // 0726c
        ex = ex && (asfloat(v17) < asfloat(v15)); // 07270
        m0 = ex && (asfloat(v18) < asfloat(v9)); // 07274
        if (ex) v7 = m0 ? 0x0u : 0xbf800000u; // 0727c
        if (ex) v7 = asuint(fmad(asfloat(v13), asfloat(v7), 1.0f)); // 07284
        ex = m2; // 0728c
    }
    live = live || j_07290; // 07290
    if (live) {
        ex = m16 && !ex; scc = ex; // 07290
        if (ex) v7 = asuint(mul_legacy(asfloat(v7), asfloat(v12))); // 07294
        if (ex) v12 = asuint(fsub(1.0f, asfloat(v13))); // 07298
        if (ex) v9 = asuint(fmad(asfloat(v14), asfloat(v7), asfloat(v9))); // 0729c
        if (ex) v7 = asuint(mul_legacy(asfloat(v14), asfloat(v7))); // 072a0
        if (ex) v9 = asuint(fsub(asfloat(v9), asfloat(v18))); // 072a4
        m0 = ex && (abs(asfloat(v9)) < asfloat(v7)); // 072a8
        if (ex) v7 = m0 ? v12 : 0x3f800000u; // 072b0
        ex = m16; // 072b8
        if (ex) v7 = asuint(mul_legacy(asfloat(v22), asfloat(v7))); // 072bc
    }
    live = live || j_072c0; // 072c0
    if (live) {
        ex = m6 && !ex; scc = ex; // 072c0
        j_07d14 = j_07d14 || (!ex); live = !(!ex); // 072c4
    }
    if (live) {
        m0 = ex; // 072c8
        ex = ex && (0xffffffffu == v16); // 072cc
        j_07310 = j_07310 || (!ex); live = !(!ex); // 072d0
    }
    if (live) {
        if (ex) v18 = asuint(fadd(asfloat(s51), 1.0f)); // 072d4
        if (ex) v31 = vcc ? v15 : v21; // 072dc
        m2 = ex; // 072e0
        if (ex) v32 = asuint(fsub(asfloat(v18), asfloat(v30))); // 072e4
        if (ex) v33 = asuint(fsub(asfloat(v18), asfloat(v26))); // 072e8
        if (ex) v18 = 0x3f800000u; // 072ec
        if (ex) v31 = asuint(mul_legacy(asfloat(v31), asfloat(v32))); // 072f0
        ex = ex && (asfloat(v33) < asfloat(v31)); // 072f4
        vcc = ex && (asfloat(v30) < asfloat(v26)); // 072f8
        if (ex) v18 = vcc ? 0x0u : 0xbf800000u; // 072fc
        if (ex) v18 = asuint(fmad(asfloat(v18), asfloat(v29), 1.0f)); // 07304
        ex = m2; // 0730c
    }
    live = live || j_07310; // 07310
    if (live) {
        ex = m0 && !ex; scc = ex; // 07310
        if (ex) v26 = asuint(fmad(asfloat(v14), asfloat(v23), asfloat(v26))); // 07314
        if (ex) v18 = asuint(mul_legacy(asfloat(v14), asfloat(v23))); // 07318
        if (ex) v29 = asuint(fsub(1.0f, asfloat(v29))); // 0731c
        if (ex) v26 = asuint(fsub(asfloat(v26), asfloat(v30))); // 07320
        vcc = ex && (abs(asfloat(v26)) < asfloat(v18)); // 07324
        if (ex) v18 = vcc ? v29 : 0x3f800000u; // 0732c
        ex = m0; // 07330
        if (ex) v26 = asuint(fadd(asfloat(v7), asfloat(v27))); // 07334
        if (ex) v27 = asuint(mul_legacy(asfloat(v27), asfloat(v12))); // 07338
        if (ex) v29 = asuint(fadd(asfloat(v9), asfloat(v25))); // 0733c
        if (ex) v30 = asuint(mul_legacy(asfloat(v25), asfloat(v12))); // 07340
        s0 = 0x1b6u; // 07344
        s1 = 0xc00000u; // 07348
        if (ex) v7 = asuint(fmad(asfloat(v27), asfloat(v24), asfloat(v26))); // 07350
        s2 = 0x14000000u; // 07358
        if (ex) v9 = asuint(fmad(asfloat(v30), asfloat(v24), asfloat(v29))); // 0735c
        s3 = 0x0u; // 07364
        if (ex) v25 = asuint(fadd(asfloat(v22), asfloat(v28))); // 07368
        if (ex) v31 = asuint(mul_legacy(asfloat(v28), asfloat(v12))); // 0736c
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v7), asfloat(v9)), 0.0f); v9 = asuint(t.x); } // 07370
        if (ex) v7 = asuint(mul_legacy(asfloat(v23), asfloat(v12))); // 0737c
        m0 = ex; // 07380
        if (ex) v22 = asuint(fmad(asfloat(v31), asfloat(v24), asfloat(v25))); // 07384
        vcc = ex && (0.0f > asfloat(v9)); // 07390
        if (ex) v23 = 0x7fffffffu & v9; // 07394
        if (ex) v9 = vcc ? v13 : v17; // 0739c
        ex = ex && (0xffffffffu == v16); // 073a0
        j_073e4 = j_073e4 || (!ex); live = !(!ex); // 073a4
    }
    if (live) {
        if (ex) v28 = asuint(fadd(asfloat(s51), 1.0f)); // 073a8
        if (ex) v32 = vcc ? v15 : v21; // 073b0
        m2 = ex; // 073b4
        if (ex) v33 = asuint(fsub(asfloat(v28), asfloat(v23))); // 073b8
        if (ex) v28 = asuint(fsub(asfloat(v28), asfloat(v22))); // 073bc
        if (ex) v33 = asuint(mul_legacy(asfloat(v32), asfloat(v33))); // 073c0
        if (ex) v32 = 0x3f800000u; // 073c4
        ex = ex && (asfloat(v28) < asfloat(v33)); // 073c8
        vcc = ex && (asfloat(v23) < asfloat(v22)); // 073cc
        if (ex) v22 = vcc ? 0x0u : 0xbf800000u; // 073d0
        if (ex) v32 = asuint(fmad(asfloat(v22), asfloat(v9), 1.0f)); // 073d8
        ex = m2; // 073e0
    }
    live = live || j_073e4; // 073e4
    if (live) {
        ex = m0 && !ex; scc = ex; // 073e4
        if (ex) v22 = asuint(fmad(asfloat(v14), asfloat(v7), asfloat(v22))); // 073e8
        if (ex) v28 = asuint(mul_legacy(asfloat(v14), asfloat(v7))); // 073ec
        if (ex) v9 = asuint(fsub(1.0f, asfloat(v9))); // 073f0
        if (ex) v22 = asuint(fsub(asfloat(v22), asfloat(v23))); // 073f4
        vcc = ex && (abs(asfloat(v22)) < asfloat(v28)); // 073f8
        if (ex) v32 = vcc ? v9 : 0x3f800000u; // 07400
        ex = m0; // 07404
        if (ex) v9 = asuint(fadd(asfloat(v26), asfloat(v27))); // 07408
        if (ex) v22 = asuint(fadd(asfloat(v29), asfloat(v30))); // 0740c
        if (ex) v26 = asuint(mul_legacy(asfloat(v27), asfloat(v12))); // 07410
        if (ex) v28 = asuint(mul_legacy(asfloat(v30), asfloat(v12))); // 07414
        s0 = 0x1b6u; // 07418
        s1 = 0xc00000u; // 0741c
        s2 = 0x14000000u; // 07424
        if (ex) v23 = asuint(fmad(asfloat(v26), asfloat(v24), asfloat(v9))); // 07428
        if (ex) v27 = asuint(fmad(asfloat(v28), asfloat(v24), asfloat(v22))); // 07430
        s3 = 0x0u; // 07438
        if (ex) v29 = asuint(mul_legacy(asfloat(v31), asfloat(v12))); // 0743c
        if (ex) v30 = asuint(mul_legacy(asfloat(v7), asfloat(v12))); // 07440
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v23), asfloat(v27)), 0.0f); v27 = asuint(t.x); } // 07444
        if (ex) v23 = asuint(fadd(asfloat(v25), asfloat(v31))); // 07450
        if (ex) v25 = asuint(mul_legacy(asfloat(v32), asfloat(v18))); // 07454
        m0 = ex; // 07458
        if (ex) v7 = asuint(fmad(asfloat(v29), asfloat(v24), asfloat(v23))); // 0745c
        vcc = ex && (0.0f > asfloat(v27)); // 07468
        if (ex) v27 = 0x7fffffffu & v27; // 0746c
        if (ex) v18 = vcc ? v13 : v17; // 07474
        ex = ex && (0xffffffffu == v16); // 07478
        j_074bc = j_074bc || (!ex); live = !(!ex); // 0747c
    }
    if (live) {
        if (ex) v31 = asuint(fadd(asfloat(s51), 1.0f)); // 07480
        if (ex) v32 = vcc ? v15 : v21; // 07488
        m2 = ex; // 0748c
        if (ex) v33 = asuint(fsub(asfloat(v31), asfloat(v27))); // 07490
        if (ex) v34 = asuint(fsub(asfloat(v31), asfloat(v7))); // 07494
        if (ex) v31 = 0x3f800000u; // 07498
        if (ex) v32 = asuint(mul_legacy(asfloat(v32), asfloat(v33))); // 0749c
        ex = ex && (asfloat(v34) < asfloat(v32)); // 074a0
        vcc = ex && (asfloat(v27) < asfloat(v7)); // 074a4
        if (ex) v7 = vcc ? 0x0u : 0xbf800000u; // 074a8
        if (ex) v31 = asuint(fmad(asfloat(v7), asfloat(v18), 1.0f)); // 074b0
        ex = m2; // 074b8
    }
    live = live || j_074bc; // 074bc
    if (live) {
        ex = m0 && !ex; scc = ex; // 074bc
        if (ex) v7 = asuint(fmad(asfloat(v14), asfloat(v30), asfloat(v7))); // 074c0
        if (ex) v31 = asuint(mul_legacy(asfloat(v14), asfloat(v30))); // 074c4
        if (ex) v18 = asuint(fsub(1.0f, asfloat(v18))); // 074c8
        if (ex) v7 = asuint(fsub(asfloat(v7), asfloat(v27))); // 074cc
        vcc = ex && (abs(asfloat(v7)) < asfloat(v31)); // 074d0
        if (ex) v31 = vcc ? v18 : 0x3f800000u; // 074d8
        ex = m0; // 074dc
        if (ex) v7 = asuint(fadd(asfloat(v9), asfloat(v26))); // 074e0
        if (ex) v27 = asuint(fadd(asfloat(v22), asfloat(v28))); // 074e4
        if (ex) v9 = asuint(mul_legacy(asfloat(v26), asfloat(v12))); // 074e8
        if (ex) v18 = asuint(mul_legacy(asfloat(v28), asfloat(v12))); // 074ec
        s0 = 0x1b6u; // 074f0
        s1 = 0xc00000u; // 074f4
        s2 = 0x14000000u; // 074fc
        if (ex) v22 = asuint(fmad(asfloat(v9), asfloat(v24), asfloat(v7))); // 07500
        if (ex) v26 = asuint(fmad(asfloat(v18), asfloat(v24), asfloat(v27))); // 07508
        s3 = 0x0u; // 07510
        if (ex) v28 = asuint(mul_legacy(asfloat(v25), asfloat(v31))); // 07514
        if (ex) v25 = asuint(mul_legacy(asfloat(v30), asfloat(v12))); // 07518
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v22), asfloat(v26)), 0.0f); v26 = asuint(t.x); } // 0751c
        if (ex) v22 = asuint(fadd(asfloat(v23), asfloat(v29))); // 07528
        if (ex) v23 = asuint(mul_legacy(asfloat(v29), asfloat(v12))); // 0752c
        m0 = ex; // 07530
        if (ex) v30 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v22))); // 07534
        vcc = ex && (0.0f > asfloat(v26)); // 07540
        if (ex) v31 = 0x7fffffffu & v26; // 07544
        if (ex) v26 = vcc ? v13 : v17; // 0754c
        ex = ex && (0xffffffffu == v16); // 07550
        j_07594 = j_07594 || (!ex); live = !(!ex); // 07554
    }
    if (live) {
        if (ex) v29 = asuint(fadd(asfloat(s51), 1.0f)); // 07558
        if (ex) v32 = vcc ? v15 : v21; // 07560
        m2 = ex; // 07564
        if (ex) v33 = asuint(fsub(asfloat(v29), asfloat(v31))); // 07568
        if (ex) v34 = asuint(fsub(asfloat(v29), asfloat(v30))); // 0756c
        if (ex) v29 = 0x3f800000u; // 07570
        if (ex) v32 = asuint(mul_legacy(asfloat(v32), asfloat(v33))); // 07574
        ex = ex && (asfloat(v34) < asfloat(v32)); // 07578
        vcc = ex && (asfloat(v31) < asfloat(v30)); // 0757c
        if (ex) v29 = vcc ? 0x0u : 0xbf800000u; // 07580
        if (ex) v29 = asuint(fmad(asfloat(v29), asfloat(v26), 1.0f)); // 07588
        ex = m2; // 07590
    }
    live = live || j_07594; // 07594
    if (live) {
        ex = m0 && !ex; scc = ex; // 07594
        if (ex) v30 = asuint(fmad(asfloat(v14), asfloat(v25), asfloat(v30))); // 07598
        if (ex) v29 = asuint(mul_legacy(asfloat(v14), asfloat(v25))); // 0759c
        if (ex) v26 = asuint(fsub(1.0f, asfloat(v26))); // 075a0
        if (ex) v30 = asuint(fsub(asfloat(v30), asfloat(v31))); // 075a4
        vcc = ex && (abs(asfloat(v30)) < asfloat(v29)); // 075a8
        if (ex) v29 = vcc ? v26 : 0x3f800000u; // 075b0
        ex = m0; // 075b4
        if (ex) v26 = asuint(fadd(asfloat(v7), asfloat(v9))); // 075c0
        if (ex) v27 = asuint(fadd(asfloat(v27), asfloat(v18))); // 075c4
        s0 = 0x1b6u; // 075c8
        s1 = 0xc00000u; // 075cc
        s2 = 0x14000000u; // 075d4
        if (ex) v7 = asuint(fsub(asfloat(v20), asfloat(v26))); // 075d8
        if (ex) v19 = asuint(fsub(asfloat(v19), asfloat(v27))); // 075dc
        s3 = 0x0u; // 075e0
        if (ex) v20 = asuint(fmad(asfloat(v7), asfloat(v24), asfloat(v26))); // 075e4
        if (ex) v19 = asuint(fmad(asfloat(v19), asfloat(v24), asfloat(v27))); // 075ec
        if (ex) { float4 t = tex(e_0_540).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v20), asfloat(v19)), 0.0f); v7 = asuint(t.x); } // 075f8
        vcc = ex && (0.0f > asfloat(v7)); // 07608
        if (ex) v7 = asuint(mul_legacy(asfloat(v28), asfloat(v29))); // 0760c
    }
    // ---- exchange 1: the s_bcnt1 of VCC at 07610 and its branch, over the console wave of 64 (threads
    // 64 w .. 64 w + 63 of the group): a thread that is at 07610 with its VCC bit set marks its console
    // wave's word; after the barrier every thread reads its wave's word. ----
    if (live && vcc) wave_flags[1u * 4u + (gi >> 6u)] = 1u;
    GroupMemoryBarrierWithGroupSync();
    bool wave_any1 = wave_flags[1u * 4u + (gi >> 6u)] != 0u;
    if (live) {
        scc = wave_any1; s16 = scc ? 1u : 0u; // s_bcnt1 of VCC over the console wave: the exchange above // 07610
        j_07d14 = j_07d14 || (!scc); live = !(!scc); // 07614
    }
    if (live) {
        if (ex) v29 = asuint(fmul(asfloat(v12), asfloat(v9))); // 07618
        if (ex) v28 = asuint(fmul(asfloat(v12), asfloat(v18))); // 0761c
        if (ex) v20 = asuint(fadd(asfloat(v22), asfloat(v23))); // 07620
        if (ex) v22 = asuint(fmul(asfloat(v12), asfloat(v23))); // 07624
        if (ex) v9 = asuint(fmul(asfloat(v12), asfloat(v25))); // 07628
        if (ex) v18 = asuint(fmad(asfloat(v29), asfloat(v24), asfloat(v26))); // 0762c
        if (ex) v19 = asuint(fmad(asfloat(v28), asfloat(v24), asfloat(v27))); // 07634
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v18), asfloat(v19)), 0.0f); v19 = asuint(t.x); } // 0763c
        m0 = ex; // 07648
        vcc = ex && (0.0f > asfloat(v19)); // 07650
        if (ex) v23 = 0x7fffffffu & v19; // 07654
        if (ex) v18 = vcc ? 0x3f800000u : 0x0u; // 0765c
        if (ex) v30 = asuint(mul_legacy(asfloat(v18), asfloat(v17))); // 07664
        if (ex) v18 = asuint(fmad(asfloat(v22), asfloat(v24), asfloat(v20))); // 07668
        if (ex) v19 = vcc ? v13 : v30; // 07670
        ex = ex && (0xffffffffu == v16); // 07674
        j_076b8 = j_076b8 || (!ex); live = !(!ex); // 07678
    }
    if (live) {
        if (ex) v25 = asuint(fadd(asfloat(s51), 1.0f)); // 0767c
        if (ex) v30 = vcc ? v15 : v21; // 07684
        m2 = ex; // 07688
        if (ex) v31 = asuint(fsub(asfloat(v25), asfloat(v23))); // 0768c
        if (ex) v25 = asuint(fsub(asfloat(v25), asfloat(v18))); // 07690
        if (ex) v31 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 07694
        if (ex) v30 = 0x3f800000u; // 07698
        ex = ex && (asfloat(v25) < asfloat(v31)); // 0769c
        vcc = ex && (asfloat(v23) < asfloat(v18)); // 076a0
        if (ex) v18 = vcc ? 0x0u : 0xbf800000u; // 076a4
        if (ex) v30 = asuint(fmad(asfloat(v19), asfloat(v18), 1.0f)); // 076ac
        ex = m2; // 076b4
    }
    live = live || j_076b8; // 076b8
    if (live) {
        ex = m0 && !ex; scc = ex; // 076b8
        if (ex) v18 = asuint(fmad(asfloat(v9), asfloat(v14), asfloat(v18))); // 076bc
        if (ex) v25 = asuint(mul_legacy(asfloat(v9), asfloat(v14))); // 076c0
        if (ex) v19 = asuint(fsub(1.0f, asfloat(v19))); // 076c4
        if (ex) v18 = asuint(fsub(asfloat(v18), asfloat(v23))); // 076c8
        vcc = ex && (abs(asfloat(v18)) < asfloat(v25)); // 076cc
        if (ex) v30 = vcc ? v19 : 0x3f800000u; // 076d4
        ex = m0; // 076d8
        if (ex) v18 = asuint(fadd(asfloat(v26), asfloat(v29))); // 076dc
        if (ex) v25 = asuint(fmul(asfloat(v12), asfloat(v29))); // 076e0
        if (ex) v19 = asuint(fadd(asfloat(v27), asfloat(v28))); // 076e4
        if (ex) v23 = asuint(fmul(asfloat(v12), asfloat(v28))); // 076e8
        s0 = 0x1b6u; // 076ec
        s1 = 0xc00000u; // 076f0
        if (ex) v26 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v18))); // 076f8
        s2 = 0x14000000u; // 07700
        if (ex) v27 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v19))); // 07704
        s3 = 0x0u; // 0770c
        if (ex) v20 = asuint(fadd(asfloat(v20), asfloat(v22))); // 07710
        if (ex) v22 = asuint(fmul(asfloat(v12), asfloat(v22))); // 07714
        if (ex) v7 = asuint(mul_legacy(asfloat(v30), asfloat(v7))); // 07718
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v26), asfloat(v27)), 0.0f); v26 = asuint(t.x); } // 0771c
        if (ex) v9 = asuint(fmul(asfloat(v12), asfloat(v9))); // 07728
        m0 = ex; // 0772c
        if (ex) v29 = asuint(fmad(asfloat(v22), asfloat(v24), asfloat(v20))); // 07730
        vcc = ex && (0.0f > asfloat(v26)); // 0773c
        if (ex) v28 = 0x7fffffffu & v26; // 07740
        if (ex) v27 = vcc ? 0x3f800000u : 0x0u; // 07748
        if (ex) v27 = asuint(mul_legacy(asfloat(v27), asfloat(v17))); // 07750
        if (ex) v27 = vcc ? v13 : v27; // 07754
        ex = ex && (0xffffffffu == v16); // 07758
        j_0779c = j_0779c || (!ex); live = !(!ex); // 0775c
    }
    if (live) {
        if (ex) v26 = asuint(fadd(asfloat(s51), 1.0f)); // 07760
        if (ex) v30 = vcc ? v15 : v21; // 07768
        m2 = ex; // 0776c
        if (ex) v31 = asuint(fsub(asfloat(v26), asfloat(v28))); // 07770
        if (ex) v32 = asuint(fsub(asfloat(v26), asfloat(v29))); // 07774
        if (ex) v26 = 0x3f800000u; // 07778
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 0777c
        ex = ex && (asfloat(v32) < asfloat(v30)); // 07780
        vcc = ex && (asfloat(v28) < asfloat(v29)); // 07784
        if (ex) v26 = vcc ? 0x0u : 0xbf800000u; // 07788
        if (ex) v26 = asuint(fmad(asfloat(v27), asfloat(v26), 1.0f)); // 07790
        ex = m2; // 07798
    }
    live = live || j_0779c; // 0779c
    if (live) {
        ex = m0 && !ex; scc = ex; // 0779c
        if (ex) v29 = asuint(fmad(asfloat(v9), asfloat(v14), asfloat(v29))); // 077a0
        if (ex) v26 = asuint(mul_legacy(asfloat(v9), asfloat(v14))); // 077a4
        if (ex) v27 = asuint(fsub(1.0f, asfloat(v27))); // 077a8
        if (ex) v28 = asuint(fsub(asfloat(v29), asfloat(v28))); // 077ac
        vcc = ex && (abs(asfloat(v28)) < asfloat(v26)); // 077b0
        if (ex) v26 = vcc ? v27 : 0x3f800000u; // 077b8
        ex = m0; // 077bc
        if (ex) v18 = asuint(fadd(asfloat(v18), asfloat(v25))); // 077c0
        if (ex) v19 = asuint(fadd(asfloat(v19), asfloat(v23))); // 077c4
        if (ex) v25 = asuint(fmul(asfloat(v12), asfloat(v25))); // 077c8
        if (ex) v23 = asuint(fmul(asfloat(v12), asfloat(v23))); // 077cc
        s0 = 0x1b6u; // 077d0
        s1 = 0xc00000u; // 077d4
        s2 = 0x14000000u; // 077dc
        if (ex) v27 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v18))); // 077e0
        if (ex) v28 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v19))); // 077e8
        s3 = 0x0u; // 077f0
        if (ex) v20 = asuint(fadd(asfloat(v20), asfloat(v22))); // 077f4
        if (ex) v22 = asuint(fmul(asfloat(v12), asfloat(v22))); // 077f8
        if (ex) v7 = asuint(mul_legacy(asfloat(v26), asfloat(v7))); // 077fc
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v27), asfloat(v28)), 0.0f); v27 = asuint(t.x); } // 07800
        if (ex) v9 = asuint(fmul(asfloat(v12), asfloat(v9))); // 0780c
        m0 = ex; // 07810
        vcc = ex && (0.0f > asfloat(v27)); // 07818
        if (ex) v29 = 0x7fffffffu & v27; // 0781c
        if (ex) v28 = vcc ? 0x3f800000u : 0x0u; // 07824
        if (ex) v30 = asuint(mul_legacy(asfloat(v28), asfloat(v17))); // 0782c
        if (ex) v28 = asuint(fmad(asfloat(v22), asfloat(v24), asfloat(v20))); // 07830
        if (ex) v27 = vcc ? v13 : v30; // 07838
        ex = ex && (0xffffffffu == v16); // 0783c
        j_07880 = j_07880 || (!ex); live = !(!ex); // 07840
    }
    if (live) {
        if (ex) v26 = asuint(fadd(asfloat(s51), 1.0f)); // 07844
        if (ex) v30 = vcc ? v15 : v21; // 0784c
        m2 = ex; // 07850
        if (ex) v31 = asuint(fsub(asfloat(v26), asfloat(v29))); // 07854
        if (ex) v32 = asuint(fsub(asfloat(v26), asfloat(v28))); // 07858
        if (ex) v26 = 0x3f800000u; // 0785c
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 07860
        ex = ex && (asfloat(v32) < asfloat(v30)); // 07864
        vcc = ex && (asfloat(v29) < asfloat(v28)); // 07868
        if (ex) v26 = vcc ? 0x0u : 0xbf800000u; // 0786c
        if (ex) v26 = asuint(fmad(asfloat(v27), asfloat(v26), 1.0f)); // 07874
        ex = m2; // 0787c
    }
    live = live || j_07880; // 07880
    if (live) {
        ex = m0 && !ex; scc = ex; // 07880
        if (ex) v28 = asuint(fmad(asfloat(v9), asfloat(v14), asfloat(v28))); // 07884
        if (ex) v26 = asuint(mul_legacy(asfloat(v9), asfloat(v14))); // 07888
        if (ex) v27 = asuint(fsub(1.0f, asfloat(v27))); // 0788c
        if (ex) v28 = asuint(fsub(asfloat(v28), asfloat(v29))); // 07890
        vcc = ex && (abs(asfloat(v28)) < asfloat(v26)); // 07894
        if (ex) v26 = vcc ? v27 : 0x3f800000u; // 0789c
        ex = m0; // 078a0
        if (ex) v18 = asuint(fadd(asfloat(v18), asfloat(v25))); // 078a4
        if (ex) v19 = asuint(fadd(asfloat(v19), asfloat(v23))); // 078a8
        if (ex) v25 = asuint(fmul(asfloat(v12), asfloat(v25))); // 078ac
        if (ex) v23 = asuint(fmul(asfloat(v12), asfloat(v23))); // 078b0
        s0 = 0x1b6u; // 078b4
        s1 = 0xc00000u; // 078b8
        s2 = 0x14000000u; // 078c0
        if (ex) v27 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v18))); // 078c4
        if (ex) v28 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v19))); // 078cc
        s3 = 0x0u; // 078d4
        if (ex) v20 = asuint(fadd(asfloat(v20), asfloat(v22))); // 078d8
        if (ex) v22 = asuint(fmul(asfloat(v12), asfloat(v22))); // 078dc
        if (ex) v7 = asuint(mul_legacy(asfloat(v26), asfloat(v7))); // 078e0
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v27), asfloat(v28)), 0.0f); v28 = asuint(t.x); } // 078e4
        if (ex) v9 = asuint(fmul(asfloat(v12), asfloat(v9))); // 078f0
        m0 = ex; // 078f4
        vcc = ex && (0.0f > asfloat(v28)); // 078fc
        if (ex) v29 = 0x7fffffffu & v28; // 07900
        if (ex) v27 = vcc ? 0x3f800000u : 0x0u; // 07908
        if (ex) v30 = asuint(mul_legacy(asfloat(v27), asfloat(v17))); // 07910
        if (ex) v27 = asuint(fmad(asfloat(v22), asfloat(v24), asfloat(v20))); // 07914
        if (ex) v28 = vcc ? v13 : v30; // 0791c
        ex = ex && (0xffffffffu == v16); // 07920
        j_07964 = j_07964 || (!ex); live = !(!ex); // 07924
    }
    if (live) {
        if (ex) v26 = asuint(fadd(asfloat(s51), 1.0f)); // 07928
        if (ex) v30 = vcc ? v15 : v21; // 07930
        m2 = ex; // 07934
        if (ex) v31 = asuint(fsub(asfloat(v26), asfloat(v29))); // 07938
        if (ex) v32 = asuint(fsub(asfloat(v26), asfloat(v27))); // 0793c
        if (ex) v26 = 0x3f800000u; // 07940
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 07944
        ex = ex && (asfloat(v32) < asfloat(v30)); // 07948
        vcc = ex && (asfloat(v29) < asfloat(v27)); // 0794c
        if (ex) v26 = vcc ? 0x0u : 0xbf800000u; // 07950
        if (ex) v26 = asuint(fmad(asfloat(v28), asfloat(v26), 1.0f)); // 07958
        ex = m2; // 07960
    }
    live = live || j_07964; // 07964
    if (live) {
        ex = m0 && !ex; scc = ex; // 07964
        if (ex) v27 = asuint(fmad(asfloat(v9), asfloat(v14), asfloat(v27))); // 07968
        if (ex) v26 = asuint(mul_legacy(asfloat(v9), asfloat(v14))); // 0796c
        if (ex) v28 = asuint(fsub(1.0f, asfloat(v28))); // 07970
        if (ex) v27 = asuint(fsub(asfloat(v27), asfloat(v29))); // 07974
        vcc = ex && (abs(asfloat(v27)) < asfloat(v26)); // 07978
        if (ex) v26 = vcc ? v28 : 0x3f800000u; // 07980
        ex = m0; // 07984
        if (ex) v18 = asuint(fadd(asfloat(v18), asfloat(v25))); // 07988
        if (ex) v19 = asuint(fadd(asfloat(v19), asfloat(v23))); // 0798c
        if (ex) v25 = asuint(fmul(asfloat(v12), asfloat(v25))); // 07990
        if (ex) v23 = asuint(fmul(asfloat(v12), asfloat(v23))); // 07994
        s0 = 0x1b6u; // 07998
        s1 = 0xc00000u; // 0799c
        s2 = 0x14000000u; // 079a4
        if (ex) v27 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v18))); // 079a8
        if (ex) v28 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v19))); // 079b0
        s3 = 0x0u; // 079b8
        if (ex) v20 = asuint(fadd(asfloat(v20), asfloat(v22))); // 079bc
        if (ex) v22 = asuint(fmul(asfloat(v12), asfloat(v22))); // 079c0
        if (ex) v7 = asuint(mul_legacy(asfloat(v26), asfloat(v7))); // 079c4
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v27), asfloat(v28)), 0.0f); v27 = asuint(t.x); } // 079c8
        if (ex) v9 = asuint(fmul(asfloat(v12), asfloat(v9))); // 079d4
        m0 = ex; // 079d8
        vcc = ex && (0.0f > asfloat(v27)); // 079e0
        if (ex) v29 = 0x7fffffffu & v27; // 079e4
        if (ex) v28 = vcc ? 0x3f800000u : 0x0u; // 079ec
        if (ex) v30 = asuint(mul_legacy(asfloat(v28), asfloat(v17))); // 079f4
        if (ex) v28 = asuint(fmad(asfloat(v22), asfloat(v24), asfloat(v20))); // 079f8
        if (ex) v27 = vcc ? v13 : v30; // 07a00
        ex = ex && (0xffffffffu == v16); // 07a04
        j_07a48 = j_07a48 || (!ex); live = !(!ex); // 07a08
    }
    if (live) {
        if (ex) v26 = asuint(fadd(asfloat(s51), 1.0f)); // 07a0c
        if (ex) v30 = vcc ? v15 : v21; // 07a14
        m2 = ex; // 07a18
        if (ex) v31 = asuint(fsub(asfloat(v26), asfloat(v29))); // 07a1c
        if (ex) v32 = asuint(fsub(asfloat(v26), asfloat(v28))); // 07a20
        if (ex) v26 = 0x3f800000u; // 07a24
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 07a28
        ex = ex && (asfloat(v32) < asfloat(v30)); // 07a2c
        vcc = ex && (asfloat(v29) < asfloat(v28)); // 07a30
        if (ex) v26 = vcc ? 0x0u : 0xbf800000u; // 07a34
        if (ex) v26 = asuint(fmad(asfloat(v27), asfloat(v26), 1.0f)); // 07a3c
        ex = m2; // 07a44
    }
    live = live || j_07a48; // 07a48
    if (live) {
        ex = m0 && !ex; scc = ex; // 07a48
        if (ex) v28 = asuint(fmad(asfloat(v9), asfloat(v14), asfloat(v28))); // 07a4c
        if (ex) v26 = asuint(mul_legacy(asfloat(v9), asfloat(v14))); // 07a50
        if (ex) v27 = asuint(fsub(1.0f, asfloat(v27))); // 07a54
        if (ex) v28 = asuint(fsub(asfloat(v28), asfloat(v29))); // 07a58
        vcc = ex && (abs(asfloat(v28)) < asfloat(v26)); // 07a5c
        if (ex) v26 = vcc ? v27 : 0x3f800000u; // 07a64
        ex = m0; // 07a68
        if (ex) v18 = asuint(fadd(asfloat(v18), asfloat(v25))); // 07a6c
        if (ex) v19 = asuint(fadd(asfloat(v19), asfloat(v23))); // 07a70
        if (ex) v25 = asuint(fmul(asfloat(v12), asfloat(v25))); // 07a74
        if (ex) v23 = asuint(fmul(asfloat(v12), asfloat(v23))); // 07a78
        s0 = 0x1b6u; // 07a7c
        s1 = 0xc00000u; // 07a80
        s2 = 0x14000000u; // 07a88
        if (ex) v27 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v18))); // 07a8c
        if (ex) v28 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v19))); // 07a94
        s3 = 0x0u; // 07a9c
        if (ex) v20 = asuint(fadd(asfloat(v20), asfloat(v22))); // 07aa0
        if (ex) v22 = asuint(fmul(asfloat(v12), asfloat(v22))); // 07aa4
        if (ex) v7 = asuint(mul_legacy(asfloat(v26), asfloat(v7))); // 07aa8
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v27), asfloat(v28)), 0.0f); v27 = asuint(t.x); } // 07aac
        if (ex) v9 = asuint(fmul(asfloat(v12), asfloat(v9))); // 07ab8
        m0 = ex; // 07abc
        if (ex) v29 = asuint(fmad(asfloat(v22), asfloat(v24), asfloat(v20))); // 07ac0
        vcc = ex && (0.0f > asfloat(v27)); // 07acc
        if (ex) v28 = vcc ? 0x3f800000u : 0x0u; // 07ad0
        if (ex) v30 = asuint(mul_legacy(asfloat(v28), asfloat(v17))); // 07ad8
        if (ex) v28 = 0x7fffffffu & v27; // 07adc
        if (ex) v26 = vcc ? v13 : v30; // 07ae4
        ex = ex && (0xffffffffu == v16); // 07ae8
        j_07b2c = j_07b2c || (!ex); live = !(!ex); // 07aec
    }
    if (live) {
        if (ex) v27 = asuint(fadd(asfloat(s51), 1.0f)); // 07af0
        if (ex) v30 = vcc ? v15 : v21; // 07af8
        m2 = ex; // 07afc
        if (ex) v31 = asuint(fsub(asfloat(v27), asfloat(v28))); // 07b00
        if (ex) v32 = asuint(fsub(asfloat(v27), asfloat(v29))); // 07b04
        if (ex) v27 = 0x3f800000u; // 07b08
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 07b0c
        ex = ex && (asfloat(v32) < asfloat(v30)); // 07b10
        vcc = ex && (asfloat(v28) < asfloat(v29)); // 07b14
        if (ex) v27 = vcc ? 0x0u : 0xbf800000u; // 07b18
        if (ex) v27 = asuint(fmad(asfloat(v26), asfloat(v27), 1.0f)); // 07b20
        ex = m2; // 07b28
    }
    live = live || j_07b2c; // 07b2c
    if (live) {
        ex = m0 && !ex; scc = ex; // 07b2c
        if (ex) v29 = asuint(fmad(asfloat(v9), asfloat(v14), asfloat(v29))); // 07b30
        if (ex) v27 = asuint(mul_legacy(asfloat(v9), asfloat(v14))); // 07b34
        if (ex) v26 = asuint(fsub(1.0f, asfloat(v26))); // 07b38
        if (ex) v28 = asuint(fsub(asfloat(v29), asfloat(v28))); // 07b3c
        vcc = ex && (abs(asfloat(v28)) < asfloat(v27)); // 07b40
        if (ex) v27 = vcc ? v26 : 0x3f800000u; // 07b48
        ex = m0; // 07b4c
        if (ex) v26 = asuint(fadd(asfloat(v18), asfloat(v25))); // 07b50
        if (ex) v19 = asuint(fadd(asfloat(v19), asfloat(v23))); // 07b54
        if (ex) v25 = asuint(fmul(asfloat(v12), asfloat(v25))); // 07b58
        if (ex) v23 = asuint(fmul(asfloat(v12), asfloat(v23))); // 07b5c
        s0 = 0x1b6u; // 07b60
        s1 = 0xc00000u; // 07b64
        s2 = 0x14000000u; // 07b6c
        if (ex) v18 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v26))); // 07b70
        if (ex) v28 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v19))); // 07b78
        s3 = 0x0u; // 07b80
        if (ex) v20 = asuint(fadd(asfloat(v20), asfloat(v22))); // 07b84
        if (ex) v22 = asuint(fmul(asfloat(v12), asfloat(v22))); // 07b88
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v18), asfloat(v28)), 0.0f); v28 = asuint(t.x); } // 07b8c
        m0 = ex; // 07b9c
        if (ex) v29 = asuint(fmad(asfloat(v22), asfloat(v24), asfloat(v20))); // 07ba0
        vcc = ex && (0.0f > asfloat(v28)); // 07bac
        if (ex) v28 = 0x7fffffffu & v28; // 07bb0
        if (ex) v18 = vcc ? 0x3f800000u : 0x0u; // 07bb8
        if (ex) v30 = asuint(mul_legacy(asfloat(v18), asfloat(v17))); // 07bc0
        if (ex) v18 = asuint(mul_legacy(asfloat(v27), asfloat(v7))); // 07bc4
        if (ex) v7 = asuint(fmul(asfloat(v12), asfloat(v9))); // 07bc8
        if (ex) v27 = vcc ? v13 : v30; // 07bcc
        ex = ex && (0xffffffffu == v16); // 07bd0
        j_07c14 = j_07c14 || (!ex); live = !(!ex); // 07bd4
    }
    if (live) {
        if (ex) v9 = asuint(fadd(asfloat(s51), 1.0f)); // 07bd8
        if (ex) v30 = vcc ? v15 : v21; // 07be0
        m2 = ex; // 07be4
        if (ex) v31 = asuint(fsub(asfloat(v9), asfloat(v28))); // 07be8
        if (ex) v32 = asuint(fsub(asfloat(v9), asfloat(v29))); // 07bec
        if (ex) v9 = 0x3f800000u; // 07bf0
        if (ex) v30 = asuint(mul_legacy(asfloat(v30), asfloat(v31))); // 07bf4
        ex = ex && (asfloat(v32) < asfloat(v30)); // 07bf8
        vcc = ex && (asfloat(v28) < asfloat(v29)); // 07bfc
        if (ex) v9 = vcc ? 0x0u : 0xbf800000u; // 07c00
        if (ex) v9 = asuint(fmad(asfloat(v27), asfloat(v9), 1.0f)); // 07c08
        ex = m2; // 07c10
    }
    live = live || j_07c14; // 07c14
    if (live) {
        ex = m0 && !ex; scc = ex; // 07c14
        if (ex) v29 = asuint(fmad(asfloat(v7), asfloat(v14), asfloat(v29))); // 07c18
        if (ex) v9 = asuint(mul_legacy(asfloat(v7), asfloat(v14))); // 07c1c
        if (ex) v27 = asuint(fsub(1.0f, asfloat(v27))); // 07c20
        if (ex) v28 = asuint(fsub(asfloat(v29), asfloat(v28))); // 07c24
        vcc = ex && (abs(asfloat(v28)) < asfloat(v9)); // 07c28
        if (ex) v9 = vcc ? v27 : 0x3f800000u; // 07c30
        ex = m0; // 07c34
        if (ex) v26 = asuint(fadd(asfloat(v26), asfloat(v25))); // 07c38
        if (ex) v19 = asuint(fadd(asfloat(v19), asfloat(v23))); // 07c3c
        if (ex) v25 = asuint(fmul(asfloat(v12), asfloat(v25))); // 07c40
        if (ex) v23 = asuint(fmul(asfloat(v12), asfloat(v23))); // 07c44
        s0 = 0x1b6u; // 07c48
        s1 = 0xc00000u; // 07c4c
        s2 = 0x14000000u; // 07c54
        if (ex) v26 = asuint(fmad(asfloat(v25), asfloat(v24), asfloat(v26))); // 07c58
        if (ex) v19 = asuint(fmad(asfloat(v23), asfloat(v24), asfloat(v19))); // 07c5c
        s3 = 0x0u; // 07c60
        if (ex) v9 = asuint(mul_legacy(asfloat(v9), asfloat(v18))); // 07c64
        if (ex) { float4 t = heap_tex(heap1).SampleLevel(SAMPLER_000001b6_00c00000_14000000_00000000, float2(asfloat(v26), asfloat(v19)), 0.0f); v23 = asuint(t.x); } // 07c68
        if (ex) v19 = asuint(fadd(asfloat(v20), asfloat(v22))); // 07c74
        if (ex) v20 = asuint(fmul(asfloat(v12), asfloat(v22))); // 07c78
        m0 = ex; // 07c7c
        if (ex) v19 = asuint(fmad(asfloat(v20), asfloat(v24), asfloat(v19))); // 07c80
        vcc = ex && (0.0f > asfloat(v23)); // 07c88
        if (ex) v25 = vcc ? 0x3f800000u : 0x0u; // 07c8c
        if (ex) v22 = asuint(mul_legacy(asfloat(v25), asfloat(v17))); // 07c94
        if (ex) v17 = 0x7fffffffu & v23; // 07c98
        if (ex) v13 = vcc ? v13 : v22; // 07ca0
        ex = ex && (0xffffffffu == v16); // 07ca4
        j_07ce8 = j_07ce8 || (!ex); live = !(!ex); // 07ca8
    }
    if (live) {
        if (ex) v18 = asuint(fadd(asfloat(s51), 1.0f)); // 07cac
        if (ex) v12 = vcc ? v15 : v21; // 07cb4
        if (ex) v7 = 0x3f800000u; // 07cb8
        m2 = ex; // 07cbc
        if (ex) v14 = asuint(fsub(asfloat(v18), asfloat(v17))); // 07cc0
        if (ex) v15 = asuint(fsub(asfloat(v18), asfloat(v19))); // 07cc4
        if (ex) v12 = asuint(mul_legacy(asfloat(v12), asfloat(v14))); // 07cc8
        ex = ex && (asfloat(v15) < asfloat(v12)); // 07ccc
        vcc = ex && (asfloat(v17) < asfloat(v19)); // 07cd0
        if (ex) v7 = vcc ? 0x0u : 0xbf800000u; // 07cd4
        if (ex) v7 = asuint(fmad(asfloat(v13), asfloat(v7), 1.0f)); // 07cdc
        ex = m2; // 07ce4
    }
    live = live || j_07ce8; // 07ce8
    if (live) {
        ex = m0 && !ex; scc = ex; // 07ce8
        if (ex) v21 = asuint(fmul(asfloat(v12), asfloat(v7))); // 07cec
        if (ex) v13 = asuint(fsub(1.0f, asfloat(v13))); // 07cf0
        if (ex) v19 = asuint(fmad(asfloat(v21), asfloat(v14), asfloat(v19))); // 07cf4
        if (ex) v7 = asuint(mul_legacy(asfloat(v21), asfloat(v14))); // 07cf8
        if (ex) v12 = asuint(fsub(asfloat(v19), asfloat(v17))); // 07cfc
        vcc = ex && (abs(asfloat(v12)) < asfloat(v7)); // 07d00
        if (ex) v7 = vcc ? v13 : 0x3f800000u; // 07d08
        ex = m0; // 07d0c
        if (ex) v7 = asuint(mul_legacy(asfloat(v7), asfloat(v9))); // 07d10
    }
    live = live || j_07d14; // 07d14
    if (live) {
        ex = m6; // 07d14
        if (ex) v9 = asuint(fadd(-1.0f, asfloat(v7))); // 07d18
        if (ex) v2 = asuint(saturate(mul_legacy(asfloat(v11), asfloat(v2)))); // 07d1c
        if (ex) v9 = asuint(fmad(asfloat(v9), asfloat(v10), 1.0f)); // 07d24
        if (ex) v7 = asuint(fsub(asfloat(v7), asfloat(v9))); // 07d2c
        if (ex) v9 = asuint(saturate(fmad(asfloat(v7), asfloat(v2), asfloat(v9)))); // 07d30
        if (ex) v8 = asuint(mul_legacy(asfloat(v9), asfloat(v8))); // 07d38
    }
    live = live || j_07d3c; // 07d3c
    if (live) {
        ex = m24; // 07d3c
        if (ex) v2 = asuint(fsub(1.0f, asfloat(v8))); // 07d48
        if (ex) v14 = asuint(fsub(1.0f, asfloat(v3))); // 07d4c
        if (ex) v9 = asuint(fsub(1.0f, asfloat(v4))); // 07d50
        if (ex) v10 = asuint(fsub(1.0f, asfloat(v5))); // 07d54
        { uint2 w = cbv_at(e_1_120, 88u); s0 = view_dword(w, 0u); } // 07d5c
        if (ex) v8 = asuint(fmad(asfloat(s0), asfloat(v2), asfloat(v8))); // 07d68
        if (ex) v3 = asuint(fmad(asfloat(s0), asfloat(v14), asfloat(v3))); // 07d6c
        if (ex) v4 = asuint(fmad(asfloat(s0), asfloat(v9), asfloat(v4))); // 07d70
        if (ex) v5 = asuint(fmad(asfloat(s0), asfloat(v10), asfloat(v5))); // 07d74
    }
    live = live || j_07d78; // 07d78
    if (live) {
        ex = m66; // 07d78
        if (ex) v7 = asuint(sqrt_(asfloat(v8))); // 07d90
        vcc = ex && (0xffffffffu == v6); // 07d94
        if (ex) v6 = v3; // 07d98
        scc = vcc; s0 = scc ? 1u : 0u; // s_bcnt1 of VCC: this lane's bit // 07d9c
        if (ex) v8 = v7; // 07da0
        if (ex) v9 = v7; // 07da4
        if (ex) v10 = v7; // 07da8
        if (ex) rwtex(e_0_7e0)[uint2(v0, v1)] = asfloat(uint4(v7, v8, v9, v10)); // 07db0
        if (ex) rwtex(e_0_7c0)[uint2(v0, v1)] = asfloat(uint4(v3, v4, v5, v6)); // 07db8
    }
    // j_07e70: a target past the lifted range

    // ---- 0x7d9c-0x7e68: where any thread of the console wave has VCC set at 0x7d94 (v6 = -1 under the
    // EXEC of 0xff0), the first lane sets bit 14 of the tile's word in the buffer at table 0 +0x780,
    // index tx + ty * nx + 2 * nx * ny (nx, ny: the width and height of table 1 +0x80, dwords 0x44 and
    // 0x48, in tiles of 16, rounded up). The word and the value written are the same for every thread
    // of the group; here the first lane of each host wave that holds such a thread writes it. ----
    bool mark = live && scc;
    if (WaveActiveAnyTrue(mark) && WaveIsFirstLane())
    {
        uint2 wh = raw_const(e_1_80, sh_1_80, 0x44u);                          // 0x7dfc
        uint nx = (uint(asfloat(view_dword(wh, 0u))) + 15u) >> 4u;      // 0x7e08, 0x7e1c, 0x7e24
        uint ny = (uint(asfloat(view_dword(wh, 1u))) + 15u) >> 4u;      // 0x7e0c, 0x7e20, 0x7e28
        uint i = (nx * (s86 >> 4u) + (s87 >> 4u)) + ((ny * nx) << 1u);  // 0x7df0-0x7e3c
        uint w = typed_rw_x(e_0_780, i) | 0x4000u;                   // 0x7e44, 0x7e54
        typed_rw_store(e_0_780, i, w);                               // 0x7e68
    }
}
