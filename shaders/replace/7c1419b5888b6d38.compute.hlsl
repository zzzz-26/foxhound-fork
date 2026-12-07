// 7c1419b5888b6d38, compute: CS_Gather_Classified_4_255b235d_Wrapped, one of 32 programs of one source
// (CS_Gather_Classified_0 to _31); a frame dispatches seven of them, each indirect over the tiles of its class.
// A group is 8 x 4 pixels, one console wave of 32 (s_and_saveexec_b32). The tile's word, element (c970 * c974)
// * 4 + the group of table 1 +0x20 (a typed buffer; c the constants of table 0 +0xca0, 0x6c-0xc0), places
// it: pixel (((w & 0xff) << 3) + x, (((w >> 8) & 0xff) << 2) + y) (0xd0-0xec). Per pixel the program reads
// table 1 +0xa0 at the pixel and at the 3 x 3 pixels of its cell of a third of the resolution (0xf4-0x26c),
// cuts the view ray with two spheres (0x340-0x530), and marches it (0x978-0x312c; lanes with v8 <= v20 and
// table 0 +0xca0 dword 0x418 below 1, 0x6b4-0x720): a step samples five 3-D volumes (table 0 +0xae0, +0x500,
// +0xa00, +0xb80, +0xa60; 0xadc-0xb10) and more textures, takes shadow compares through the matrices of
// table 1 +0x260 (0x16c4-0x2640, two lines of them in loops at 0x20d8 and 0x21c8), accumulates three
// channels and a transmittance, and stores the slices it passed into two 3-D targets of a third of the
// resolution (table 1 +0x180, +0x160; 0x3080-0x30cc). After the march: the slices left up to 68 (0x31c8-0x3224),
// then eight 2-D targets (table 1 +0x200, +0x1c0, +0x140, +0x120, +0x1e0; +0x240 and +0x1a0 read and written,
// .x new and .yzw as read; +0x220 zeros; 0x3594-0x3644). What each value means is not read here; the
// arithmetic is the translation's, which is the console's.
//
// The code: the translation as decompiled,
// one statement for each of its operations, its branches and loops structured as the
// translator made them; variables keep the decompile's numbers. The bindings are restored,
// with the changes below. _75 is the table after the
// console program's code, which it reads through s_getpc (0x5d0, 0x138c); _235 is the translation's undefined
// value, 0 here, in vector parts nothing reads and in the values a guard's exit leaves, which nothing stores.
//
// The interface is the translation's (README "The one rule"): user data b0 space0, 8 dwords (4: table 0, 5:
// table 1, 7: Other(260), the first group of this part of the dispatch); t252 and t253 space1; the immediate
// samplers s0..s6 as the translation numbers them, s6 the comparison sampler (0x3092, 0x00c00000, 0x18500000,
// 0; 0x2080); views from the heap typed as the translation's handles. Its two read-modify-write targets
// (table 1 +0x240, +0x1a0) are RWTexture2D<float4>, read whole and written with .x new and .yzw as read, as
// the translation's textureLoad and textureStore (and the console's image_load dmask 0xe / 0xf and
// image_store dmask 0xf, 0x35bc-0x363c) do. [numthreads(8, 4, 1)] as the translation.
//
// No wave operation. The console's nine v_readfirstlane are each lane's own value here: each reads a value
// that is the same in every lane, written under the EXEC the read runs under:
// - 0xcc: the tile's word, a buffer_load_format_x at an index of scalars (s41, 0xa8-0xb4) through a scalar
//   descriptor (0x38);
// - 0x3cc, 0x3fc, 0x404: 0 - s48, 0 - s49, 0 - s50 (0x3a4, 0x3e4, 0x3f0), constants of table 1 +0x280 (0x380);
// - 0x600: v_cvt_i32_f32 of s1 (0x5f8), a constant of table 0 +0xca0 (0x5e4);
// - 0x11d0: v_rcp_f32 of -s20 (0x11c0), a constant of table 0 +0xca0 (0x10dc);
// - 0x180c: 0.5 - (s2 + s2) (0x1778, 0x17f4), s2 a constant of table 1 +0x260 (0x1718);
// - 0x2e14: s86 + 1 (0x2dfc), s86 the march's pass count as a float (0 at 0x7c4, written by this read): the
//   read is at the step's top level, which every lane in the march reaches on every pass, and lanes only leave
//   the march (0x3124-0x3128), so it is each lane's own count;
// - 0x3258: v_rcp_f32 of 1 - s66 (0x3234, 0x324c), s66 a constant of table 0 +0xca0 (0x6fc).
// The translation's skips are each lane's own branches already. Nothing here depends on the host's wave width.
//
// Loops. The march ends on the console's own test (0x30d4-0x3124): a lane leaves when all three of its
// transmittance channels (v27-v29) are at or below table 0 +0xca0 dword 0x418 (0x30d4-0x30e4, 0x30f8, 0x3104),
// when its distance v50 passes v20 (0x30ec), when v32 is not 0 (0x30fc), or after its 10000th pass (0x3114
// s_cmpk_gt_i32 s77, 0x270f; s77 counts the wave's passes from 0x960, and every lane marches from the first, so
// it is each lane's own count). The translator's guard is gone from it and from the two slice loops, which end
// by their own counts: z from v51 to v53 - 1 (0x3064 enters with v51 < v53, 0x30c0 adds 1, 0x30c4 leaves at
// v53) and z from v21 to 67 (0x3190 enters with v21 < 0x44, 0x3210 adds 1, 0x3214 leaves at 0x44). The two
// lines of shadow compares (0x20d8-0x2164, 0x21c8-0x245c) count a float from 1 by 1 until it reaches v89 = v77
// - 1 (0x2098, 0x2158, 0x2454; v77 = max(1, round(..)) of a sum with the constant at table 0 +0xca0 dword
// 0xb24, 0x16fc-0x1728, 0x1808-0x1810): past 2^24 or at infinity the console's count never reaches it, so
// there the translator's guard stays (a 4097th pass ends the program with nothing stored).
//
// The march's table words and constants. The console reloads its descriptors (78 s_load) and constants (106
// s_buffer_load) at each step, as scalars, once a wave; each address is a table register (s[4:5], s[84:85])
// or a descriptor so loaded, plus a literal. The translation reads them at each step for each lane, the slots
// from t252 with their bounds. Here every value of the march that is the same for the whole dispatch (the slot
// of each view the march reads, each constant, and what the translation computes from those alone) is
// computed once, by every thread at the start of the program, from copies of the translation's statements
// (p_<n>, with its bounds), into the 247 group-shared dwords march_k, with one barrier before any branch; in
// the march each is read from its dword where the translation computed it. The table's list does not change
// within a dispatch (larp-gpu draw.rs, table_lists) and the program writes no buffer (its stores are image
// stores), so each value is the one the translation reads there. Outside the march the reads are the
// translation's, once each.
//
// Bounds: all as the translation has them (the list read's offset min 2147483584; each slot min 999999; the
// index into t253 min 2097151 and 2147483584; a constant view's offset, and a raw view's with the wrap test,
// min 2147483584; the typed element index min 134217727; the code table's index at most 73). Those of the
// march's reads now run once, at the start.
//
// Arithmetic as the translation does it (larp-shader emit/lower.rs): v_mul_legacy_f32 a multiply under a
// select that gives +0 where an operand is 0; v_max_f32 / v_min_f32 with the select that orders -0 below +0;
// v_med3_f32 with its NaN test; v_fma_f32 / v_fmac_f32 mad; the clamp modifier saturate; every float value
// precise. The host's plain form where the form itself shows the two give the same value for every operand:
// - 12 v_max_f32 with a literal that is not a zero (1e-12, 1e-6, 0.01, 0.05, 0.1, 1.0; 0x994 among them):
//   the select for two zeros of opposite sign never takes; max;
// - 1 v_max_f32 of a value with itself (0xc14, under saturate): max(y, y) is y, a NaN too, and so is the
//   select's other side; y;
// - 22 v_mul_legacy_f32 of a value with itself (0x360, 0x3d0-0x3e0, 0x4ac-0x4bc among them): for +-0 the
//   product is +0 as well; the product;
// - 25 v_max_f32 of 0 and x (0x338 among them): +0 for +-0 and a NaN, x above 0, +0 below; max_zero(x),
//   x > 0 ? x : +0;
// - 1 v_med3_f32 of x, -1.0 and 1.0 (0x7d8): with its bounds literal and ordered, -1 for a NaN and x held to
//   [-1, 1] otherwise, -0 kept; clamp(x, -1, 1).
// Kept everywhere: precise; mad for the console's fused multiply-adds.
//
// Not established:
// - The decompile is taken to compute what the translation computes (dxil-spirv and SPIRV-Cross; the compiled
//   operations match the translation's in number but for its reads of several dwords at once, here one read a
//   dword); the results were not compared with the translation's or the console's by running either.
// - The bounds were not read against the listing; all stay (above).
// - The two lines of shadow compares keep the translator's guard: the listing does not bound their count
//   (above, "Loops").
// - Every other legacy multiply, min/max select and median keeps the translation's form: an operand is a title
//   constant, a texture's value or one made from them, which the listing does not show finite, or not 0 where
//   the other is infinite or NaN; the sign of a zero not shown unread. max_zero and the plain forms are taken
//   to treat a denormal as the translation's selects do (the host compares and takes the max under one denormal
//   mode).
// - v_rcp_f32, v_rsq_f32, v_sqrt_f32, v_log_f32, v_exp_f32, v_rndne_f32 and the conversions are the host's,
//   which may differ from the console's in the last bits and out of range; the console's fused multiply-adds
//   are mad, which the host may round as a multiply and an add; the host's sampler filters its own way.
//
// Names are the decompile's; what the title calls the values is not known.

#include "view_heap_layout.hlsli"

static uint _235;

static const uint _75[74] = { 0u, 2u, 1u, 3u, 0u, 0u, 0u, 1056964608u, 0u, 0u, 0u, 1056964608u, 0u, 0u, 0u, 1056964608u, 1056964608u, 1056964608u, 0u, 1056964608u, 0u, 1056964608u, 0u, 1056964608u, 1056964608u, 1056964608u, 1056964608u, 1056964608u, 0u, 0u, 0u, 3212902400u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u, 3214868480u };

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };   // ud[1].x table 0, .y table 1, .w Other(260)

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);

SamplerState samp0 : register(s0, space0);
SamplerState samp1 : register(s1, space0);
SamplerState samp2 : register(s2, space0);
SamplerState samp3 : register(s3, space0);
SamplerState samp4 : register(s4, space0);
SamplerState samp5 : register(s5, space0);
SamplerComparisonState samp6 : register(s6, space0);

ByteAddressBuffer heap_bab(uint i) { ByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }
Buffer<float4> heap_buf(uint i) { Buffer<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture2D<float4> heap_tex2d(uint i) { Texture2D<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture2DArray<float4> heap_tex2darr(uint i) { Texture2DArray<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture3D<float4> heap_tex3d(uint i) { Texture3D<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture1D<float4> heap_tex1d(uint i) { Texture1D<float4> r = ResourceDescriptorHeap[i]; return r; }
RWTexture3D<float4> heap_rwtex3d(uint i) { RWTexture3D<float4> r = ResourceDescriptorHeap[i]; return r; }
RWTexture2D<float4> heap_rwtex2d(uint i) { RWTexture2D<float4> r = ResourceDescriptorHeap[i]; return r; }

groupshared uint march_k[247];

// The console's v_max_f32 of 0 and x as the translation gives it: +0 for +-0 and a NaN, x above 0.
float max_zero(float x) { return x > 0.0f ? x : 0.0f; }

static uint3 gl_WorkGroupID;
static uint3 gl_LocalInvocationID;
struct SPIRV_Cross_Input
{
    uint3 gl_WorkGroupID : SV_GroupID;
    uint3 gl_LocalInvocationID : SV_GroupThreadID;
};

void comp_main()
{
    // The march's invariant values, once (header: "The march's table words and constants").
    uint4 p_88 = ud[1u];
    uint p_96 = p_88.y;
    uint p_125 = min((((p_96 + 64u) >> 5u) << 2u), 2147483584u);
    uint p_157 = p_88.x;
    uint p_162 = min((((p_157 + 288u) >> 5u) << 2u), 2147483584u);
    uint p_200 = min((((p_157 + 3232u) >> 5u) << 2u), 2147483584u);
    uint p_680 = min((((p_157 + 256u) >> 5u) << 2u), 2147483584u);
    uint p_685 = asuint(asfloat(table_lists.Load<uint>((p_680 >> 2u) * 4 + 0)));
    uint p_686 = min(p_685, NULL_SLOT);
    uint p_695 = asuint(asfloat(view_shifts.Load<uint>((min((min(p_685, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    uint p_740 = 592u + p_695;
    float p_748 = asfloat(heap_bab(p_686).Load<uint>((min(((p_740 < p_695) ? 592u : p_740), 2147483584u) >> 2u) * 4 + 0));
    uint p_927 = min((((p_157 + 3168u) >> 5u) << 2u), 2147483584u);
    uint p_932 = asuint(asfloat(table_lists.Load<uint>((p_927 >> 2u) * 4 + 0)));
    bool p_934 = (p_932 >> 31u) != 0u;
    uint p_938 = min((p_934 ? HEAP_VIEW_SLOT : p_932), NULL_SLOT);
    uint p_942 = min(((p_934 ? (p_932 << 4u) : 0u) + 32u), 2147483584u) >> 2u;
    float4 p_955 = asfloat(uint4(heap_bab(p_938).Load<uint>(p_942 * 4 + 0), heap_bab(p_938).Load<uint>((p_942 + 1u) * 4 + 0), heap_bab(p_938).Load<uint>((p_942 + 2u) * 4 + 0), heap_bab(p_938).Load<uint>((p_942 + 3u) * 4 + 0)));
    float p_956 = p_955.x;
    uint p_1321 = min((((p_157 + 1088u) >> 5u) << 2u), 2147483584u);
    precise float p_1703 = 0.0500000007450580596923828125f + p_956;
    uint p_1729 = asuint(asfloat(table_lists.Load<uint>((p_927 >> 2u) * 4 + 0)));
    bool p_1731 = (p_1729 >> 31u) != 0u;
    uint p_1735 = min((p_1731 ? HEAP_VIEW_SLOT : p_1729), NULL_SLOT);
    precise float p_1744 = asfloat(heap_bab(p_1735).Load<uint>((min(((p_1731 ? (p_1729 << 4u) : 0u) + 80u), 2147483584u) >> 2u) * 4 + 0)) - p_956;
    precise float p_1908 = 1.0f - p_956;
    uint p_1913 = asuint(asfloat(table_lists.Load<uint>((p_927 >> 2u) * 4 + 0)));
    bool p_1915 = (p_1913 >> 31u) != 0u;
    uint p_1918 = p_1915 ? (p_1913 << 4u) : 0u;
    uint p_1919 = min((p_1915 ? HEAP_VIEW_SLOT : p_1913), NULL_SLOT);
    uint p_1924 = min((p_1918 + 176u), 2147483584u) >> 2u;
    uint p_1941 = min((p_1918 + 192u), 2147483584u) >> 2u;
    float2 p_1948 = asfloat(uint2(heap_bab(p_1919).Load<uint>(p_1941 * 4 + 0), heap_bab(p_1919).Load<uint>((p_1941 + 1u) * 4 + 0)));
    float p_1949 = p_1948.x;
    uint p_1953 = min((p_1918 + 224u), 2147483584u) >> 2u;
    uint p_2081 = asuint(asfloat(table_lists.Load<uint>((p_162 >> 2u) * 4 + 0)));
    uint p_2082 = min(p_2081, NULL_SLOT);
    uint p_2091 = asuint(asfloat(view_shifts.Load<uint>((min((min(p_2081, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    uint p_2107 = 1756u + p_2091;
    precise float p_2116 = p_1948.y - p_1949;
    uint p_2121 = asuint(asfloat(table_lists.Load<uint>((p_200 >> 2u) * 4 + 0)));
    bool p_2123 = (p_2121 >> 31u) != 0u;
    uint p_2126 = p_2123 ? (p_2121 << 4u) : 0u;
    uint p_2127 = min((p_2123 ? HEAP_VIEW_SLOT : p_2121), NULL_SLOT);
    uint p_2132 = min((p_2126 + 1152u), 2147483584u) >> 2u;
    float2 p_2139 = asfloat(uint2(heap_bab(p_2127).Load<uint>(p_2132 * 4 + 0), heap_bab(p_2127).Load<uint>((p_2132 + 1u) * 4 + 0)));
    float p_2140 = p_2139.x;
    uint p_2145 = min((p_2126 + 2592u), 2147483584u) >> 2u;
    float4 p_2158 = asfloat(uint4(heap_bab(p_2127).Load<uint>(p_2145 * 4 + 0), heap_bab(p_2127).Load<uint>((p_2145 + 1u) * 4 + 0), heap_bab(p_2127).Load<uint>((p_2145 + 2u) * 4 + 0), heap_bab(p_2127).Load<uint>((p_2145 + 3u) * 4 + 0)));
    float p_2159 = p_2158.x;
    float p_2160 = p_2158.y;
    float p_2161 = p_2158.z;
    float p_2162 = p_2158.w;
    uint p_2258 = asuint(asfloat(table_lists.Load<uint>((p_200 >> 2u) * 4 + 0)));
    bool p_2260 = (p_2258 >> 31u) != 0u;
    uint p_2263 = p_2260 ? (p_2258 << 4u) : 0u;
    uint p_2264 = min((p_2260 ? HEAP_VIEW_SLOT : p_2258), NULL_SLOT);
    uint p_2279 = min((p_2263 + 2624u), 2147483584u) >> 2u;
    float2 p_2286 = asfloat(uint2(heap_bab(p_2264).Load<uint>(p_2279 * 4 + 0), heap_bab(p_2264).Load<uint>((p_2279 + 1u) * 4 + 0)));
    uint p_2301 = asuint(asfloat(table_lists.Load<uint>((p_200 >> 2u) * 4 + 0)));
    bool p_2303 = (p_2301 >> 31u) != 0u;
    uint p_2306 = p_2303 ? (p_2301 << 4u) : 0u;
    uint p_2307 = min((p_2303 ? HEAP_VIEW_SLOT : p_2301), NULL_SLOT);
    uint p_2312 = min((p_2306 + 2032u), 2147483584u) >> 2u;
    uint p_2378 = asuint(asfloat(table_lists.Load<uint>((p_125 >> 2u) * 4 + 0)));
    uint p_2379 = min(p_2378, NULL_SLOT);
    uint p_2388 = asuint(asfloat(view_shifts.Load<uint>((min((min(p_2378, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    uint p_2411 = asuint(asfloat(table_lists.Load<uint>((p_200 >> 2u) * 4 + 0)));
    bool p_2413 = (p_2411 >> 31u) != 0u;
    uint p_2416 = p_2413 ? (p_2411 << 4u) : 0u;
    uint p_2417 = min((p_2413 ? HEAP_VIEW_SLOT : p_2411), NULL_SLOT);
    uint p_2422 = min((p_2416 + 528u), 2147483584u) >> 2u;
    float2 p_2429 = asfloat(uint2(heap_bab(p_2417).Load<uint>(p_2422 * 4 + 0), heap_bab(p_2417).Load<uint>((p_2422 + 1u) * 4 + 0)));
    uint p_2435 = min((p_2416 + 544u), 2147483584u) >> 2u;
    float2 p_2442 = asfloat(uint2(heap_bab(p_2417).Load<uint>(p_2435 * 4 + 0), heap_bab(p_2417).Load<uint>((p_2435 + 1u) * 4 + 0)));
    uint p_2462 = 56u + p_2388;
    precise float p_2470 = 1.0f - p_2442.y;
    precise float p_2474 = (-0.0f) - p_2429.y;
    uint p_2510 = asuint(asfloat(table_lists.Load<uint>((p_200 >> 2u) * 4 + 0)));
    bool p_2512 = (p_2510 >> 31u) != 0u;
    uint p_2515 = p_2512 ? (p_2510 << 4u) : 0u;
    uint p_2516 = min((p_2512 ? HEAP_VIEW_SLOT : p_2510), NULL_SLOT);
    uint p_2521 = min((p_2515 + 624u), 2147483584u) >> 2u;
    uint p_2538 = min((p_2515 + 720u), 2147483584u) >> 2u;
    float2 p_2545 = asfloat(uint2(heap_bab(p_2516).Load<uint>(p_2538 * 4 + 0), heap_bab(p_2516).Load<uint>((p_2538 + 1u) * 4 + 0)));
    float p_2546 = p_2545.x;
    float p_2547 = p_2545.y;
    uint p_2551 = min((p_2515 + 816u), 2147483584u) >> 2u;
    uint p_2568 = min((p_2515 + 912u), 2147483584u) >> 2u;
    uint p_2672 = asuint(asfloat(table_lists.Load<uint>((p_200 >> 2u) * 4 + 0)));
    bool p_2674 = (p_2672 >> 31u) != 0u;
    uint p_2677 = p_2674 ? (p_2672 << 4u) : 0u;
    uint p_2678 = min((p_2674 ? HEAP_VIEW_SLOT : p_2672), NULL_SLOT);
    float p_2686 = asfloat(heap_bab(p_2678).Load<uint>((min((p_2677 + 1008u), 2147483584u) >> 2u) * 4 + 0));
    uint p_2690 = min((p_2677 + 2112u), 2147483584u) >> 2u;
    uint p_2730 = asuint(asfloat(table_lists.Load<uint>((p_200 >> 2u) * 4 + 0)));
    bool p_2732 = (p_2730 >> 31u) != 0u;
    uint p_2735 = p_2732 ? (p_2730 << 4u) : 0u;
    uint p_2736 = min((p_2732 ? HEAP_VIEW_SLOT : p_2730), NULL_SLOT);
    uint p_2751 = min((p_2735 + 2128u), 2147483584u) >> 2u;
    uint p_2845 = asuint(asfloat(table_lists.Load<uint>((p_200 >> 2u) * 4 + 0)));
    bool p_2847 = (p_2845 >> 31u) != 0u;
    uint p_2851 = min((p_2847 ? HEAP_VIEW_SLOT : p_2845), NULL_SLOT);
    uint p_2856 = min(((p_2847 ? (p_2845 << 4u) : 0u) + 736u), 2147483584u) >> 2u;
    float2 p_2863 = asfloat(uint2(heap_bab(p_2851).Load<uint>(p_2856 * 4 + 0), heap_bab(p_2851).Load<uint>((p_2856 + 1u) * 4 + 0)));
    float p_2864 = p_2863.x;
    uint p_2865 = asuint(p_2864);
    float p_2866 = p_2863.y;
    uint p_2867 = asuint(p_2866);
    uint p_2874 = asuint(asfloat(table_lists.Load<uint>((p_200 >> 2u) * 4 + 0)));
    bool p_2876 = (p_2874 >> 31u) != 0u;
    uint p_2880 = min((p_2876 ? HEAP_VIEW_SLOT : p_2874), NULL_SLOT);
    uint p_2885 = min(((p_2876 ? (p_2874 << 4u) : 0u) + 2736u), 2147483584u) >> 2u;
    float2 p_2892 = asfloat(uint2(heap_bab(p_2880).Load<uint>(p_2885 * 4 + 0), heap_bab(p_2880).Load<uint>((p_2885 + 1u) * 4 + 0)));
    float p_2893 = p_2892.x;
    uint p_2900 = asuint(asfloat(table_lists.Load<uint>((p_680 >> 2u) * 4 + 0)));
    uint p_2901 = min(p_2900, NULL_SLOT);
    uint p_2910 = asuint(asfloat(view_shifts.Load<uint>((min((min(p_2900, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    uint p_2911 = 148u + p_2910;
    uint p_2920 = 152u + p_2910;
    uint p_2929 = 160u + p_2910;
    uint p_2937 = 164u + p_2910;
    precise float p_2988 = (-0.0f) - p_2893;
    precise float p_2989 = 1.0f / p_2988;
    uint p_2997 = asuint(p_2989);
    uint p_3001 = (p_2997 >> 23u) & 255u;
    bool p_3006 = p_3001 == 255u;
    bool p_3007 = (p_2997 & 8388607u) == 0u;
    uint p_3015 = p_3006 ? 9u : ((p_3001 == 0u) ? (p_3007 ? 6u : 7u) : 8u);
    float p_3029 = asfloat((((516u >> (((!p_3007) && p_3006) ? uint((p_2997 & 4194304u) != 0u) : (((p_2997 >> 31u) != 0u) ? (11u - p_3015) : p_3015))) & 1u) != 0u) ? (p_2997 & 2147483647u) : p_2997);
    uint p_3070 = asuint(asfloat(table_lists.Load<uint>((p_200 >> 2u) * 4 + 0)));
    bool p_3072 = (p_3070 >> 31u) != 0u;
    uint p_3075 = p_3072 ? (p_3070 << 4u) : 0u;
    uint p_3076 = min((p_3072 ? HEAP_VIEW_SLOT : p_3070), NULL_SLOT);
    uint p_3081 = min((p_3075 + 496u), 2147483584u) >> 2u;
    float2 p_3088 = asfloat(uint2(heap_bab(p_3076).Load<uint>(p_3081 * 4 + 0), heap_bab(p_3076).Load<uint>((p_3081 + 1u) * 4 + 0)));
    uint p_3102 = min((p_3075 + 640u), 2147483584u) >> 2u;
    uint p_3119 = min((p_3075 + 832u), 2147483584u) >> 2u;
    uint p_3136 = min((p_3075 + 928u), 2147483584u) >> 2u;
    uint p_3323 = asuint(asfloat(table_lists.Load<uint>((p_200 >> 2u) * 4 + 0)));
    bool p_3325 = (p_3323 >> 31u) != 0u;
    uint p_3328 = p_3325 ? (p_3323 << 4u) : 0u;
    uint p_3329 = min((p_3325 ? HEAP_VIEW_SLOT : p_3323), NULL_SLOT);
    uint p_3334 = min((p_3328 + 480u), 2147483584u) >> 2u;
    uint p_3347 = min((p_3328 + 496u), 2147483584u) >> 2u;
    uint p_3361 = min((p_3328 + 512u), 2147483584u) >> 2u;
    uint p_3545 = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 1376u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    uint p_3627 = min((((p_96 + 608u) >> 5u) << 2u), 2147483584u);
    uint p_3632 = asuint(asfloat(table_lists.Load<uint>((p_3627 >> 2u) * 4 + 0)));
    bool p_3634 = (p_3632 >> 31u) != 0u;
    uint p_3637 = p_3634 ? (p_3632 << 4u) : 0u;
    uint p_3638 = min((p_3634 ? HEAP_VIEW_SLOT : p_3632), NULL_SLOT);
    uint p_3642 = min((p_3637 + 528u), 2147483584u) >> 2u;
    float4 p_3655 = asfloat(uint4(heap_bab(p_3638).Load<uint>(p_3642 * 4 + 0), heap_bab(p_3638).Load<uint>((p_3642 + 1u) * 4 + 0), heap_bab(p_3638).Load<uint>((p_3642 + 2u) * 4 + 0), heap_bab(p_3638).Load<uint>((p_3642 + 3u) * 4 + 0)));
    float p_3656 = p_3655.x;
    uint p_3662 = min((p_3637 + 544u), 2147483584u) >> 2u;
    float4 p_3675 = asfloat(uint4(heap_bab(p_3638).Load<uint>(p_3662 * 4 + 0), heap_bab(p_3638).Load<uint>((p_3662 + 1u) * 4 + 0), heap_bab(p_3638).Load<uint>((p_3662 + 2u) * 4 + 0), heap_bab(p_3638).Load<uint>((p_3662 + 3u) * 4 + 0)));
    float p_3676 = p_3675.x;
    uint p_3683 = min((p_3637 + 560u), 2147483584u) >> 2u;
    float4 p_3696 = asfloat(uint4(heap_bab(p_3638).Load<uint>(p_3683 * 4 + 0), heap_bab(p_3638).Load<uint>((p_3683 + 1u) * 4 + 0), heap_bab(p_3638).Load<uint>((p_3683 + 2u) * 4 + 0), heap_bab(p_3638).Load<uint>((p_3683 + 3u) * 4 + 0)));
    float p_3697 = p_3696.x;
    uint p_3801 = asuint(asfloat(table_lists.Load<uint>((p_200 >> 2u) * 4 + 0)));
    bool p_3803 = (p_3801 >> 31u) != 0u;
    uint p_3806 = p_3803 ? (p_3801 << 4u) : 0u;
    uint p_3807 = min((p_3803 ? HEAP_VIEW_SLOT : p_3801), NULL_SLOT);
    uint p_3811 = min((p_3806 + 1088u), 2147483584u) >> 2u;
    uint p_3825 = min((p_3806 + 2960u), 2147483584u) >> 2u;
    uint p_3840 = asuint(asfloat(table_lists.Load<uint>((p_3627 >> 2u) * 4 + 0)));
    bool p_3842 = (p_3840 >> 31u) != 0u;
    uint p_3846 = min((p_3842 ? HEAP_VIEW_SLOT : p_3840), NULL_SLOT);
    uint p_3882 = asuint(asfloat(table_lists.Load<uint>((min(((p_96 >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    uint p_3883 = min(p_3882, NULL_SLOT);
    uint p_3892 = asuint(asfloat(view_shifts.Load<uint>((min((min(p_3882, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    uint p_3893 = 272u + p_3892;
    uint p_3902 = 276u + p_3892;
    uint p_3911 = 280u + p_3892;
    uint p_3924 = asuint(asfloat(table_lists.Load<uint>((p_200 >> 2u) * 4 + 0)));
    bool p_3926 = (p_3924 >> 31u) != 0u;
    uint p_3930 = min((p_3926 ? HEAP_VIEW_SLOT : p_3924), NULL_SLOT);
    precise float p_3942 = (-0.0f) - asfloat(heap_bab(p_3883).Load<uint>((min(((p_3902 < p_3892) ? 276u : p_3902), 2147483584u) >> 2u) * 4 + 0));
    uint p_3951 = asuint(asfloat(table_lists.Load<uint>((p_3627 >> 2u) * 4 + 0)));
    bool p_3953 = (p_3951 >> 31u) != 0u;
    uint p_3956 = p_3953 ? (p_3951 << 4u) : 0u;
    uint p_3957 = min((p_3953 ? HEAP_VIEW_SLOT : p_3951), NULL_SLOT);
    uint p_3960 = min(p_3956, 2147483584u) >> 2u;
    uint p_3976 = min((p_3956 + 16u), 2147483584u) >> 2u;
    uint p_4002 = min((p_3956 + 32u), 2147483584u) >> 2u;
    precise float p_4017 = (-0.0f) - asfloat(heap_bab(p_3883).Load<uint>((min(((p_3893 < p_3892) ? 272u : p_3893), 2147483584u) >> 2u) * 4 + 0));
    precise float p_4030 = (-0.0f) - asfloat(heap_bab(p_3883).Load<uint>((min(((p_3911 < p_3892) ? 280u : p_3911), 2147483584u) >> 2u) * 4 + 0));
    uint p_4035 = min((p_3956 + 208u), 2147483584u) >> 2u;
    uint p_4052 = min((p_3956 + 144u), 2147483584u) >> 2u;
    uint p_4204 = asuint(asfloat(table_lists.Load<uint>((p_162 >> 2u) * 4 + 0)));
    uint p_4205 = min(p_4204, NULL_SLOT);
    uint p_4214 = asuint(asfloat(view_shifts.Load<uint>((min((min(p_4204, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    uint p_4215 = 1324u + p_4214;
    uint p_4232 = asuint(asfloat(table_lists.Load<uint>((p_3627 >> 2u) * 4 + 0)));
    bool p_4234 = (p_4232 >> 31u) != 0u;
    uint p_4237 = p_4234 ? (p_4232 << 4u) : 0u;
    uint p_4238 = min((p_4234 ? HEAP_VIEW_SLOT : p_4232), NULL_SLOT);
    uint p_4242 = min((p_4237 + 160u), 2147483584u) >> 2u;
    uint p_4258 = min((p_4237 + 224u), 2147483584u) >> 2u;
    uint p_4315 = asuint(asfloat(table_lists.Load<uint>((p_3627 >> 2u) * 4 + 0)));
    bool p_4317 = (p_4315 >> 31u) != 0u;
    uint p_4320 = p_4317 ? (p_4315 << 4u) : 0u;
    uint p_4321 = min((p_4317 ? HEAP_VIEW_SLOT : p_4315), NULL_SLOT);
    uint p_4325 = min((p_4320 + 176u), 2147483584u) >> 2u;
    uint p_4342 = min((p_4320 + 240u), 2147483584u) >> 2u;
    uint p_4403 = asuint(asfloat(table_lists.Load<uint>((p_3627 >> 2u) * 4 + 0)));
    bool p_4405 = (p_4403 >> 31u) != 0u;
    uint p_4408 = p_4405 ? (p_4403 << 4u) : 0u;
    uint p_4409 = min((p_4405 ? HEAP_VIEW_SLOT : p_4403), NULL_SLOT);
    uint p_4413 = min((p_4408 + 192u), 2147483584u) >> 2u;
    uint p_4429 = min((p_4408 + 256u), 2147483584u) >> 2u;
    uint p_5399 = min((((p_157 + 640u) >> 5u) << 2u), 2147483584u);
    uint p_6087 = min((((p_157 + 192u) >> 5u) << 2u), 2147483584u);
    uint p_6092 = asuint(asfloat(table_lists.Load<uint>((p_6087 >> 2u) * 4 + 0)));
    uint p_6093 = min(p_6092, NULL_SLOT);
    uint p_6102 = asuint(asfloat(view_shifts.Load<uint>((min((min(p_6092, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    uint p_6107 = asuint(asfloat(table_lists.Load<uint>((p_680 >> 2u) * 4 + 0)));
    uint p_6108 = min(p_6107, NULL_SLOT);
    uint p_6117 = asuint(asfloat(view_shifts.Load<uint>((min((min(p_6107, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    uint p_6124 = 1024u + p_6117;
    float p_6131 = asfloat(heap_bab(p_6108).Load<uint>((min(((p_6124 < p_6117) ? 1024u : p_6124), 2147483584u) >> 2u) * 4 + 0));
    uint p_6132 = 1028u + p_6117;
    uint p_6141 = 8u + p_6102;
    float p_6148 = asfloat(heap_bab(p_6093).Load<uint>((min(((p_6141 < p_6102) ? 8u : p_6141), 2147483584u) >> 2u) * 4 + 0));
    uint p_6149 = 1996u + p_6117;
    uint p_6158 = 2000u + p_6117;
    uint p_6167 = 2004u + p_6117;
    float p_6175 = asfloat(heap_bab(p_6108).Load<uint>((min(((p_6167 < p_6117) ? 2004u : p_6167), 2147483584u) >> 2u) * 4 + 0));
    uint p_6185 = asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 352u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    uint p_6186 = min(p_6185, NULL_SLOT);
    uint p_6195 = asuint(asfloat(view_shifts.Load<uint>((min((min(p_6185, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    uint p_6275 = asuint(asfloat(table_lists.Load<uint>((p_200 >> 2u) * 4 + 0)));
    bool p_6277 = (p_6275 >> 31u) != 0u;
    uint p_6281 = min((p_6277 ? HEAP_VIEW_SLOT : p_6275), NULL_SLOT);
    bool p_6314 = p_6148 == 0.0f;
    uint p_6345 = 144u + p_6195;
    float p_6352 = asfloat(heap_bab(p_6186).Load<uint>((min(((p_6345 < p_6195) ? 144u : p_6345), 2147483584u) >> 2u) * 4 + 0));
    uint p_6353 = 148u + p_6195;
    float p_6360 = asfloat(heap_bab(p_6186).Load<uint>((min(((p_6353 < p_6195) ? 148u : p_6353), 2147483584u) >> 2u) * 4 + 0));
    uint p_6361 = 152u + p_6195;
    float p_6368 = asfloat(heap_bab(p_6186).Load<uint>((min(((p_6361 < p_6195) ? 152u : p_6361), 2147483584u) >> 2u) * 4 + 0));
    uint p_6369 = 240u + p_6195;
    float p_6376 = asfloat(heap_bab(p_6186).Load<uint>((min(((p_6369 < p_6195) ? 240u : p_6369), 2147483584u) >> 2u) * 4 + 0));
    uint p_6407 = asuint(asfloat(table_lists.Load<uint>((p_6087 >> 2u) * 4 + 0)));
    uint p_6408 = min(p_6407, NULL_SLOT);
    uint p_6422 = asuint(asfloat(table_lists.Load<uint>((p_680 >> 2u) * 4 + 0)));
    uint p_6423 = min(p_6422, NULL_SLOT);
    uint p_6432 = asuint(asfloat(view_shifts.Load<uint>((min((min(p_6422, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    float p_6437 = asfloat(heap_bab(p_6408).Load<uint>((min(asuint(asfloat(view_shifts.Load<uint>((min((min(p_6407, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0))), 2147483584u) >> 2u) * 4 + 0));
    uint p_6438 = 1012u + p_6432;
    precise float p_6462 = 1.0f / float(asuint(asfloat(heap_bab(p_6423).Load<uint>((min(((p_6438 < p_6432) ? 1012u : p_6438), 2147483584u) >> 2u) * 4 + 0))));
    precise float p_6506 = (-0.0f) - p_6437;
    bool p_6509 = p_6437 == 0.0f;
    uint p_6566 = asuint(asfloat(table_lists.Load<uint>((p_200 >> 2u) * 4 + 0)));
    bool p_6568 = (p_6566 >> 31u) != 0u;
    uint p_6571 = p_6568 ? (p_6566 << 4u) : 0u;
    uint p_6572 = min((p_6568 ? HEAP_VIEW_SLOT : p_6566), NULL_SLOT);
    uint p_6577 = min((p_6571 + 1104u), 2147483584u) >> 2u;
    uint p_6594 = min((p_6571 + 2368u), 2147483584u) >> 2u;
    bool p_6664 = p_2162 == 0.0f;
    bool p_6797 = p_6376 == 0.0f;
    uint p_6805 = asuint(asfloat(table_lists.Load<uint>((p_200 >> 2u) * 4 + 0)));
    bool p_6807 = (p_6805 >> 31u) != 0u;
    uint p_6810 = p_6807 ? (p_6805 << 4u) : 0u;
    uint p_6811 = min((p_6807 ? HEAP_VIEW_SLOT : p_6805), NULL_SLOT);
    uint p_6816 = min((p_6810 + 2176u), 2147483584u) >> 2u;
    uint p_6843 = min((p_6810 + 2224u), 2147483584u) >> 2u;
    float4 p_6856 = asfloat(uint4(heap_bab(p_6811).Load<uint>(p_6843 * 4 + 0), heap_bab(p_6811).Load<uint>((p_6843 + 1u) * 4 + 0), heap_bab(p_6811).Load<uint>((p_6843 + 2u) * 4 + 0), heap_bab(p_6811).Load<uint>((p_6843 + 3u) * 4 + 0)));
    uint p_6864 = min((p_6810 + 2240u), 2147483584u) >> 2u;
    float4 p_6877 = asfloat(uint4(heap_bab(p_6811).Load<uint>(p_6864 * 4 + 0), heap_bab(p_6811).Load<uint>((p_6864 + 1u) * 4 + 0), heap_bab(p_6811).Load<uint>((p_6864 + 2u) * 4 + 0), heap_bab(p_6811).Load<uint>((p_6864 + 3u) * 4 + 0)));
    float p_6880 = p_6877.z;
    uint p_6910 = min((p_6810 + 2192u), 2147483584u) >> 2u;
    uint p_6928 = min((p_6810 + 2256u), 2147483584u) >> 2u;
    float4 p_6941 = asfloat(uint4(heap_bab(p_6811).Load<uint>(p_6928 * 4 + 0), heap_bab(p_6811).Load<uint>((p_6928 + 1u) * 4 + 0), heap_bab(p_6811).Load<uint>((p_6928 + 2u) * 4 + 0), heap_bab(p_6811).Load<uint>((p_6928 + 3u) * 4 + 0)));
    float p_6944 = p_6941.z;
    float p_6945 = p_6941.w;
    uint p_6948 = min((p_6810 + 2880u), 2147483584u) >> 2u;
    precise float p_7030 = p_6877.w - p_6880;
    precise float p_7077 = 1.0f - p_6945;
    precise float p_7083 = 1.0f / p_7077;
    precise float p_7084 = (-0.0f) - p_6945;
    uint p_7104 = asuint(asfloat(table_lists.Load<uint>((p_162 >> 2u) * 4 + 0)));
    uint p_7105 = min(p_7104, NULL_SLOT);
    uint p_7114 = asuint(asfloat(view_shifts.Load<uint>((min((min(p_7104, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    uint p_7178 = 1224u + p_7114;
    float p_7186 = asfloat(heap_bab(p_7105).Load<uint>((min(((p_7178 < p_7114) ? 1224u : p_7178), 2147483584u) >> 2u) * 4 + 0));
    bool p_7243 = (asuint(p_7186) & 2147483647u) > 2139095040u;
    uint p_7563 = asuint(asfloat(table_lists.Load<uint>((p_200 >> 2u) * 4 + 0)));
    bool p_7565 = (p_7563 >> 31u) != 0u;
    uint p_7568 = p_7565 ? (p_7563 << 4u) : 0u;
    uint p_7569 = min((p_7565 ? HEAP_VIEW_SLOT : p_7563), NULL_SLOT);
    uint p_7574 = min((p_7568 + 2464u), 2147483584u) >> 2u;
    float4 p_7587 = asfloat(uint4(heap_bab(p_7569).Load<uint>(p_7574 * 4 + 0), heap_bab(p_7569).Load<uint>((p_7574 + 1u) * 4 + 0), heap_bab(p_7569).Load<uint>((p_7574 + 2u) * 4 + 0), heap_bab(p_7569).Load<uint>((p_7574 + 3u) * 4 + 0)));
    float p_7588 = p_7587.x;
    float p_7589 = p_7587.y;
    float p_7591 = p_7587.w;
    uint p_7595 = min((p_7568 + 2480u), 2147483584u) >> 2u;
    float4 p_7608 = asfloat(uint4(heap_bab(p_7569).Load<uint>(p_7595 * 4 + 0), heap_bab(p_7569).Load<uint>((p_7595 + 1u) * 4 + 0), heap_bab(p_7569).Load<uint>((p_7595 + 2u) * 4 + 0), heap_bab(p_7569).Load<uint>((p_7595 + 3u) * 4 + 0)));
    float p_7615 = p_7608.w;
    float p_7634 = float(asuint(p_7608.y));
    float p_7635 = float(asuint(p_7608.x));
    float p_7636 = float(asuint(p_7608.z));
    precise float p_7651 = (-1.0f) + p_7634;
    precise float p_7657 = (-1.0f) + p_7635;
    precise float p_7663 = (-1.0f) + p_7636;
    precise float p_7759 = (-0.0f) - asfloat(heap_bab(p_7569).Load<uint>((min((p_7568 + 2512u), 2147483584u) >> 2u) * 4 + 0));
    uint p_7811 = asuint(asfloat(table_lists.Load<uint>((p_680 >> 2u) * 4 + 0)));
    uint p_7812 = min(p_7811, NULL_SLOT);
    uint p_7821 = asuint(asfloat(view_shifts.Load<uint>((min((min(p_7811, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    precise float p_7822 = 68.0f * p_748;
    float p_7825 = (p_748 == 0.0f) ? 0.0f : p_7822;
    uint p_7826 = 576u + p_7821;
    precise float p_7835 = 1.0f / asfloat(heap_bab(p_7812).Load<uint>((min(((p_7826 < p_7821) ? 576u : p_7826), 2147483584u) >> 2u) * 4 + 0));
    bool p_7839 = p_7835 == 0.0f;
    bool p_7852 = p_7825 == 0.0f;
    march_k[0] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 2784u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[1] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 1280u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[2] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 2560u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[3] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 2944u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[4] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 2656u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[5] = heap_bab(p_1919).Load<uint>((p_1924 + 3u) * 4 + 0);
    march_k[6] = heap_bab(p_1919).Load<uint>((p_1924 + 2u) * 4 + 0);
    march_k[7] = heap_bab(p_1919).Load<uint>((p_1924 + 1u) * 4 + 0);
    march_k[8] = heap_bab(p_1919).Load<uint>((p_1953 + 2u) * 4 + 0);
    march_k[9] = heap_bab(p_1919).Load<uint>((p_1953 + 1u) * 4 + 0);
    march_k[10] = heap_bab(p_1919).Load<uint>(p_1953 * 4 + 0);
    march_k[11] = heap_bab(p_2082).Load<uint>((min(((p_2107 < p_2091) ? 1756u : p_2107), 2147483584u) >> 2u) * 4 + 0);
    march_k[12] = heap_bab(p_2264).Load<uint>(((min((p_2263 + 1968u), 2147483584u) >> 2u) + 3u) * 4 + 0);
    march_k[13] = heap_bab(p_2307).Load<uint>((p_2312 + 2u) * 4 + 0);
    march_k[14] = heap_bab(p_2307).Load<uint>((p_2312 + 1u) * 4 + 0);
    march_k[15] = heap_bab(p_2307).Load<uint>(p_2312 * 4 + 0);
    march_k[16] = heap_bab(p_2307).Load<uint>(((min((p_2306 + 2640u), 2147483584u) >> 2u) + 2u) * 4 + 0);
    march_k[17] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 768u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[18] = heap_bab(p_2417).Load<uint>(((min((p_2416 + 2672u), 2147483584u) >> 2u) + 3u) * 4 + 0);
    march_k[19] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 800u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[20] = heap_bab(p_2417).Load<uint>((min((p_2416 + 2864u), 2147483584u) >> 2u) * 4 + 0);
    march_k[21] = heap_bab(p_2379).Load<uint>((min(((p_2462 < p_2388) ? 56u : p_2462), 2147483584u) >> 2u) * 4 + 0);
    march_k[22] = heap_bab(p_2516).Load<uint>((p_2521 + 2u) * 4 + 0);
    march_k[23] = heap_bab(p_2516).Load<uint>((p_2521 + 1u) * 4 + 0);
    march_k[24] = heap_bab(p_2516).Load<uint>(p_2521 * 4 + 0);
    march_k[25] = heap_bab(p_2516).Load<uint>((p_2551 + 2u) * 4 + 0);
    march_k[26] = heap_bab(p_2516).Load<uint>((p_2551 + 1u) * 4 + 0);
    march_k[27] = heap_bab(p_2516).Load<uint>(p_2551 * 4 + 0);
    march_k[28] = heap_bab(p_2516).Load<uint>((p_2568 + 2u) * 4 + 0);
    march_k[29] = heap_bab(p_2516).Load<uint>((p_2568 + 1u) * 4 + 0);
    march_k[30] = heap_bab(p_2516).Load<uint>(p_2568 * 4 + 0);
    march_k[31] = heap_bab(p_2678).Load<uint>((p_2690 + 3u) * 4 + 0);
    march_k[32] = heap_bab(p_2678).Load<uint>((p_2690 + 2u) * 4 + 0);
    march_k[33] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 1024u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[34] = heap_bab(p_2736).Load<uint>((p_2751 + 2u) * 4 + 0);
    march_k[35] = heap_bab(p_2736).Load<uint>((p_2751 + 1u) * 4 + 0);
    march_k[36] = heap_bab(p_2736).Load<uint>(p_2751 * 4 + 0);
    march_k[37] = heap_bab(p_2736).Load<uint>(((min((p_2735 + 2096u), 2147483584u) >> 2u) + 3u) * 4 + 0);
    march_k[38] = heap_bab(p_2736).Load<uint>(((min((p_2735 + 2704u), 2147483584u) >> 2u) + 3u) * 4 + 0);
    march_k[39] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 1376u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[40] = heap_bab(p_2901).Load<uint>((min(((p_2929 < p_2910) ? 160u : p_2929), 2147483584u) >> 2u) * 4 + 0);
    march_k[41] = heap_bab(p_2901).Load<uint>((min(((p_2911 < p_2910) ? 148u : p_2911), 2147483584u) >> 2u) * 4 + 0);
    march_k[42] = heap_bab(p_2901).Load<uint>((min(((p_2937 < p_2910) ? 164u : p_2937), 2147483584u) >> 2u) * 4 + 0);
    march_k[43] = heap_bab(p_2901).Load<uint>((min(((p_2920 < p_2910) ? 152u : p_2920), 2147483584u) >> 2u) * 4 + 0);
    march_k[44] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 2880u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[45] = heap_bab(p_3076).Load<uint>(((min((p_3075 + 512u), 2147483584u) >> 2u) + 3u) * 4 + 0);
    march_k[46] = heap_bab(p_3076).Load<uint>((p_3102 + 2u) * 4 + 0);
    march_k[47] = heap_bab(p_3076).Load<uint>((p_3102 + 1u) * 4 + 0);
    march_k[48] = heap_bab(p_3076).Load<uint>(p_3102 * 4 + 0);
    march_k[49] = heap_bab(p_3076).Load<uint>((p_3119 + 2u) * 4 + 0);
    march_k[50] = heap_bab(p_3076).Load<uint>((p_3119 + 1u) * 4 + 0);
    march_k[51] = heap_bab(p_3076).Load<uint>(p_3119 * 4 + 0);
    march_k[52] = heap_bab(p_3076).Load<uint>((p_3136 + 2u) * 4 + 0);
    march_k[53] = heap_bab(p_3076).Load<uint>((p_3136 + 1u) * 4 + 0);
    march_k[54] = heap_bab(p_3076).Load<uint>(p_3136 * 4 + 0);
    march_k[55] = heap_bab(p_3076).Load<uint>((min((p_3075 + 2640u), 2147483584u) >> 2u) * 4 + 0);
    march_k[56] = heap_bab(p_3076).Load<uint>(((min((p_3075 + 2624u), 2147483584u) >> 2u) + 3u) * 4 + 0);
    march_k[57] = heap_bab(p_3329).Load<uint>((p_3334 + 3u) * 4 + 0);
    march_k[58] = heap_bab(p_3329).Load<uint>((p_3334 + 2u) * 4 + 0);
    march_k[59] = heap_bab(p_3329).Load<uint>((p_3347 + 3u) * 4 + 0);
    march_k[60] = heap_bab(p_3329).Load<uint>((p_3347 + 2u) * 4 + 0);
    march_k[61] = heap_bab(p_3329).Load<uint>((p_3361 + 2u) * 4 + 0);
    march_k[62] = heap_bab(p_3329).Load<uint>((p_3361 + 1u) * 4 + 0);
    march_k[63] = heap_bab(p_3329).Load<uint>(p_3361 * 4 + 0);
    march_k[64] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 2048u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[65] = heap_bab(p_3807).Load<uint>((p_3811 + 2u) * 4 + 0);
    march_k[66] = heap_bab(p_3807).Load<uint>((p_3811 + 1u) * 4 + 0);
    march_k[67] = heap_bab(p_3807).Load<uint>((p_3825 + 3u) * 4 + 0);
    march_k[68] = heap_bab(p_3807).Load<uint>((p_3825 + 2u) * 4 + 0);
    march_k[69] = heap_bab(p_3846).Load<uint>(((min(((p_3842 ? (p_3840 << 4u) : 0u) + 48u), 2147483584u) >> 2u) + 3u) * 4 + 0);
    march_k[70] = heap_bab(p_3957).Load<uint>((p_3960 + 2u) * 4 + 0);
    march_k[71] = heap_bab(p_3957).Load<uint>((p_3960 + 1u) * 4 + 0);
    march_k[72] = heap_bab(p_3957).Load<uint>(p_3960 * 4 + 0);
    march_k[73] = heap_bab(p_3957).Load<uint>((p_3976 + 2u) * 4 + 0);
    march_k[74] = heap_bab(p_3957).Load<uint>((p_3976 + 1u) * 4 + 0);
    march_k[75] = heap_bab(p_3957).Load<uint>(p_3976 * 4 + 0);
    march_k[76] = heap_bab(p_3957).Load<uint>(((min((p_3956 + 368u), 2147483584u) >> 2u) + 2u) * 4 + 0);
    march_k[77] = heap_bab(p_3957).Load<uint>((p_4002 + 2u) * 4 + 0);
    march_k[78] = heap_bab(p_3957).Load<uint>((p_4002 + 1u) * 4 + 0);
    march_k[79] = heap_bab(p_3957).Load<uint>(p_4002 * 4 + 0);
    march_k[80] = heap_bab(p_3930).Load<uint>(((min(((p_3926 ? (p_3924 << 4u) : 0u) + 2848u), 2147483584u) >> 2u) + 1u) * 4 + 0);
    march_k[81] = heap_bab(p_3957).Load<uint>(((min((p_3956 + 448u), 2147483584u) >> 2u) + 1u) * 4 + 0);
    march_k[82] = heap_bab(p_3957).Load<uint>((p_4035 + 2u) * 4 + 0);
    march_k[83] = heap_bab(p_3957).Load<uint>((p_4035 + 1u) * 4 + 0);
    march_k[84] = heap_bab(p_3957).Load<uint>(p_4035 * 4 + 0);
    march_k[85] = heap_bab(p_3957).Load<uint>((p_4052 + 2u) * 4 + 0);
    march_k[86] = heap_bab(p_3957).Load<uint>((p_4052 + 1u) * 4 + 0);
    march_k[87] = heap_bab(p_3957).Load<uint>(p_4052 * 4 + 0);
    march_k[88] = heap_bab(p_4205).Load<uint>((min(((p_4215 < p_4214) ? 1324u : p_4215), 2147483584u) >> 2u) * 4 + 0);
    march_k[89] = heap_bab(p_4238).Load<uint>((p_4242 + 2u) * 4 + 0);
    march_k[90] = heap_bab(p_4238).Load<uint>((p_4242 + 1u) * 4 + 0);
    march_k[91] = heap_bab(p_4238).Load<uint>(p_4242 * 4 + 0);
    march_k[92] = heap_bab(p_4238).Load<uint>((p_4258 + 2u) * 4 + 0);
    march_k[93] = heap_bab(p_4238).Load<uint>((p_4258 + 1u) * 4 + 0);
    march_k[94] = heap_bab(p_4238).Load<uint>(p_4258 * 4 + 0);
    march_k[95] = heap_bab(p_4321).Load<uint>((p_4325 + 2u) * 4 + 0);
    march_k[96] = heap_bab(p_4321).Load<uint>((p_4325 + 1u) * 4 + 0);
    march_k[97] = heap_bab(p_4321).Load<uint>(p_4325 * 4 + 0);
    march_k[98] = heap_bab(p_4321).Load<uint>((p_4342 + 2u) * 4 + 0);
    march_k[99] = heap_bab(p_4321).Load<uint>((p_4342 + 1u) * 4 + 0);
    march_k[100] = heap_bab(p_4321).Load<uint>(p_4342 * 4 + 0);
    march_k[101] = heap_bab(p_4409).Load<uint>((p_4413 + 2u) * 4 + 0);
    march_k[102] = heap_bab(p_4409).Load<uint>((p_4413 + 1u) * 4 + 0);
    march_k[103] = heap_bab(p_4409).Load<uint>(p_4413 * 4 + 0);
    march_k[104] = heap_bab(p_4409).Load<uint>((p_4429 + 2u) * 4 + 0);
    march_k[105] = heap_bab(p_4409).Load<uint>((p_4429 + 1u) * 4 + 0);
    march_k[106] = heap_bab(p_4409).Load<uint>(p_4429 * 4 + 0);
    march_k[107] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 1600u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[108] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 1344u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[109] = min(asuint(asfloat(table_lists.Load<uint>((p_5399 >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[110] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 2144u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[111] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 640u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[112] = heap_bab(p_6108).Load<uint>((min(((p_6149 < p_6117) ? 1996u : p_6149), 2147483584u) >> 2u) * 4 + 0);
    march_k[113] = heap_bab(p_6108).Load<uint>((min(((p_6158 < p_6117) ? 2000u : p_6158), 2147483584u) >> 2u) * 4 + 0);
    march_k[114] = heap_bab(p_6108).Load<uint>((min(((p_6132 < p_6117) ? 1028u : p_6132), 2147483584u) >> 2u) * 4 + 0);
    march_k[115] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 992u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[116] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 1152u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[117] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 2848u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[118] = heap_bab(p_6281).Load<uint>(((min(((p_6277 ? (p_6275 << 4u) : 0u) + 2144u), 2147483584u) >> 2u) + 3u) * 4 + 0);
    march_k[119] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 2528u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[120] = heap_bab(p_6572).Load<uint>((p_6577 + 2u) * 4 + 0);
    march_k[121] = heap_bab(p_6572).Load<uint>((p_6577 + 1u) * 4 + 0);
    march_k[122] = heap_bab(p_6572).Load<uint>(p_6577 * 4 + 0);
    march_k[123] = heap_bab(p_6572).Load<uint>((p_6594 + 3u) * 4 + 0);
    march_k[124] = heap_bab(p_6572).Load<uint>((p_6594 + 2u) * 4 + 0);
    march_k[125] = heap_bab(p_6572).Load<uint>(((min((p_6571 + 2576u), 2147483584u) >> 2u) + 2u) * 4 + 0);
    march_k[126] = min(asuint(asfloat(table_lists.Load<uint>((p_1321 >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[127] = heap_bab(p_6811).Load<uint>((p_6816 + 2u) * 4 + 0);
    march_k[128] = heap_bab(p_6811).Load<uint>((p_6816 + 1u) * 4 + 0);
    march_k[129] = heap_bab(p_6811).Load<uint>(p_6816 * 4 + 0);
    march_k[130] = heap_bab(p_6811).Load<uint>(((min((p_6810 + 2208u), 2147483584u) >> 2u) + 2u) * 4 + 0);
    march_k[131] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 2112u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[132] = heap_bab(p_6811).Load<uint>((p_6910 + 3u) * 4 + 0);
    march_k[133] = heap_bab(p_6811).Load<uint>((p_6910 + 2u) * 4 + 0);
    march_k[134] = heap_bab(p_6811).Load<uint>((p_6910 + 1u) * 4 + 0);
    march_k[135] = heap_bab(p_6811).Load<uint>((p_6948 + 3u) * 4 + 0);
    march_k[136] = heap_bab(p_6811).Load<uint>((p_6948 + 2u) * 4 + 0);
    march_k[137] = heap_bab(p_6811).Load<uint>((p_6948 + 1u) * 4 + 0);
    march_k[138] = heap_bab(p_7569).Load<uint>(((min((p_7568 + 2496u), 2147483584u) >> 2u) + 2u) * 4 + 0);
    march_k[139] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 1120u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[140] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_157 + 1696u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[141] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_96 + 384u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[142] = min(asuint(asfloat(table_lists.Load<uint>((min((((p_96 + 352u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    march_k[143] = asuint(p_1703);
    march_k[144] = asuint(p_1744);
    march_k[145] = asuint(p_1908);
    march_k[146] = asuint(p_1949);
    march_k[147] = asuint(p_2116);
    march_k[148] = asuint(p_2139.x);
    march_k[149] = asuint(p_2139.y);
    march_k[150] = asuint(p_2140);
    march_k[151] = asuint(p_2159);
    march_k[152] = asuint(p_2160);
    march_k[153] = asuint(p_2161);
    march_k[154] = asuint(p_2162);
    march_k[155] = asuint(p_2286.x);
    march_k[156] = asuint(p_2286.y);
    march_k[157] = asuint(p_2429.x);
    march_k[158] = asuint(p_2429.y);
    march_k[159] = asuint(p_2442.x);
    march_k[160] = asuint(p_2442.y);
    march_k[161] = asuint(p_2470);
    march_k[162] = asuint(p_2474);
    march_k[163] = asuint(p_2546);
    march_k[164] = asuint(p_2547);
    march_k[165] = asuint(p_2686);
    march_k[166] = asuint(p_2864);
    march_k[167] = p_2865;
    march_k[168] = asuint(p_2866);
    march_k[169] = p_2867;
    march_k[170] = asuint(p_2892.x);
    march_k[171] = asuint(p_2892.y);
    march_k[172] = asuint(p_2893);
    march_k[173] = asuint(p_3029);
    march_k[174] = asuint(p_3088.x);
    march_k[175] = asuint(p_3088.y);
    march_k[176] = p_3545;
    march_k[177] = asuint(p_3655.x);
    march_k[178] = asuint(p_3655.y);
    march_k[179] = asuint(p_3655.z);
    march_k[180] = asuint(p_3655.w);
    march_k[181] = asuint(p_3656);
    march_k[182] = asuint(p_3675.x);
    march_k[183] = asuint(p_3675.y);
    march_k[184] = asuint(p_3675.z);
    march_k[185] = asuint(p_3675.w);
    march_k[186] = asuint(p_3676);
    march_k[187] = asuint(p_3696.x);
    march_k[188] = asuint(p_3696.y);
    march_k[189] = asuint(p_3696.z);
    march_k[190] = asuint(p_3696.w);
    march_k[191] = asuint(p_3697);
    march_k[192] = asuint(p_3942);
    march_k[193] = asuint(p_4017);
    march_k[194] = asuint(p_4030);
    march_k[195] = asuint(p_6131);
    march_k[196] = asuint(p_6148);
    march_k[197] = asuint(p_6175);
    march_k[198] = (p_6314) ? 1u : 0u;
    march_k[199] = asuint(p_6352);
    march_k[200] = asuint(p_6360);
    march_k[201] = asuint(p_6368);
    march_k[202] = asuint(p_6376);
    march_k[203] = asuint(p_6437);
    march_k[204] = asuint(p_6462);
    march_k[205] = asuint(p_6506);
    march_k[206] = (p_6509) ? 1u : 0u;
    march_k[207] = (p_6664) ? 1u : 0u;
    march_k[208] = (p_6797) ? 1u : 0u;
    march_k[209] = asuint(p_6856.x);
    march_k[210] = asuint(p_6856.y);
    march_k[211] = asuint(p_6856.z);
    march_k[212] = asuint(p_6856.w);
    march_k[213] = asuint(p_6877.x);
    march_k[214] = asuint(p_6877.y);
    march_k[215] = asuint(p_6877.z);
    march_k[216] = asuint(p_6877.w);
    march_k[217] = asuint(p_6880);
    march_k[218] = asuint(p_6941.x);
    march_k[219] = asuint(p_6941.y);
    march_k[220] = asuint(p_6941.z);
    march_k[221] = asuint(p_6941.w);
    march_k[222] = asuint(p_6944);
    march_k[223] = asuint(p_7030);
    march_k[224] = asuint(p_7083);
    march_k[225] = asuint(p_7084);
    march_k[226] = asuint(p_7186);
    march_k[227] = (p_7243) ? 1u : 0u;
    march_k[228] = asuint(p_7587.x);
    march_k[229] = asuint(p_7587.y);
    march_k[230] = asuint(p_7587.z);
    march_k[231] = asuint(p_7587.w);
    march_k[232] = asuint(p_7588);
    march_k[233] = asuint(p_7589);
    march_k[234] = asuint(p_7591);
    march_k[235] = asuint(p_7615);
    march_k[236] = asuint(p_7634);
    march_k[237] = asuint(p_7635);
    march_k[238] = asuint(p_7636);
    march_k[239] = asuint(p_7651);
    march_k[240] = asuint(p_7657);
    march_k[241] = asuint(p_7663);
    march_k[242] = asuint(p_7759);
    march_k[243] = asuint(p_7825);
    march_k[244] = asuint(p_7835);
    march_k[245] = (p_7839) ? 1u : 0u;
    march_k[246] = (p_7852) ? 1u : 0u;
    GroupMemoryBarrierWithGroupSync();
    uint4 _88 = ud[1u];
    uint _96 = _88.y;
    uint _125 = min((((_96 + 64u) >> 5u) << 2u), 2147483584u);
    uint _130 = asuint(asfloat(table_lists.Load<uint>((_125 >> 2u) * 4 + 0)));
    uint _131 = min(_130, NULL_SLOT);
    uint _142 = asuint(asfloat(view_shifts.Load<uint>((min((min(_130, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    uint _153 = min(asuint(asfloat(table_lists.Load<uint>((min((((_96 + 160u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
    uint _157 = _88.x;
    uint _162 = min((((_157 + 288u) >> 5u) << 2u), 2147483584u);
    uint _167 = asuint(asfloat(table_lists.Load<uint>((_162 >> 2u) * 4 + 0)));
    uint _168 = min(_167, NULL_SLOT);
    uint _177 = asuint(asfloat(view_shifts.Load<uint>((min((min(_167, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    uint _200 = min((((_157 + 3232u) >> 5u) << 2u), 2147483584u);
    uint _205 = asuint(asfloat(table_lists.Load<uint>((_200 >> 2u) * 4 + 0)));
    bool _209 = (_205 >> 31u) != 0u;
    uint _214 = _209 ? (_205 << 4u) : 0u;
    uint _215 = min((_209 ? HEAP_VIEW_SLOT : _205), NULL_SLOT);
    uint _220 = min((_214 + 432u), 2147483584u) >> 2u;
    float2 _229 = asfloat(uint2(heap_bab(_215).Load<uint>(_220 * 4 + 0), heap_bab(_215).Load<uint>((_220 + 1u) * 4 + 0)));
    uint _242 = asuint(asfloat(uint4(_235, _235, _235, heap_bab(_215).Load<uint>(((min((_214 + 2400u), 2147483584u) >> 2u) + 3u) * 4 + 0))).w);
    uint _246 = min((_214 + 2416u), 2147483584u) >> 2u;
    float2 _253 = asfloat(uint2(heap_bab(_215).Load<uint>(_246 * 4 + 0), heap_bab(_215).Load<uint>((_246 + 1u) * 4 + 0)));
    uint _258 = 40u + _142;
    uint _267 = 44u + _142;
    uint _276 = 48u + _142;
    uint _285 = 68u + _142;
    uint _294 = 72u + _142;
    uint _303 = 900u + _177;
    uint _313 = 904u + _177;
    uint _323 = 16u + _142;
    uint _332 = 20u + _142;
    uint _341 = 24u + _142;
    uint _350 = 28u + _142;
    uint _359 = 32u + _142;
    uint _367 = 36u + _142;
    uint _378 = asuint(asfloat(heap_bab(_168).Load<uint>((min(((_303 < _177) ? 900u : _303), 2147483584u) >> 2u) * 4 + 0))) + 4294967295u;
    uint _381 = asuint(asfloat(heap_bab(_168).Load<uint>((min(((_313 < _177) ? 904u : _313), 2147483584u) >> 2u) * 4 + 0))) + 4294967295u;
    uint _387 = asuint(heap_buf(min(asuint(asfloat(table_lists.Load<uint>((min((((_96 + 32u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT)).Load(min((((asuint(_253.x) * asuint(_253.y)) << 2u) + (gl_WorkGroupID.x + _88.w)), 134217727u)).x);
    uint _396 = (((_387 >> 8u) & 255u) << 2u) + gl_LocalInvocationID.y;
    uint _397 = ((_387 << 3u) & 2040u) + gl_LocalInvocationID.x;
    uint _398 = _396 << 1u;
    float4 _399 = heap_tex2d(_153).Load(int3(uint2(_397, _396), 0u));
    float _402 = _399.y;
    uint _403 = asuint(_402);
    uint _404 = _397 << 1u;
    uint _418 = uint((2863311531ull * uint64_t(_397)) >> 32ull) >> 1u;
    uint _419 = uint((2863311531ull * uint64_t(_396)) >> 32ull) >> 1u;
    uint _421 = (_418 << 1u) + _418;
    uint _423 = (_419 << 1u) + _419;
    uint _424 = 1u + _421;
    float4 _425 = heap_tex2d(_153).Load(int3(uint2(_421, _423), 0u));
    float _427 = _425.y;
    uint _429 = 2u + _421;
    uint _430 = 1u + _423;
    uint _431 = 2u + _423;
    float4 _432 = heap_tex2d(_153).Load(int3(uint2(_424, _423), 0u));
    float _434 = _432.y;
    uint _435 = asuint(_434);
    float4 _436 = heap_tex2d(_153).Load(int3(uint2(_429, _423), 0u));
    float _438 = _436.y;
    uint _439 = asuint(_438);
    float4 _440 = heap_tex2d(_153).Load(int3(uint2(_421, _430), 0u));
    float _442 = _440.y;
    uint _443 = asuint(_442);
    float4 _444 = heap_tex2d(_153).Load(int3(uint2(_424, _430), 0u));
    float _446 = _444.y;
    uint _447 = asuint(_446);
    uint _448 = uint(_399.x);
    bool _450 = 2u == _448;
    bool _451 = 3u == _448;
    uint _455 = (_450 || _451) ? (1u | _398) : _398;
    float4 _456 = heap_tex2d(_153).Load(int3(uint2(_421, _431), 0u));
    float _458 = _456.y;
    uint _459 = asuint(_458);
    float4 _460 = heap_tex2d(_153).Load(int3(uint2(_429, _430), 0u));
    float _462 = _460.y;
    uint _463 = asuint(_462);
    float4 _464 = heap_tex2d(_153).Load(int3(uint2(_424, _431), 0u));
    float _466 = _464.y;
    uint _467 = asuint(_466);
    uint _468 = _451 ? _404 : (((1u == _448) || _450) ? (1u | _404) : _404);
    float4 _470 = heap_tex2d(_153).Load(int3(uint2(_429, _431), 0u));
    float _472 = _470.y;
    uint _473 = asuint(_472);
    float _479 = max_zero(_427);
    uint _480 = asuint(_479);
    precise float _482 = 0.5f + float(_455);
    float _490 = (((_480 | _435) & 2147483647u) == 0u) ? asfloat(_480 & _435) : max(_479, _434);
    uint _492 = asuint(_490);
    float _498 = (((_492 | _439) & 2147483647u) == 0u) ? asfloat(_492 & _439) : max(_490, _438);
    uint _499 = asuint(_498);
    precise float _500 = 0.5f + float(_468);
    precise float _501 = _229.y * _482;
    float _508 = (((_499 | _443) & 2147483647u) == 0u) ? asfloat(_499 & _443) : max(_498, _442);
    uint _510 = asuint(_508);
    float _516 = (((_510 | _447) & 2147483647u) == 0u) ? asfloat(_510 & _447) : max(_508, _446);
    uint _517 = asuint(_516);
    precise float _518 = _229.x * _500;
    precise float _519 = asfloat(heap_bab(_131).Load<uint>((min(((_294 < _142) ? 72u : _294), 2147483584u) >> 2u) * 4 + 0)) * _501;
    precise float _520 = asfloat(heap_bab(_131).Load<uint>((min(((_285 < _142) ? 68u : _285), 2147483584u) >> 2u) * 4 + 0)) * _518;
    uint _521 = uint(_519);
    float _522 = mad(_518, 2.0f, -1.0f);
    uint _525 = uint(_520);
    uint _526 = _521 >> 4u;
    float _543 = (((_517 | _463) & 2147483647u) == 0u) ? asfloat(_517 & _463) : max(_516, _462);
    uint _545 = asuint(_543);
    float _551 = (((_545 | _459) & 2147483647u) == 0u) ? asfloat(_545 & _459) : max(_543, _458);
    uint _552 = asuint(_551);
    float _553 = mad(_501, -2.0f, 1.0f);
    float _562 = (((_552 | _467) & 2147483647u) == 0u) ? asfloat(_552 & _467) : max(_551, _466);
    uint _564 = asuint(_562);
    bool _576 = _402 == ((((_564 | _473) & 2147483647u) == 0u) ? asfloat(_564 & _473) : max(_562, _472));
    float _577 = mad(asfloat(heap_bab(_131).Load<uint>((min(((_323 < _142) ? 16u : _323), 2147483584u) >> 2u) * 4 + 0)), _522, mad(_553, asfloat(heap_bab(_131).Load<uint>((min(((_332 < _142) ? 20u : _332), 2147483584u) >> 2u) * 4 + 0)), asfloat(heap_bab(_131).Load<uint>((min(((_341 < _142) ? 24u : _341), 2147483584u) >> 2u) * 4 + 0))));
    float _578 = mad(asfloat(heap_bab(_131).Load<uint>((min(((_350 < _142) ? 28u : _350), 2147483584u) >> 2u) * 4 + 0)), _522, mad(_553, asfloat(heap_bab(_131).Load<uint>((min(((_359 < _142) ? 32u : _359), 2147483584u) >> 2u) * 4 + 0)), asfloat(heap_bab(_131).Load<uint>((min(((_367 < _142) ? 36u : _367), 2147483584u) >> 2u) * 4 + 0))));
    float _579 = mad(asfloat(heap_bab(_131).Load<uint>((min(((_258 < _142) ? 40u : _258), 2147483584u) >> 2u) * 4 + 0)), _522, mad(_553, asfloat(heap_bab(_131).Load<uint>((min(((_267 < _142) ? 44u : _267), 2147483584u) >> 2u) * 4 + 0)), asfloat(heap_bab(_131).Load<uint>((min(((_276 < _142) ? 48u : _276), 2147483584u) >> 2u) * 4 + 0))));
    uint _675;
    if (0u != (asuint(heap_tex2d(min(asuint(asfloat(table_lists.Load<uint>((min((((_157 + 2272u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT)).Load(int3(uint2((_378 < _525) ? _378 : _525, (_381 < _526) ? _381 : _526), 0u)).x) & (1u << ((15u & _521) & 31u))))
    {
        float4 _599 = heap_tex2d(min(asuint(asfloat(table_lists.Load<uint>((min((((_96 + 128u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT)).GatherRed(samp0, float2(_518, _501));
        float _600 = _599.x;
        float _602 = _599.y;
        float _604 = _599.z;
        float _606 = _599.w;
        uint _609 = asuint(_600) | asuint(_602);
        float _613 = ((_609 & 2147483647u) == 0u) ? asfloat(_609) : min(_600, _602);
        uint _616 = asuint(_613) | asuint(_604);
        float _620 = ((_616 & 2147483647u) == 0u) ? asfloat(_616) : min(_613, _604);
        uint _623 = asuint(_620) | asuint(_606);
        float _627 = ((_623 & 2147483647u) == 0u) ? asfloat(_623) : min(_620, _606);
        uint _9162;
        if (0.0f < _627)
        {
            uint _633 = asuint(asfloat(table_lists.Load<uint>((_125 >> 2u) * 4 + 0)));
            uint _634 = min(_633, NULL_SLOT);
            uint _643 = asuint(asfloat(view_shifts.Load<uint>((min((min(_633, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
            uint _644 = 8u + _643;
            float _651 = asfloat(heap_bab(_634).Load<uint>((min(((_644 < _643) ? 8u : _644), 2147483584u) >> 2u) * 4 + 0));
            uint _652 = 12u + _643;
            precise float _661 = asfloat(heap_bab(_634).Load<uint>((min(((_652 < _643) ? 12u : _652), 2147483584u) >> 2u) * 4 + 0)) + 1.0f;
            precise float _662 = _661 - _627;
            precise float _663 = 1.0f / _662;
            precise float _664 = _651 * _663;
            float _668 = ((_651 == 0.0f) || (_663 == 0.0f)) ? 0.0f : _664;
            _9162 = asuint(max_zero(_668));
        }
        else
        {
            _9162 = 0u;
        }
        _675 = _9162;
    }
    else
    {
        _675 = 0u;
    }
    uint _680 = min((((_157 + 256u) >> 5u) << 2u), 2147483584u);
    uint _685 = asuint(asfloat(table_lists.Load<uint>((_680 >> 2u) * 4 + 0)));
    uint _686 = min(_685, NULL_SLOT);
    uint _695 = asuint(asfloat(view_shifts.Load<uint>((min((min(_685, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    precise float _696 = _578 * _578;
    bool _697 = _578 == 0.0f;
    float _700 = mad(_579, _579, mad(_577, _577, _696));
    precise float _701 = 4.0f * _700;
    float _704 = (_700 == 0.0f) ? 0.0f : _701;
    bool _705 = 0.0f == _700;
    uint _710 = min((((_96 + 640u) >> 5u) << 2u), 2147483584u);
    uint _715 = asuint(asfloat(table_lists.Load<uint>((_710 >> 2u) * 4 + 0)));
    bool _717 = (_715 >> 31u) != 0u;
    uint _721 = min((_717 ? HEAP_VIEW_SLOT : _715), NULL_SLOT);
    uint _725 = min(((_717 ? (_715 << 4u) : 0u) + 192u), 2147483584u) >> 2u;
    float3 _736 = asfloat(uint3(heap_bab(_721).Load<uint>(_725 * 4 + 0), heap_bab(_721).Load<uint>((_725 + 1u) * 4 + 0), heap_bab(_721).Load<uint>((_725 + 2u) * 4 + 0)));
    float _737 = _736.x;
    float _738 = _736.y;
    float _739 = _736.z;
    uint _740 = 592u + _695;
    float _748 = asfloat(heap_bab(_686).Load<uint>((min(((_740 < _695) ? 592u : _740), 2147483584u) >> 2u) * 4 + 0));
    uint _749 = 596u + _695;
    float _757 = asfloat(heap_bab(_686).Load<uint>((min(((_749 < _695) ? 596u : _749), 2147483584u) >> 2u) * 4 + 0));
    uint _758 = 600u + _695;
    float _766 = asfloat(heap_bab(_686).Load<uint>((min(((_758 < _695) ? 600u : _758), 2147483584u) >> 2u) * 4 + 0));
    uint _767 = 604u + _695;
    float _775 = asfloat(heap_bab(_686).Load<uint>((min(((_767 < _695) ? 604u : _767), 2147483584u) >> 2u) * 4 + 0));
    uint _780 = asuint(asfloat(table_lists.Load<uint>((_200 >> 2u) * 4 + 0)));
    bool _782 = (_780 >> 31u) != 0u;
    uint _785 = _782 ? (_780 << 4u) : 0u;
    uint _786 = min((_782 ? HEAP_VIEW_SLOT : _780), NULL_SLOT);
    uint _791 = min((_785 + 992u), 2147483584u) >> 2u;
    float3 _801 = asfloat(uint3(heap_bab(_786).Load<uint>(_791 * 4 + 0), heap_bab(_786).Load<uint>((_791 + 1u) * 4 + 0), heap_bab(_786).Load<uint>((_791 + 2u) * 4 + 0)));
    float _802 = _801.x;
    float _804 = _801.z;
    uint _808 = min((_785 + 2320u), 2147483584u) >> 2u;
    float4 _819 = asfloat(uint4(_235, heap_bab(_786).Load<uint>((_808 + 1u) * 4 + 0), heap_bab(_786).Load<uint>((_808 + 2u) * 4 + 0), heap_bab(_786).Load<uint>((_808 + 3u) * 4 + 0)));
    uint _821 = asuint(_819.y);
    float _822 = _819.z;
    float _823 = _819.w;
    precise float _824 = 0.0f - _737;
    precise float _826 = (-0.0f) - _738;
    precise float _828 = _826 - _775;
    precise float _829 = (-0.0f) - _737;
    precise float _830 = _829 - _766;
    precise float _831 = (-0.0f) - _739;
    precise float _832 = _822 + _831;
    precise float _833 = _801.y + _822;
    uint _834 = asuint(_824);
    precise float _835 = _828 * _828;
    bool _836 = _828 == 0.0f;
    precise float _838 = _830 * _830;
    precise float _841 = _832 * _832;
    float _843 = _841;
    precise float _845 = _828 * _578;
    precise float _848 = _833 * _833;
    precise float _851 = 0.0f - _738;
    precise float _853 = (_835) + (_838);
    precise float _854 = 0.0f - _739;
    uint _857 = asuint(_851);
    precise float _858 = _843 + _853;
    uint _859 = asuint(_854);
    precise float _861 = mad(_832, _579, mad(_830, _577, (_836 || _697) ? 0.0f : _845)) * 2.0f;
    precise float _862 = _858 - (_848);
    precise float _863 = _862 * _704;
    bool _865 = _704 == 0.0f;
    precise float _868 = (-0.0f) - (((_862 == 0.0f) || _865) ? 0.0f : _863);
    float _869 = mad(_861, _861, _868);
    bool _873 = _705 ? false : (!(0.0f > _869));
    precise float _879 = _700 + _700;
    uint _880 = asuint(_879);
    precise float _883 = 1.0f / asfloat(_873 ? _880 : 3212836864u);
    precise float _886 = (-0.0f) - _861;
    float _887 = asfloat(_873 ? asuint(sqrt(_869)) : 3212836864u);
    precise float _888 = _886 - _887;
    precise float _891 = _887 - _861;
    float _894 = asfloat(_873 ? asuint(_888) : asuint(_843));
    float _895 = asfloat(_873 ? asuint(_883) : asuint(_869));
    precise float _896 = _894 * _895;
    bool _898 = _895 == 0.0f;
    uint _902 = _873 ? asuint(((_894 == 0.0f) || _898) ? 0.0f : _896) : 3212836864u;
    float _903 = asfloat(_873 ? asuint(_891) : 3212836864u);
    precise float _904 = _903 * _895;
    uint _909 = _873 ? asuint(((_903 == 0.0f) || _898) ? 0.0f : _904) : 3212836864u;
    float _910 = asfloat(_859);
    precise float _911 = 0.001000000047497451305389404296875f * _910;
    float _915 = asfloat(_834);
    precise float _916 = 0.001000000047497451305389404296875f * _915;
    float _919 = asfloat(_857);
    precise float _920 = 0.001000000047497451305389404296875f * _919;
    uint _927 = min((((_157 + 3168u) >> 5u) << 2u), 2147483584u);
    uint _932 = asuint(asfloat(table_lists.Load<uint>((_927 >> 2u) * 4 + 0)));
    bool _934 = (_932 >> 31u) != 0u;
    uint _938 = min((_934 ? HEAP_VIEW_SLOT : _932), NULL_SLOT);
    uint _942 = min(((_934 ? (_932 << 4u) : 0u) + 32u), 2147483584u) >> 2u;
    float4 _955 = asfloat(uint4(heap_bab(_938).Load<uint>(_942 * 4 + 0), heap_bab(_938).Load<uint>((_942 + 1u) * 4 + 0), heap_bab(_938).Load<uint>((_942 + 2u) * 4 + 0), heap_bab(_938).Load<uint>((_942 + 3u) * 4 + 0)));
    float _956 = _955.x;
    precise float _960 = ((_910 == 0.0f) ? 0.0f : _911) - _955.w;
    precise float _961 = ((_915 == 0.0f) ? 0.0f : _916) - _955.y;
    precise float _962 = ((_919 == 0.0f) ? 0.0f : _920) - _955.z;
    precise float _964 = _956 + _960;
    precise float _965 = _961 * _961;
    precise float _968 = _962 * _962;
    bool _969 = _962 == 0.0f;
    precise float _971 = _962 * _578;
    precise float _974 = _964 * _964;
    precise float _977 = (_968) + (_965);
    precise float _978 = _956 * _956;
    precise float _982 = (_974) + _977;
    precise float _984 = mad(_964, _579, mad(_961, _577, (_969 || _697) ? 0.0f : _971)) * 2.0f;
    precise float _985 = _982 - (_978);
    precise float _986 = _985 * _704;
    float _989 = ((_985 == 0.0f) || _865) ? 0.0f : _986;
    uint _990 = asuint(_989);
    precise float _991 = (-0.0f) - _989;
    float _992 = mad(_984, _984, _991);
    bool _996 = _705 ? false : (!(0.0f > _992));
    precise float _1003 = 1.0f / asfloat(_996 ? _880 : 3296329728u);
    precise float _1006 = (-0.0f) - _984;
    float _1007 = asfloat(_996 ? asuint(sqrt(_992)) : _990);
    precise float _1008 = _1006 - _1007;
    uint _1010 = _996 ? asuint(_1008) : asuint(_992);
    precise float _1011 = _1007 - _984;
    float _1014 = asfloat(_996 ? asuint(_1011) : _990);
    float _1015 = asfloat(_996 ? asuint(_1003) : 3296329728u);
    precise float _1016 = _1014 * _1015;
    bool _1018 = _1015 == 0.0f;
    uint _1022 = _996 ? asuint(((_1014 == 0.0f) || _1018) ? 0.0f : _1016) : _990;
    float _1023 = asfloat(_1010);
    precise float _1024 = _1023 * _1015;
    precise float _1031 = 1000.0f * asfloat(_1022);
    uint _1034 = _996 ? asuint(_1031) : 3296329728u;
    precise float _1036 = 1000.0f * asfloat(_996 ? asuint(((_1023 == 0.0f) || _1018) ? 0.0f : _1024) : asuint(_962));
    uint _1038 = _996 ? asuint(_1036) : 3296329728u;
    float _1039 = asfloat(_1038);
    float _1041 = asfloat(_1034);
    bool _1044 = (0.0f < _1039) ? (!(0.0f < _1041)) : true;
    uint _1089;
    uint _1090;
    if (_1044)
    {
        _1089 = _1022;
        _1090 = _1038;
    }
    else
    {
        uint _1050 = asuint(asfloat(table_lists.Load<uint>((_125 >> 2u) * 4 + 0)));
        uint _1051 = min(_1050, NULL_SLOT);
        uint _1060 = asuint(asfloat(view_shifts.Load<uint>((min((min(_1050, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
        uint _1061 = 56u + _1060;
        bool _1070 = asfloat(heap_bab(_1051).Load<uint>((min(((_1061 < _1060) ? 56u : _1061), 2147483584u) >> 2u) * 4 + 0)) < _402;
        uint _1072 = _403 | _1038;
        float _1076 = ((_1072 & 2147483647u) == 0u) ? asfloat(_1072) : min(_402, _1039);
        uint _1079 = asuint(_1076) | _1034;
        _1089 = _1070 ? asuint(((_1079 & 2147483647u) == 0u) ? asfloat(_1079) : min(_1076, _1041)) : _1022;
        _1090 = (!_1070) ? 1u : (_1070 ? 0u : _1038);
    }
    bool _1092 = 0u != (_1044 ? 1u : _1090);
    float _1093 = asfloat(_902);
    float _1094 = asfloat(_909);
    uint _1103 = _1092 ? asuint((((_902 | _909) & 2147483647u) == 0u) ? asfloat(_902 & _909) : max(_1093, _1094)) : _1010;
    uint _1108 = _403 | _1103;
    uint _1118 = _1092 ? ((_1092 && ((0.0f < _1094) || (0.0f < _1093))) ? (_1092 ? asuint(((_1108 & 2147483647u) == 0u) ? asfloat(_1108) : min(_402, asfloat(_1103))) : _909) : 0u) : _1089;
    uint _1128 = asuint(asfloat(table_lists.Load<uint>((min((((_157 + 3200u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
    bool _1130 = (_1128 >> 31u) != 0u;
    uint _1134 = min((_1130 ? HEAP_VIEW_SLOT : _1128), NULL_SLOT);
    uint _1137 = min((_1130 ? (_1128 << 4u) : 0u), 2147483584u) >> 2u;
    float4 _1145 = asfloat(uint4(_235, _235, heap_bab(_1134).Load<uint>((_1137 + 2u) * 4 + 0), heap_bab(_1134).Load<uint>((_1137 + 3u) * 4 + 0)));
    float _1146 = _1145.z;
    float _1147 = _1145.w;
    uint _1154 = asuint(asfloat(table_lists.Load<uint>((_200 >> 2u) * 4 + 0)));
    bool _1156 = (_1154 >> 31u) != 0u;
    uint _1159 = _1156 ? (_1154 << 4u) : 0u;
    uint _1160 = min((_1156 ? HEAP_VIEW_SLOT : _1154), NULL_SLOT);
    uint _1172 = min((_1159 + 2048u), 2147483584u) >> 2u;
    float4 _1180 = asfloat(uint4(_235, _235, heap_bab(_1160).Load<uint>((_1172 + 2u) * 4 + 0), heap_bab(_1160).Load<uint>((_1172 + 3u) * 4 + 0)));
    float _1181 = _1180.z;
    float _1183 = _1180.w;
    uint _1187 = asuint(_1181) | _1118;
    float _1191 = ((_1187 & 2147483647u) == 0u) ? asfloat(_1187) : min(_1181, asfloat(_1118));
    uint _1192 = asuint(_1191);
    uint _1193 = uint(int(asfloat(heap_bab(_1160).Load<uint>((min((_1159 + 1200u), 2147483584u) >> 2u) * 4 + 0))));
    precise float _1208 = _1146 * _518;
    bool _1210 = _518 == 0.0f;
    precise float _1213 = _1147 * _501;
    bool _1215 = _501 == 0.0f;
    uint _1232 = ((uint((uint64_t(_1193) | (uint64_t(uint(int(_1193) >> int(31u))) << 32ull)) << 2ull) + 13912u) - 13912u) >> 2u;
    float4 _1247 = heap_tex2d(min(asuint(asfloat(table_lists.Load<uint>((min((((_96 + 192u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT)).Load(int3(uint2(uint(((_1146 == 0.0f) || _1210) ? 0.0f : _1208), uint(((_1147 == 0.0f) || _1215) ? 0.0f : _1213)), 0u));
    float _1249 = _1247.x;
    float _1250 = float(int(_75[(_1232 > 73u) ? 73u : _1232]));
    uint _1253 = (_242 >> 9u) & 1u;
    precise float _1255 = 0.25f * _1250;
    precise float _1259 = ((_1250 == 0.0f) ? 0.0f : _1255) + heap_tex2darr(min(asuint(asfloat(table_lists.Load<uint>((min((((_157 + 2400u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT)).Load(int4(uint3(63u & _468, 63u & _455, 0u), 0u)).x;
    float _1260 = frac(_1259);
    float _1262 = (_1260 >= 1.0f) ? 0.999999940395355224609375f : _1260;
    uint _1283;
    uint _1284;
    if ((_242 & 512u) == 0u)
    {
        _1283 = 4294967295u;
        _1284 = _1253;
    }
    else
    {
        uint _1279 = asuint(heap_tex2d(min(asuint(asfloat(table_lists.Load<uint>((min((((_96 + 256u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT)).Load(int3(uint2(_397, _396), 0u)).x);
        _1283 = _1279;
        _1284 = _1253 & uint(4294967295u != _1279);
    }
    float _1285 = asfloat(_675);
    bool _1286 = _1285 <= _1191;
    uint _1291 = asuint(asfloat(table_lists.Load<uint>((_200 >> 2u) * 4 + 0)));
    bool _1293 = (_1291 >> 31u) != 0u;
    uint _1297 = min((_1293 ? HEAP_VIEW_SLOT : _1291), NULL_SLOT);
    uint _1302 = min(((_1293 ? (_1291 << 4u) : 0u) + 1040u), 2147483584u) >> 2u;
    float4 _1310 = asfloat(uint4(_235, _235, heap_bab(_1297).Load<uint>((_1302 + 2u) * 4 + 0), heap_bab(_1297).Load<uint>((_1302 + 3u) * 4 + 0)));
    float _1311 = _1310.z;
    float _1312 = _1310.w;
    bool _1313 = _1311 < 1.0f;
    uint _7926;
    uint _7927;
    uint _7928;
    uint _7929;
    uint _7930;
    uint _7931;
    uint _7932;
    uint _7933;
    uint _7934;
    uint _7935;
    uint _7936;
    uint _7937;
    uint _7938;
    uint _7939;
    uint _7940;
    uint _7941;
    uint _7942;
    uint _7943;
    uint _7944;
    uint _7945;
    uint _7946;
    bool _9036;
    if (_1286 ? (!_1313) : true)
    {
        _7926 = 0u;
        _7927 = 0u;
        _7928 = 0u;
        _7929 = 0u;
        _7930 = 0u;
        _7931 = 0u;
        _7932 = 0u;
        _7933 = 0u;
        _7934 = 0u;
        _7935 = _675;
        _7936 = 1065353216u;
        _7937 = 1065353216u;
        _7938 = 1065353216u;
        _7939 = 0u;
        _7940 = 0u;
        _7941 = 1065353216u;
        _7942 = 1065353216u;
        _7943 = _675;
        _7944 = 1065353216u;
        _7945 = 0u;
        _7946 = 0u;
        _9036 = true;
    }
    else
    {
        float _1316 = rsqrt(_700);
        uint _1321 = min((((_157 + 1088u) >> 5u) << 2u), 2147483584u);
        precise float _1330 = _1316 * _578;
        bool _1331 = _1316 == 0.0f;
        float _1333 = (_1331 || _697) ? 0.0f : _1330;
        precise float _1334 = _1316 * _577;
        float _1337 = (_1331 || (_577 == 0.0f)) ? 0.0f : _1334;
        precise float _1338 = _1316 * _579;
        float _1341 = (_1331 || (_579 == 0.0f)) ? 0.0f : _1338;
        uint _1346 = asuint(asfloat(table_lists.Load<uint>((_200 >> 2u) * 4 + 0)));
        bool _1348 = (_1346 >> 31u) != 0u;
        uint _1351 = _1348 ? (_1346 << 4u) : 0u;
        uint _1352 = min((_1348 ? HEAP_VIEW_SLOT : _1346), NULL_SLOT);
        uint _1357 = min((_1351 + 1136u), 2147483584u) >> 2u;
        float2 _1364 = asfloat(uint2(heap_bab(_1352).Load<uint>(_1357 * 4 + 0), heap_bab(_1352).Load<uint>((_1357 + 1u) * 4 + 0)));
        uint _1372 = min((_1351 + 1168u), 2147483584u) >> 2u;
        float3 _1382 = asfloat(uint3(heap_bab(_1352).Load<uint>(_1372 * 4 + 0), heap_bab(_1352).Load<uint>((_1372 + 1u) * 4 + 0), heap_bab(_1352).Load<uint>((_1372 + 2u) * 4 + 0)));
        float _1383 = _1382.x;
        float _1384 = _1382.y;
        float _1385 = _1382.z;
        uint _1389 = min((_1351 + 2448u), 2147483584u) >> 2u;
        float3 _1399 = asfloat(uint3(heap_bab(_1352).Load<uint>(_1389 * 4 + 0), heap_bab(_1352).Load<uint>((_1389 + 1u) * 4 + 0), heap_bab(_1352).Load<uint>((_1389 + 2u) * 4 + 0)));
        float _1400 = _1399.x;
        float _1401 = _1399.y;
        float _1402 = _1399.z;
        precise float _1403 = _1384 * _1333;
        bool _1404 = _1384 == 0.0f;
        bool _1405 = _1333 == 0.0f;
        float _1409 = mad(_1385, _1341, mad(_1383, _1337, (_1404 || _1405) ? 0.0f : _1403));
        float _1419 = clamp(_1409, -1.0f, 1.0f);
        float _1420 = abs(_1419);
        precise float _1424 = 1.0f - _1420;
        precise float _1427 = _1419 + _1419;
        float _1430 = sqrt(_1424);
        float _1431 = mad(_1419, _1419, 1.0f);
        float _1432 = mad(_1420, mad(_1420, mad(_1420, -0.0187292993068695068359375f, 0.074261002242565155029296875f), -0.212114393711090087890625f), 1.570728778839111328125f);
        precise float _1434 = (-0.0f) - _1430;
        uint _1437 = asuint(mad(_1434, _1432, 3.1415927410125732421875f));
        precise float _1438 = _1430 * _1432;
        uint _1439 = asuint(_1438);
        bool _1444 = _1286 && (_1313 && (0.0f < _1419));
        uint _1451 = min((_1351 + 2560u), 2147483584u) >> 2u;
        float4 _1464 = asfloat(uint4(heap_bab(_1352).Load<uint>(_1451 * 4 + 0), heap_bab(_1352).Load<uint>((_1451 + 1u) * 4 + 0), heap_bab(_1352).Load<uint>((_1451 + 2u) * 4 + 0), heap_bab(_1352).Load<uint>((_1451 + 3u) * 4 + 0)));
        float _1465 = _1464.x;
        float _1466 = _1464.y;
        float _1467 = _1464.z;
        float _1468 = _1464.w;
        uint _1473 = asuint(asfloat(table_lists.Load<uint>((_927 >> 2u) * 4 + 0)));
        bool _1475 = (_1473 >> 31u) != 0u;
        uint _1479 = min((_1475 ? HEAP_VIEW_SLOT : _1473), NULL_SLOT);
        float4 _1489 = asfloat(uint4(_235, _235, _235, heap_bab(_1479).Load<uint>(((min(((_1475 ? (_1473 << 4u) : 0u) + 96u), 2147483584u) >> 2u) + 3u) * 4 + 0)));
        float _1490 = _1489.w;
        float _1491 = asfloat((_1286 && (_1313 && (!(_1420 >= 0.0f)))) ? _1437 : _1439);
        precise float _1492 = 2.86478900909423828125f * _1491;
        float4 _1500 = heap_tex2d(min(asuint(asfloat(table_lists.Load<uint>((_1321 >> 2u) * 4 + 0))), NULL_SLOT)).SampleLevel(samp0, float2(asfloat(_1444 ? 1054867456u : 1058013184u), saturate((_1491 == 0.0f) ? 0.0f : _1492)), 0.0f);
        float _1502 = _1500.x;
        float _1503 = _1500.y;
        float _1504 = _1500.z;
        precise float _1505 = _1465 * _1465;
        float _1507 = _1505;
        precise float _1508 = _1490 * _1490;
        float _1510 = _1508;
        precise float _1511 = 1.0f + _1507;
        precise float _1512 = 1.0f + _1510;
        precise float _1513 = 1.0f - _1507;
        precise float _1514 = (-0.0f) - _1427;
        precise float _1517 = 2.0f + _1510;
        precise float _1518 = 1.0f - _1510;
        float _1520 = log2(mad(_1465, _1514, _1511));
        precise float _1521 = 0.119366206228733062744140625f * _1518;
        float _1524 = (_1518 == 0.0f) ? 0.0f : _1521;
        float _1528 = log2(mad(_1514, _1490, _1512));
        precise float _1530 = (-0.52359879016876220703125f) + asfloat((_1286 && (_1313 && (!((-0.0f) >= _1419)))) ? _1437 : _1439);
        precise float _1532 = 1.5f * _1520;
        precise float _1536 = 1.0f / _1517;
        precise float _1537 = 1.90985929965972900390625f * _1530;
        float _1541 = saturate((_1530 == 0.0f) ? 0.0f : _1537);
        precise float _1542 = 1.5f * _1528;
        precise float _1547 = _1524 * _1536;
        float _1551 = ((_1524 == 0.0f) || (_1536 == 0.0f)) ? 0.0f : _1547;
        precise float _1552 = 1.0f / exp2((_1520 == 0.0f) ? 0.0f : _1532);
        precise float _1553 = _1551 * _1431;
        bool _1555 = _1431 == 0.0f;
        float _1557 = ((_1551 == 0.0f) || _1555) ? 0.0f : _1553;
        precise float _1559 = 1.0f / exp2((_1528 == 0.0f) ? 0.0f : _1542);
        precise float _1560 = 0.0596831031143665313720703125f * _1431;
        float _1562 = _1555 ? 0.0f : _1560;
        precise float _1563 = _1513 * _1552;
        float _1567 = ((_1513 == 0.0f) || (_1552 == 0.0f)) ? 0.0f : _1563;
        precise float _1568 = 0.079577468335628509521484375f * _1567;
        float _1571 = (_1567 == 0.0f) ? 0.0f : _1568;
        precise float _1572 = _1557 * _1559;
        float _1576 = ((_1557 == 0.0f) || (_1559 == 0.0f)) ? 0.0f : _1572;
        precise float _1577 = _1466 * _1571;
        float _1581 = ((_1466 == 0.0f) || (_1571 == 0.0f)) ? 0.0f : _1577;
        float _1582 = asfloat(_1444 ? asuint(_1364.x) : asuint(_1364.y));
        precise float _1583 = _1582 * _1504;
        bool _1584 = _1582 == 0.0f;
        float _1587 = (_1584 || (_1504 == 0.0f)) ? 0.0f : _1583;
        precise float _1588 = _1582 * _1503;
        float _1591 = (_1584 || (_1503 == 0.0f)) ? 0.0f : _1588;
        precise float _1592 = _1582 * _1502;
        float _1595 = (_1584 || (_1502 == 0.0f)) ? 0.0f : _1592;
        uint _1599;
        uint _1601;
        uint _1603;
        uint _1605;
        uint _1607;
        uint _1609;
        uint _1611;
        uint _1613;
        uint _1615;
        uint _1623;
        uint _1626;
        uint _1628;
        uint _1630;
        uint _1646;
        uint _1648;
        uint _1617;
        uint _1619;
        uint _1621;
        uint _1633;
        uint _1635;
        uint _1637;
        uint _1639;
        uint _1641;
        uint _1643;
        bool _9038;
        uint _9050;
        uint _9052;
        uint _9054;
        uint _9056;
        uint _9058;
        uint _9060;
        uint _9062;
        uint _9064;
        uint _9066;
        uint _9068;
        uint _9070;
        uint _9072;
        uint _9074;
        uint _9076;
        uint _9078;
        uint _9080;
        uint _9082;
        uint _9084;
        uint _9086;
        uint _1598 = 0u;
        uint _1600 = 0u;
        uint _1602 = 0u;
        uint _1604 = 0u;
        uint _1606 = 0u;
        uint _1608 = 0u;
        uint _1610 = 0u;
        uint _1612 = 0u;
        uint _1614 = 0u;
        uint _1616 = 0u;
        uint _1618 = 0u;
        uint _1620 = 0u;
        uint _1622 = _675;
        uint _1624 = 1065353216u;
        uint _1627 = 1065353216u;
        uint _1629 = 1065353216u;
        uint _1631 = _675;
        uint _1632 = 0u;
        uint _1634 = 0u;
        uint _1636 = 1065353216u;
        uint _1638 = 1065353216u;
        uint _1640 = 1065353216u;
        uint _1642 = _821;
        uint _1644 = 1036831949u;
        uint _1647 = 0u;
        float _1649;
        float _1668;
        uint _1669;
        float _1670;
        float _1677;
        float _1678;
        float _1679;
        float _1680;
        bool _1685;
        float _1686;
        uint _1687;
        bool _1689;
        float _1690;
        uint _1691;
        float _1695;
        uint _1696;
        bool _1699;
        float _1705;
        float _1707;
        precise float _1708;
        float _1715;
        uint _1716;
        bool _1717;
        for (;;)
        {
            _1649 = asfloat(_1631);
            precise float _1650 = _1191 - _1649;
            uint _1651 = asuint(_1650);
            float _1660 = max(0.00999999977648258209228515625f, _1650);
            uint _1664 = _1644 | asuint(_1660);
            _1668 = ((_1664 & 2147483647u) == 0u) ? asfloat(_1664) : min(asfloat(_1644), _1660);
            _1669 = asuint(_1668);
            _1670 = mad(_1668, _1262, _1649);
            uint _1673 = asuint(_1670) | _1192;
            _1677 = ((_1673 & 2147483647u) == 0u) ? asfloat(_1673) : min(_1670, _1191);
            _1678 = mad(_1677, _578, _919);
            _1679 = mad(_1677, _577, _915);
            _1680 = mad(_1677, _579, _910);
            precise float _1681 = _1678 - _775;
            precise float _1682 = _1679 - _766;
            precise float _1683 = _822 + _1680;
            precise float _1684 = 0.001000000047497451305389404296875f * _1678;
            _1685 = _1678 == 0.0f;
            _1686 = _1685 ? 0.0f : _1684;
            _1687 = asuint(_1686);
            precise float _1688 = 0.001000000047497451305389404296875f * _1679;
            _1689 = _1679 == 0.0f;
            _1690 = _1689 ? 0.0f : _1688;
            _1691 = asuint(_1690);
            precise float _1692 = _1681 * _1681;
            _1695 = mad(0.001000000047497451305389404296875f, _1680, _956);
            _1696 = asuint(_1695);
            precise float _1698 = _1686 * _1686;
            _1699 = _1686 == 0.0f;
            float _1703 = asfloat(march_k[143]);
            _1705 = sqrt(mad(_1683, _1683, mad(_1682, _1682, _1692)));
            _1707 = sqrt(mad(_1695, _1695, mad(_1690, _1690, _1698)));
            _1708 = _1705 - _822;
            precise float _1709 = _1708 - _802;
            precise float _1710 = _1709 * _804;
            _1715 = saturate(((_1709 == 0.0f) || (_804 == 0.0f)) ? 0.0f : _1710);
            _1716 = asuint(_1715);
            _1717 = _1703 >= _1707;
            uint _1782;
            uint _1783;
            uint _1784;
            if (_1717)
            {
                precise float _1718 = _1707 - _956;
                precise float _1720 = 1.0f / _1707;
                precise float _1721 = _1686 * _1720;
                bool _1722 = _1720 == 0.0f;
                float _1724 = (_1699 || _1722) ? 0.0f : _1721;
                float _1744 = asfloat(march_k[144]);
                float _1746 = min(_1718, 0.0500000007450580596923828125f);
                precise float _1757 = _1690 * _1720;
                float _1760 = ((_1690 == 0.0f) || _1722) ? 0.0f : _1757;
                precise float _1761 = _1695 * _1720;
                float _1764 = ((_1695 == 0.0f) || _1722) ? 0.0f : _1761;
                precise float _1765 = _956 + ((((asuint(_1718) & 2147483647u) > 2139095040u) || ((asuint(_1744) & 2147483647u) > 2139095040u)) ? min(_1746, _1744) : max(_1746, min(max(_1718, 0.0500000007450580596923828125f), _1744)));
                precise float _1766 = _1765 * _1760;
                bool _1767 = _1765 == 0.0f;
                precise float _1772 = _1765 * _1724;
                precise float _1777 = _1765 * _1764;
                _1782 = asuint((_1767 || (_1764 == 0.0f)) ? 0.0f : _1777);
                _1783 = asuint((_1767 || (_1760 == 0.0f)) ? 0.0f : _1766);
                _1784 = asuint((_1767 || (_1724 == 0.0f)) ? 0.0f : _1772);
            }
            else
            {
                _1782 = _1696;
                _1783 = _1691;
                _1784 = _1687;
            }
            precise float _1812 = _1183 * _1677;
            bool _1814 = _1677 == 0.0f;
            float _1855 = sqrt(((_1183 == 0.0f) || _1814) ? 0.0f : _1812);
            float _1856 = asfloat(_1784);
            precise float _1857 = _1384 * _1856;
            float _1861 = asfloat(_1783);
            float4 _1866 = heap_tex3d(march_k[0]).SampleLevel(samp1, float3(_518, _501, _1855), 0.0f);
            float _1868 = _1866.x;
            float _1869 = _1866.y;
            float _1870 = _1866.z;
            float4 _1872 = heap_tex3d(march_k[1]).SampleLevel(samp1, float3(_518, _501, _1855), 0.0f);
            float _1874 = _1872.x;
            float _1876 = _1872.y;
            float _1877 = _1872.z;
            float _1878 = asfloat(_1782);
            float _1879 = mad(_1385, _1878, mad(_1383, _1861, (_1404 || (_1856 == 0.0f)) ? 0.0f : _1857));
            float4 _1881 = heap_tex3d(march_k[2]).SampleLevel(samp1, float3(_518, _501, _1855), 0.0f);
            float _1883 = _1881.x;
            float _1884 = _1881.y;
            float _1885 = _1881.z;
            float4 _1887 = heap_tex3d(march_k[3]).SampleLevel(samp1, float3(_518, _501, _1855), 0.0f);
            float _1889 = _1887.x;
            float _1890 = _1887.y;
            float _1891 = _1887.z;
            float4 _1893 = heap_tex3d(march_k[4]).SampleLevel(samp1, float3(_518, _501, _1855), 0.0f);
            precise float _1898 = (-0.0f) - _1879;
            float _1899 = mad(_1898, _1384, _1856);
            float _1900 = mad(_1898, _1383, _1861);
            float _1901 = mad(_1898, _1385, _1878);
            precise float _1903 = _1899 * _1899;
            float _1908 = asfloat(march_k[145]);
            float4 _1935 = asfloat(uint4(_235, march_k[7], march_k[6], march_k[5]));
            float _1937 = _1935.z;
            float _1938 = _1935.w;
            float _1949 = asfloat(march_k[146]);
            float3 _1963 = asfloat(uint3(march_k[10], march_k[9], march_k[8]));
            float _1964 = _1963.x;
            uint _1968 = (0.0f < _1879) ? 1065353216u : 0u;
            precise float _1969 = _1908 + sqrt(mad(_1901, _1901, mad(_1900, _1900, _1903)));
            float _1970 = saturate(_1969);
            uint _1971 = asuint(_1970);
            float _1979 = (((_1968 | _1971) & 2147483647u) == 0u) ? asfloat(_1968 & _1971) : max(asfloat(_1968), _1970);
            precise float _1980 = _1964 * _1677;
            float _1984 = saturate(((_1964 == 0.0f) || _1814) ? 0.0f : _1980);
            uint _1985 = asuint(_1984);
            precise float _1986 = _1937 - _1984;
            precise float _1987 = _1938 * _1986;
            float _1991 = ((_1938 == 0.0f) || (_1986 == 0.0f)) ? 0.0f : _1987;
            uint _1992 = asuint(_1991);
            precise float _1993 = _1868 * _1562;
            bool _1995 = _1562 == 0.0f;
            precise float _1998 = _1869 * _1562;
            precise float _2002 = _1870 * _1562;
            precise float _2006 = _1874 * _1576;
            bool _2008 = _1576 == 0.0f;
            precise float _2011 = _1876 * _1576;
            precise float _2015 = _1877 * _1576;
            bool _2019 = _1937 > _1984;
            precise float _2020 = _1991 + _1984;
            precise float _2023 = _1937 * _1984;
            precise float _2031 = 1.0f / asfloat(_2019 ? asuint(_2020) : _1992);
            uint _2033 = _2019 ? asuint(_2031) : _1992;
            float _2034 = asfloat(_2019 ? asuint(((_1937 == 0.0f) || (_1984 == 0.0f)) ? 0.0f : _2023) : _1985);
            float _2035 = asfloat(_2033);
            precise float _2036 = _2034 * _2035;
            uint _2042 = _2019 ? asuint(((_2034 == 0.0f) || (_2035 == 0.0f)) ? 0.0f : _2036) : _1985;
            bool _2043 = !_2019;
            float _2044 = asfloat(_2042);
            precise float _2045 = 1.00000095367431640625f - _2044;
            precise float _2049 = 1.0f - _1937;
            precise float _2052 = (-1.0f) + _2044;
            precise float _2056 = asfloat(_2043 ? asuint(_2045) : _1647) - _2035;
            float _2059 = asfloat(_2043 ? asuint(_2049) : asuint(_1874));
            float _2060 = asfloat(_2043 ? asuint(_2052) : _2042);
            precise float _2061 = _2059 * _2060;
            precise float _2069 = 1.0f / asfloat(_2043 ? asuint(_2056) : _2033);
            uint _2076 = _2043 ? asuint(mad(asfloat(_2043 ? asuint(((_2059 == 0.0f) || (_2060 == 0.0f)) ? 0.0f : _2061) : _2042), asfloat(_2043 ? asuint(_2069) : _2033), 1.0f)) : _2042;
            precise float _2092 = _1935.y + (-1.0f);
            float _2093 = asfloat(_2076);
            float _2101 = mad(_2092, saturate(_2093), 1.0f);
            precise float _2102 = 9.9999997473787516355514526367188e-05f * _2101;
            float _2105 = (_2101 == 0.0f) ? 0.0f : _2102;
            float _2116 = asfloat(march_k[147]);
            float2 _2139 = float2(asfloat(march_k[148]), asfloat(march_k[149]));
            float _2140 = asfloat(march_k[150]);
            float _2159 = asfloat(march_k[151]);
            float _2160 = asfloat(march_k[152]);
            float _2161 = asfloat(march_k[153]);
            float _2162 = asfloat(march_k[154]);
            float _2163 = mad(_2116, saturate(mad(_1705, _1963.y, _1963.z)), _1949);
            precise float _2164 = (((_1874 == 0.0f) || _2008) ? 0.0f : _2006) + (((_1868 == 0.0f) || _1995) ? 0.0f : _1993);
            precise float _2165 = (((_1876 == 0.0f) || _2008) ? 0.0f : _2011) + (((_1869 == 0.0f) || _1995) ? 0.0f : _1998);
            precise float _2166 = (((_1877 == 0.0f) || _2008) ? 0.0f : _2015) + (((_1870 == 0.0f) || _1995) ? 0.0f : _2002);
            precise float _2167 = _2105 * _2163;
            float _2171 = ((_2105 == 0.0f) || (_2163 == 0.0f)) ? 0.0f : _2167;
            float _2172 = mad(_2164, _1979, _1893.x);
            float _2173 = mad(_2165, _1979, _1893.y);
            float _2174 = mad(_2166, _1979, _1893.z);
            precise float _2175 = _2171 * _1884;
            bool _2176 = _2171 == 0.0f;
            float _2179 = (_2176 || (_1884 == 0.0f)) ? 0.0f : _2175;
            uint _2180 = asuint(_2179);
            precise float _2181 = _2171 * _1883;
            float _2184 = (_2176 || (_1883 == 0.0f)) ? 0.0f : _2181;
            uint _2185 = asuint(_2184);
            precise float _2186 = _2171 * _1885;
            float _2189 = (_2176 || (_1885 == 0.0f)) ? 0.0f : _2186;
            uint _2190 = asuint(_2189);
            precise float _2191 = _2160 * _2173;
            float _2195 = ((_2160 == 0.0f) || (_2173 == 0.0f)) ? 0.0f : _2191;
            precise float _2196 = _2161 * _2174;
            float _2200 = ((_2161 == 0.0f) || (_2174 == 0.0f)) ? 0.0f : _2196;
            precise float _2201 = _2159 * _2172;
            float _2205 = ((_2159 == 0.0f) || (_2172 == 0.0f)) ? 0.0f : _2201;
            float _2212 = (((_2185 | _2180) & 2147483647u) == 0u) ? asfloat(_2185 & _2180) : max(_2184, _2179);
            uint _2214 = asuint(_2212);
            float _2220 = (((_2214 | _2190) & 2147483647u) == 0u) ? asfloat(_2214 & _2190) : max(_2212, _2189);
            precise float _2221 = _2195 * _2171;
            float _2224 = ((_2195 == 0.0f) || _2176) ? 0.0f : _2221;
            precise float _2225 = _2200 * _2171;
            float _2228 = ((_2200 == 0.0f) || _2176) ? 0.0f : _2225;
            precise float _2229 = _2205 * _2171;
            float _2232 = ((_2205 == 0.0f) || _2176) ? 0.0f : _2229;
            precise float _2233 = _2171 * _1891;
            float _2236 = (_2176 || (_1891 == 0.0f)) ? 0.0f : _2233;
            uint _2237 = asuint(_2236);
            precise float _2238 = _2171 * _1890;
            float _2241 = (_2176 || (_1890 == 0.0f)) ? 0.0f : _2238;
            uint _2242 = asuint(_2241);
            precise float _2243 = _2171 * _1889;
            float _2246 = (_2176 || (_1889 == 0.0f)) ? 0.0f : _2243;
            uint _2247 = asuint(_2246);
            precise float _2248 = _2140 * _2220;
            uint _2646;
            uint _2647;
            uint _2648;
            uint _2649;
            uint _2650;
            uint _2651;
            uint _2652;
            uint _2653;
            uint _2654;
            uint _2655;
            uint _2656;
            uint _2657;
            uint _2658;
            if (asfloat(march_k[11]) > _1680)
            {
                float4 _2274 = asfloat(uint4(_235, _235, _235, march_k[12]));
                float _2275 = _2274.w;
                float2 _2286 = float2(asfloat(march_k[155]), asfloat(march_k[156]));
                float _2290 = saturate(mad(_1677, _2286.x, _2286.y));
                precise float _2291 = _2275 * _2290;
                float _2295 = ((_2275 == 0.0f) || (_2290 == 0.0f)) ? 0.0f : _2291;
                uint _2372;
                uint _2373;
                if (0.0f < _2295)
                {
                    float3 _2322 = asfloat(uint3(march_k[15], march_k[14], march_k[13]));
                    float3 _2334 = asfloat(uint3(_235, _235, march_k[16]));
                    float _2335 = _2334.z;
                    float4 _2354 = heap_tex3d(march_k[17]).SampleLevel(samp2, float3(mad(_2335, _1679, _2322.x), mad(_2335, _1678, _2322.y), mad(_2335, _1680, _2322.z)), 0.0f);
                    precise float _2358 = (-0.5f) + _2354.x;
                    precise float _2360 = (-0.5f) + _2354.y;
                    precise float _2361 = _2358 * _2295;
                    bool _2363 = _2295 == 0.0f;
                    precise float _2367 = _2360 * _2295;
                    _2372 = asuint(((_2358 == 0.0f) || _2363) ? 0.0f : _2361);
                    _2373 = asuint(((_2360 == 0.0f) || _2363) ? 0.0f : _2367);
                }
                else
                {
                    _2372 = 0u;
                    _2373 = 0u;
                }
                float _2402 = asfloat(_2372);
                precise float _2403 = _2402 + _1679;
                precise float _2405 = asfloat(_2373) + _1678;
                precise float _2406 = _2402 + _1680;
                float2 _2429 = float2(asfloat(march_k[157]), asfloat(march_k[158]));
                float2 _2442 = float2(asfloat(march_k[159]), asfloat(march_k[160]));
                float _2470 = asfloat(march_k[161]);
                precise float _2472 = 1.0000000116860974230803549289703e-07f + asfloat(uint4(_235, _235, _235, march_k[18])).w;
                float _2474 = asfloat(march_k[162]);
                precise float _2476 = 1.0f / _2472;
                float4 _2479 = heap_tex2d(march_k[19]).SampleLevel(samp3, float2(mad(_2429.x, _2403, _2442.x), mad(_2405, _2474, _2470)), 0.0f);
                float _2482 = _2479.y;
                float _2483 = _2479.z;
                precise float _2486 = _2482 - asfloat(march_k[20]);
                precise float _2487 = _2479.x - _2406;
                precise float _2489 = _2487 * _2476;
                float _2494 = saturate(((_2487 == 0.0f) || (_2476 == 0.0f)) ? 0.0f : _2489);
                uint _2497 = (_1680 < _2486) ? 0u : 1065353216u;
                precise float _2499 = _2494 * _2483;
                float _2503 = ((_2494 == 0.0f) || (_2483 == 0.0f)) ? 0.0f : _2499;
                uint _2504 = (asfloat(march_k[21]) < _1649) ? (((0.0f < _2482) && (_2406 < _2482)) ? 1065353216u : 0u) : _1634;
                uint _9148;
                uint _9149;
                uint _9150;
                uint _9151;
                uint _9152;
                uint _9153;
                uint _9154;
                uint _9155;
                uint _9156;
                uint _9157;
                uint _9158;
                uint _9159;
                uint _9160;
                uint _9161;
                if (0.0f < _2503)
                {
                    float3 _2531 = asfloat(uint3(march_k[24], march_k[23], march_k[22]));
                    float _2532 = _2531.x;
                    float _2533 = _2531.y;
                    float _2534 = _2531.z;
                    float _2546 = asfloat(march_k[163]);
                    float _2547 = asfloat(march_k[164]);
                    float3 _2561 = asfloat(uint3(march_k[27], march_k[26], march_k[25]));
                    float _2562 = _2561.x;
                    float _2563 = _2561.y;
                    float _2564 = _2561.z;
                    float3 _2578 = asfloat(uint3(march_k[30], march_k[29], march_k[28]));
                    precise float _2582 = _2562 * _2503;
                    bool _2584 = _2503 == 0.0f;
                    float _2586 = ((_2562 == 0.0f) || _2584) ? 0.0f : _2582;
                    uint _2587 = asuint(_2586);
                    precise float _2588 = _2563 * _2503;
                    float _2591 = ((_2563 == 0.0f) || _2584) ? 0.0f : _2588;
                    uint _2592 = asuint(_2591);
                    precise float _2593 = _2564 * _2503;
                    float _2596 = ((_2564 == 0.0f) || _2584) ? 0.0f : _2593;
                    uint _2597 = asuint(_2596);
                    float _2610 = (((_2587 | _2592) & 2147483647u) == 0u) ? asfloat(_2587 & _2592) : max(_2586, _2591);
                    uint _2612 = asuint(_2610);
                    float _2618 = (((_2612 | _2597) & 2147483647u) == 0u) ? asfloat(_2612 & _2597) : max(_2610, _2596);
                    precise float _2620 = _2532 * _2618;
                    bool _2622 = _2618 == 0.0f;
                    precise float _2626 = _2533 * _2618;
                    precise float _2631 = _2534 * _2618;
                    precise float _2636 = _2546 * _2618;
                    precise float _2641 = _2547 * _2618;
                    _9148 = _2504;
                    _9149 = asuint(mad(_2578.z, _2503, _2236));
                    _9150 = asuint(mad(_2578.y, _2503, _2241));
                    _9151 = asuint(mad(_2578.x, _2503, _2246));
                    _9152 = _2597;
                    _9153 = _2497;
                    _9154 = _2592;
                    _9155 = _2587;
                    _9156 = asuint(((_2534 == 0.0f) || _2622) ? 0.0f : _2631);
                    _9157 = asuint(((_2532 == 0.0f) || _2622) ? 0.0f : _2620);
                    _9158 = asuint(((_2533 == 0.0f) || _2622) ? 0.0f : _2626);
                    _9159 = asuint(((_2547 == 0.0f) || _2622) ? 0.0f : _2641);
                    _9160 = asuint(((_2546 == 0.0f) || _2622) ? 0.0f : _2636);
                    _9161 = asuint(_2618);
                }
                else
                {
                    _9148 = _2504;
                    _9149 = _2237;
                    _9150 = _2242;
                    _9151 = _2247;
                    _9152 = 0u;
                    _9153 = _2497;
                    _9154 = 0u;
                    _9155 = 0u;
                    _9156 = 0u;
                    _9157 = 0u;
                    _9158 = 0u;
                    _9159 = 0u;
                    _9160 = 0u;
                    _9161 = 0u;
                }
                _1635 = _9148;
                _2646 = _9149;
                _2647 = _9150;
                _2648 = _9151;
                _2649 = _9152;
                _2650 = _9153;
                _2651 = _9154;
                _2652 = _9155;
                _2653 = _9156;
                _2654 = _9157;
                _2655 = _9158;
                _2656 = _9159;
                _2657 = _9160;
                _2658 = _9161;
            }
            else
            {
                _1635 = _1634;
                _2646 = _2237;
                _2647 = _2242;
                _2648 = _2247;
                _2649 = 0u;
                _2650 = 1065353216u;
                _2651 = 0u;
                _2652 = 0u;
                _2653 = 0u;
                _2654 = 0u;
                _2655 = 0u;
                _2656 = 0u;
                _2657 = 0u;
                _2658 = 0u;
            }
            precise float _2659 = 1.0f / _802;
            precise float _2660 = (-0.0f) - _1708;
            precise float _2661 = _2660 * _2659;
            precise float _2666 = (((_2660 == 0.0f) || (_2659 == 0.0f)) ? 0.0f : _2661) + 1.0f;
            float _2667 = saturate(_2666);
            float _2686 = asfloat(march_k[165]);
            float4 _2698 = asfloat(uint4(_235, _235, march_k[32], march_k[31]));
            float _2714 = mad(_2698.w, _2667, _1678);
            float _2715 = mad(_2698.z, _2667, _1679);
            float4 _2720 = heap_tex2d(march_k[33]).SampleLevel(samp2, float2(mad(_2715, _2686, 0.5f), mad(_2714, _2686, 0.5f)), 0.0f);
            float _2722 = _2720.x;
            uint _2839;
            uint _2840;
            if ((0.0f < _2722) || (0.0f > _2722))
            {
                float3 _2761 = asfloat(uint3(march_k[36], march_k[35], march_k[34]));
                precise float _2778 = _2761.x + _2715;
                precise float _2779 = _2761.y + _2714;
                precise float _2780 = _2761.z + _1680;
                precise float _2781 = 0.00200000009499490261077880859375f * _2778;
                precise float _2785 = 0.00200000009499490261077880859375f * _2779;
                precise float _2788 = 0.001000000047497451305389404296875f * _2780;
                precise float _2796 = (-0.0500000007450580596923828125f) + asfloat(uint4(_235, _235, _235, march_k[37])).w;
                float4 _2806 = asfloat(uint4(_235, _235, _235, march_k[38]));
                float _2807 = _2806.w;
                precise float _2808 = _1715 - _2796;
                precise float _2809 = (-0.0f) - _2808;
                precise float _2810 = 20.0f * _2809;
                precise float _2814 = ((_2809 == 0.0f) ? 0.0f : _2810) + 1.0f;
                float _2815 = saturate(_2814);
                precise float _2816 = _2815 * _2722;
                float _2820 = ((_2815 == 0.0f) || (_2722 == 0.0f)) ? 0.0f : _2816;
                precise float _2821 = (-0.75f) + heap_tex3d(march_k[39]).SampleLevel(samp4, float3((_2778 == 0.0f) ? 0.0f : _2781, (_2779 == 0.0f) ? 0.0f : _2785, (_2780 == 0.0f) ? 0.0f : _2788), 0.0f).x;
                precise float _2823 = _2821 * 4.0f;
                precise float _2825 = (-0.0f) - saturate(_2823);
                float _2826 = mad(_2820, _2807, _2825);
                precise float _2828 = _2807 * _2820;
                _2839 = asuint(max_zero(_2826));
                _2840 = asuint(((_2807 == 0.0f) || (_2820 == 0.0f)) ? 0.0f : _2828);
            }
            else
            {
                _2839 = 0u;
                _2840 = 0u;
            }
            float _2864 = asfloat(march_k[166]);
            uint _2865 = march_k[167];
            float _2866 = asfloat(march_k[168]);
            uint _2867 = march_k[169];
            float _2868 = asfloat(_2840);
            uint _3063;
            uint _3064;
            uint _3065;
            if (0.0f < _2868)
            {
                float2 _2892 = float2(asfloat(march_k[170]), asfloat(march_k[171]));
                float _2893 = asfloat(march_k[172]);
                uint _9141;
                uint _9144;
                uint _9147;
                if (_2893 <= 0.0f)
                {
                    _9141 = _2839;
                    _9144 = _2867;
                    _9147 = _2865;
                }
                else
                {
                    float _2946 = mad(asfloat(march_k[41]), _1679, asfloat(march_k[40]));
                    float _2947 = mad(asfloat(march_k[43]), _1678, asfloat(march_k[42]));
                    precise float _2948 = (-0.5f) + _2946;
                    precise float _2949 = (-0.5f) + _2947;
                    float _2950 = abs(_2948);
                    float _2951 = abs(_2949);
                    uint _2953 = asuint(_2950);
                    uint _2954 = asuint(_2951);
                    precise float _2961 = (-0.5f) + ((((_2953 | _2954) & 2147483647u) == 0u) ? asfloat(_2953 & _2954) : max(_2950, _2951));
                    precise float _2962 = (-4.0f) * _2961;
                    float _2966 = saturate((_2961 == 0.0f) ? 0.0f : _2962);
                    uint _9140;
                    uint _9143;
                    uint _9146;
                    if (0.0f < _2966)
                    {
                        precise float _2986 = _1680 - heap_tex2d(march_k[44]).SampleLevel(samp5, float2(_2946, _2947), 0.0f).x;
                        uint _9139;
                        uint _9142;
                        uint _9145;
                        if (0.0f < _2986)
                        {
                            precise float _2991 = _2986 - _2893;
                            precise float _2992 = _2966 * _2868;
                            bool _2993 = _2966 == 0.0f;
                            float _2996 = (_2993 || (_2868 == 0.0f)) ? 0.0f : _2992;
                            float _3029 = asfloat(march_k[173]);
                            precise float _3030 = _3029 * _2991;
                            float _3035 = saturate(((_3029 == 0.0f) || (_2991 == 0.0f)) ? 0.0f : _3030);
                            precise float _3036 = (-0.25f) * _2966;
                            precise float _3039 = _2996 * _3035;
                            float _3044 = mad(_2993 ? 0.0f : _3036, _3035, 1.25f);
                            precise float _3049 = _2864 * _3044;
                            bool _3051 = _3044 == 0.0f;
                            precise float _3055 = _2866 * _3044;
                            _9139 = asuint(mad(_2892.y, ((_2996 == 0.0f) || (_3035 == 0.0f)) ? 0.0f : _3039, asfloat(_2839)));
                            _9142 = asuint(((_2866 == 0.0f) || _3051) ? 0.0f : _3055);
                            _9145 = asuint(((_2864 == 0.0f) || _3051) ? 0.0f : _3049);
                        }
                        else
                        {
                            _9139 = _2839;
                            _9142 = _2867;
                            _9145 = _2865;
                        }
                        _9140 = _9139;
                        _9143 = _9142;
                        _9146 = _9145;
                    }
                    else
                    {
                        _9140 = _2839;
                        _9143 = _2867;
                        _9146 = _2865;
                    }
                    _9141 = _9140;
                    _9144 = _9143;
                    _9147 = _9146;
                }
                _3063 = _9141;
                _3064 = _9144;
                _3065 = _9147;
            }
            else
            {
                _3063 = _2839;
                _3064 = _2867;
                _3065 = _2865;
            }
            float2 _3088 = float2(asfloat(march_k[174]), asfloat(march_k[175]));
            float4 _3098 = asfloat(uint4(_235, _235, _235, march_k[45]));
            float _3099 = _3098.w;
            float3 _3112 = asfloat(uint3(march_k[48], march_k[47], march_k[46]));
            float3 _3129 = asfloat(uint3(march_k[51], march_k[50], march_k[49]));
            float _3130 = _3129.x;
            float _3131 = _3129.y;
            float _3132 = _3129.z;
            float3 _3146 = asfloat(uint3(march_k[54], march_k[53], march_k[52]));
            float _3165 = asfloat(_3063);
            precise float _3166 = _3130 * _3165;
            bool _3168 = _3165 == 0.0f;
            float _3170 = ((_3130 == 0.0f) || _3168) ? 0.0f : _3166;
            uint _3171 = asuint(_3170);
            precise float _3172 = _3131 * _3165;
            float _3175 = ((_3131 == 0.0f) || _3168) ? 0.0f : _3172;
            uint _3176 = asuint(_3175);
            precise float _3177 = _3132 * _3165;
            float _3180 = ((_3132 == 0.0f) || _3168) ? 0.0f : _3177;
            uint _3181 = asuint(_3180);
            float _3183 = saturate(mad(_1677, asfloat(uint4(_235, _235, _235, march_k[56])).w, asfloat(march_k[55])));
            float _3185 = mad(_3130, _3165, asfloat(_2652));
            uint _3186 = asuint(_3185);
            float _3188 = mad(_3131, _3165, asfloat(_2651));
            uint _3189 = asuint(_3188);
            float _3191 = mad(_3132, _3165, asfloat(_2649));
            uint _3192 = asuint(_3191);
            float _3199 = (((_3171 | _3176) & 2147483647u) == 0u) ? asfloat(_3171 & _3176) : max(_3170, _3175);
            uint _3201 = asuint(_3199);
            float _3207 = (((_3201 | _3181) & 2147483647u) == 0u) ? asfloat(_3201 & _3181) : max(_3199, _3180);
            float _3209 = mad(_3146.x, _3165, asfloat(_2648));
            uint _3210 = asuint(_3209);
            float _3212 = mad(_3146.y, _3165, asfloat(_2647));
            uint _3213 = asuint(_3212);
            float _3215 = mad(_3146.z, _3165, asfloat(_2646));
            uint _3216 = asuint(_3215);
            precise float _3218 = _3207 + asfloat(_2658);
            precise float _3220 = _3183 * _3207;
            float _3226 = mad(_3112.y, _3207, asfloat(_2655));
            float _3229 = mad(_3112.z, _3207, asfloat(_2653));
            float _3233 = mad(_3207, asfloat(_3065), asfloat(_2657));
            float _3237 = mad(_3207, asfloat(_3064), asfloat(_2656));
            float _3240 = mad(_3112.x, ((_3183 == 0.0f) || (_3207 == 0.0f)) ? 0.0f : _3220, asfloat(_2654));
            float _3242 = mad(_2139.y, _3218, ((_2140 == 0.0f) || (_2220 == 0.0f)) ? 0.0f : _2248);
            precise float _3244 = _3099 * _3218;
            float _3248 = ((_3099 == 0.0f) || (_3218 == 0.0f)) ? 0.0f : _3244;
            precise float _3250 = _3218 + _2220;
            bool _3251 = 0.0f < _3250;
            precise float _3252 = 1.0f / _3250;
            float _3255 = asfloat(_3251 ? asuint(_3252) : asuint(_3218));
            precise float _3256 = _3255 * _3242;
            bool _3257 = _3255 == 0.0f;
            precise float _3263 = _3255 * _3250;
            uint _3268 = _3251 ? asuint((_3257 || (_3250 == 0.0f)) ? 0.0f : _3263) : 1065353216u;
            precise float _3269 = _3255 * _3248;
            precise float _3275 = _3255 * _3233;
            precise float _3281 = _3255 * _3237;
            precise float _3287 = _3255 * _3240;
            uint _3292 = _3251 ? asuint((_3257 || (_3240 == 0.0f)) ? 0.0f : _3287) : asuint(_3240);
            precise float _3293 = _3255 * _3226;
            uint _3298 = _3251 ? asuint((_3257 || (_3226 == 0.0f)) ? 0.0f : _3293) : asuint(_3226);
            precise float _3299 = _3255 * _3229;
            uint _3304 = _3251 ? asuint((_3257 || (_3229 == 0.0f)) ? 0.0f : _3299) : asuint(_3229);
            float _3306 = saturate(mad(_3088.x, _1649, _3088.y));
            uint _3614;
            uint _3615;
            uint _3616;
            uint _3617;
            uint _3618;
            uint _3619;
            if (1.0f > _3306)
            {
                float _3308 = asfloat(_3251 ? asuint((_3257 || (_3233 == 0.0f)) ? 0.0f : _3275) : asuint(_3233));
                float _3312 = asfloat(_3251 ? asuint((_3257 || (_3237 == 0.0f)) ? 0.0f : _3281) : asuint(_3237));
                uint _9133;
                uint _9134;
                uint _9135;
                uint _9136;
                uint _9137;
                uint _9138;
                if (((0.0f < _3308) || (0.0f > _3308)) ? (!((0.0f < _3312) || (0.0f > _3312))) : true)
                {
                    _9133 = _3216;
                    _9134 = _3213;
                    _9135 = _3210;
                    _9136 = _3192;
                    _9137 = _3189;
                    _9138 = _3186;
                }
                else
                {
                    precise float _3318 = 1.0f / _3312;
                    float4 _3342 = asfloat(uint4(_235, _235, march_k[58], march_k[57]));
                    float _3343 = _3342.z;
                    float _3344 = _3342.w;
                    float4 _3355 = asfloat(uint4(_235, _235, march_k[60], march_k[59]));
                    float _3358 = _3355.w;
                    float3 _3371 = asfloat(uint3(march_k[63], march_k[62], march_k[61]));
                    float _3372 = _3371.x;
                    float _3373 = _3371.y;
                    float _3374 = _3371.z;
                    precise float _3375 = _3343 * _1679;
                    bool _3376 = _3343 == 0.0f;
                    float _3378 = (_3376 || _1689) ? 0.0f : _3375;
                    uint _3379 = asuint(_3355.z) * 3u;
                    precise float _3380 = _3343 * _1678;
                    float _3382 = (_3376 || _1685) ? 0.0f : _3380;
                    precise float _3384 = _3344 * _1680;
                    float _3388 = ((_3344 == 0.0f) || (_1680 == 0.0f)) ? 0.0f : _3384;
                    float _3397 = asfloat(_3251 ? asuint((_3257 || (_3248 == 0.0f)) ? 0.0f : _3269) : asuint(_3248));
                    precise float _3398 = _3372 * _3397;
                    bool _3400 = _3397 == 0.0f;
                    float _3402 = ((_3372 == 0.0f) || _3400) ? 0.0f : _3398;
                    uint _3404 = ((uint((uint64_t(_3379) | (uint64_t(uint(int(_3379) >> int(31u))) << 32ull)) << 2ull) + 13928u) - 13912u) >> 2u;
                    uint _3409 = _3379 + 1u;
                    precise float _3410 = _3358 + (-1.0f);
                    precise float _3412 = _3373 * _3397;
                    float _3415 = ((_3373 == 0.0f) || _3400) ? 0.0f : _3412;
                    precise float _3422 = _3374 * _3397;
                    float _3425 = ((_3374 == 0.0f) || _3400) ? 0.0f : _3422;
                    precise float _3427 = _3410 * _3402;
                    bool _3428 = _3410 == 0.0f;
                    bool _3429 = _3402 == 0.0f;
                    uint _3433 = ((uint((uint64_t(_3409) | (uint64_t(uint(int(_3409) >> int(31u))) << 32ull)) << 2ull) + 13928u) - 13912u) >> 2u;
                    uint _3438 = _3379 + 2u;
                    precise float _3439 = _3410 * _3415;
                    bool _3440 = _3415 == 0.0f;
                    precise float _3444 = (-0.0f) - ((_3428 || _3429) ? 0.0f : _3427);
                    precise float _3452 = _3410 * _3425;
                    bool _3453 = _3425 == 0.0f;
                    precise float _3457 = _3358 * _3402;
                    bool _3458 = _3358 == 0.0f;
                    uint _3462 = ((uint((uint64_t(_3438) | (uint64_t(uint(int(_3438) >> int(31u))) << 32ull)) << 2ull) + 13928u) - 13912u) >> 2u;
                    uint _3467 = _3379 + 3u;
                    precise float _3468 = _3358 * _3415;
                    precise float _3472 = _3358 * _3425;
                    precise float _3481 = (-0.0f) - ((_3458 || _3429) ? 0.0f : _3457);
                    precise float _3484 = (-0.0f) - ((_3428 || _3440) ? 0.0f : _3439);
                    uint _3487 = ((uint((uint64_t(_3467) | (uint64_t(uint(int(_3467) >> int(31u))) << 32ull)) << 2ull) + 13928u) - 13912u) >> 2u;
                    uint _3492 = _3379 + 4u;
                    precise float _3493 = (-0.0f) - ((_3458 || _3440) ? 0.0f : _3468);
                    precise float _3496 = (-0.0f) - ((_3428 || _3453) ? 0.0f : _3452);
                    precise float _3504 = (-0.0f) - ((_3458 || _3453) ? 0.0f : _3472);
                    uint _3507 = _3379 + 5u;
                    uint _3509 = ((uint((uint64_t(_3492) | (uint64_t(uint(int(_3492) >> int(31u))) << 32ull)) << 2ull) + 13928u) - 13912u) >> 2u;
                    uint _3529 = ((uint((uint64_t(_3507) | (uint64_t(uint(int(_3507) >> int(31u))) << 32ull)) << 2ull) + 13928u) - 13912u) >> 2u;
                    uint _3545 = march_k[176];
                    float4 _3554 = heap_tex3d(_3545).SampleLevel(samp4, float3(mad(asfloat(_75[(_3404 > 73u) ? 73u : _3404]), _3397, mad(_3378, 4.0f, _3481)), mad(asfloat(_75[(_3433 > 73u) ? 73u : _3433]), _3397, mad(_3382, 4.0f, _3493)), mad(asfloat(_75[(_3462 > 73u) ? 73u : _3462]), _3397, mad(_3388, 4.0f, _3504))), 0.0f);
                    float _3556 = _3554.x;
                    precise float _3560 = _3556 - _3308;
                    precise float _3561 = heap_tex3d(_3545).SampleLevel(samp4, float3(mad(asfloat(_75[(_3487 > 73u) ? 73u : _3487]), _3397, mad(_3378, 4.0f, _3444)), mad(asfloat(_75[(_3509 > 73u) ? 73u : _3509]), _3397, mad(_3382, 4.0f, _3484)), mad(asfloat(_75[(_3529 > 73u) ? 73u : _3529]), _3397, mad(_3388, 4.0f, _3496))), 0.0f).x - _3556;
                    float _3562 = mad(_3358, _3561, _3560);
                    precise float _3563 = _3562 * _3318;
                    float _3568 = saturate(((_3562 == 0.0f) || (_3318 == 0.0f)) ? 0.0f : _3563);
                    precise float _3569 = _3568 * _3568;
                    float _3571 = _3569;
                    precise float _3572 = (-2.0f) * _3568;
                    precise float _3573 = _3572 + 3.0f;
                    precise float _3575 = _3571 * _3573;
                    precise float _3580 = (-0.0f) - _3571;
                    float _3582 = mad(mad(_3580, _3573, 1.0f), _3306, ((_3571 == 0.0f) || (_3573 == 0.0f)) ? 0.0f : _3575);
                    precise float _3583 = _3582 * _3185;
                    bool _3584 = _3582 == 0.0f;
                    precise float _3589 = _3582 * _3188;
                    precise float _3594 = _3582 * _3191;
                    precise float _3599 = _3582 * _3209;
                    precise float _3604 = _3582 * _3212;
                    precise float _3609 = _3582 * _3215;
                    _9133 = asuint((_3584 || (_3215 == 0.0f)) ? 0.0f : _3609);
                    _9134 = asuint((_3584 || (_3212 == 0.0f)) ? 0.0f : _3604);
                    _9135 = asuint((_3584 || (_3209 == 0.0f)) ? 0.0f : _3599);
                    _9136 = asuint((_3584 || (_3191 == 0.0f)) ? 0.0f : _3594);
                    _9137 = asuint((_3584 || (_3188 == 0.0f)) ? 0.0f : _3589);
                    _9138 = asuint((_3584 || (_3185 == 0.0f)) ? 0.0f : _3583);
                }
                _3614 = _9133;
                _3615 = _9134;
                _3616 = _9135;
                _3617 = _9136;
                _3618 = _9137;
                _3619 = _9138;
            }
            else
            {
                _3614 = _3216;
                _3615 = _3213;
                _3616 = _3210;
                _3617 = _3192;
                _3618 = _3189;
                _3619 = _3186;
            }
            precise float _3620 = _737 + _1679;
            precise float _3621 = _738 + _1678;
            precise float _3622 = _739 + _1680;
            float4 _3655 = float4(asfloat(march_k[177]), asfloat(march_k[178]), asfloat(march_k[179]), asfloat(march_k[180]));
            float _3656 = asfloat(march_k[181]);
            float4 _3675 = float4(asfloat(march_k[182]), asfloat(march_k[183]), asfloat(march_k[184]), asfloat(march_k[185]));
            float _3676 = asfloat(march_k[186]);
            float4 _3696 = float4(asfloat(march_k[187]), asfloat(march_k[188]), asfloat(march_k[189]), asfloat(march_k[190]));
            float _3697 = asfloat(march_k[191]);
            precise float _3701 = _3656 * _3620;
            bool _3703 = _3620 == 0.0f;
            precise float _3706 = _3676 * _3620;
            precise float _3710 = _3697 * _3620;
            precise float _3720 = _3655.w + mad(_3655.z, _3622, mad(_3655.y, _3621, ((_3656 == 0.0f) || _3703) ? 0.0f : _3701));
            precise float _3721 = _3675.w + mad(_3675.z, _3622, mad(_3675.y, _3621, ((_3676 == 0.0f) || _3703) ? 0.0f : _3706));
            precise float _3722 = _3696.w + mad(_3696.z, _3622, mad(_3696.y, _3621, ((_3697 == 0.0f) || _3703) ? 0.0f : _3710));
            float _3723 = mad(_3720, 2.0f, -1.0f);
            float _3725 = mad(_3721, 2.0f, -1.0f);
            uint _3731 = 2147483647u & asuint(_3725);
            uint _3732 = 2147483647u & asuint(_3723);
            uint _3772;
            uint _3773;
            uint _3774;
            uint _3775;
            if ((abs(_3723) > 1.0f) || (abs(_3725) > 1.0f))
            {
                _3772 = 1065353216u;
                _3773 = 0u;
                _3774 = 0u;
                _3775 = 0u;
            }
            else
            {
                float4 _3747 = heap_tex2d(march_k[64]).SampleLevel(samp0, float2(_3720, _3721), 1.0f);
                precise float _3764 = (-0.89999997615814208984375f) + ((((_3732 | _3731) & 2147483647u) == 0u) ? asfloat(_3732 & _3731) : max(asfloat(_3732), asfloat(_3731)));
                precise float _3766 = 10.0f * _3764;
                _3772 = asuint(saturate((_3764 == 0.0f) ? 0.0f : _3766));
                _3773 = asuint(_3747.x);
                _3774 = asuint(_3747.y);
                _3775 = asuint(_3747.z);
            }
            precise float _3778 = (-0.0f) - asfloat(_3773);
            float _3779 = mad(asfloat(_3774), _3722, _3778);
            float _3784 = max_zero(_3779);
            uint _3788 = _3775 | asuint(_3784);
            float _3792 = ((_3788 & 2147483647u) == 0u) ? asfloat(_3788) : min(asfloat(_3775), _3784);
            precise float _3793 = (-1.44269502162933349609375f) * _3792;
            float3 _3819 = asfloat(uint3(_235, march_k[66], march_k[65]));
            float4 _3833 = asfloat(uint4(_235, _235, march_k[68], march_k[67]));
            precise float _3859 = exp2((_3792 == 0.0f) ? 0.0f : _3793) + _3819.y;
            float _3860 = saturate(_3859);
            float _3862 = saturate(mad(_1649, _3833.z, _3833.w));
            bool _3863 = asuint(asfloat(uint4(_235, _235, _235, march_k[69])).w) == 0u;
            precise float _3864 = _3819.z - _3860;
            float _3865 = asfloat(_3268);
            precise float _3866 = _3862 * _3865;
            bool _3868 = _3865 == 0.0f;
            float _3870 = ((_3862 == 0.0f) || _3868) ? 0.0f : _3866;
            uint _3871 = asuint(_3870);
            float _3873 = mad(_3864, asfloat(_3772), _3860);
            uint _6081;
            uint _6082;
            uint _6083;
            if (_3863)
            {
                _6081 = _3871;
                _6082 = _3871;
                _6083 = _3871;
            }
            else
            {
                uint _9112;
                uint _9117;
                uint _9122;
                if (_1467 > _1670)
                {
                    float _3942 = asfloat(march_k[192]);
                    precise float _3943 = _1333 * _3942;
                    float3 _3970 = asfloat(uint3(march_k[72], march_k[71], march_k[70]));
                    float _3971 = _3970.x;
                    float _3972 = _3970.y;
                    float _3973 = _3970.z;
                    float3 _3986 = asfloat(uint3(march_k[75], march_k[74], march_k[73]));
                    float3 _3998 = asfloat(uint3(_235, _235, march_k[76]));
                    float _3999 = _3998.z;
                    float3 _4012 = asfloat(uint3(march_k[79], march_k[78], march_k[77]));
                    float _4013 = _4012.x;
                    float _4014 = _4012.y;
                    float _4015 = _4012.z;
                    precise float _4016 = asfloat(uint2(_235, march_k[80])).y + (-2.0f);
                    float _4017 = asfloat(march_k[193]);
                    uint _4029 = asuint(asfloat(uint2(_235, march_k[81])).y);
                    float _4030 = asfloat(march_k[194]);
                    float _4031 = mad(_1341, _4030, mad(_1337, _4017, (_1405 || (_3942 == 0.0f)) ? 0.0f : _3943));
                    float3 _4045 = asfloat(uint3(march_k[84], march_k[83], march_k[82]));
                    float3 _4062 = asfloat(uint3(march_k[87], march_k[86], march_k[85]));
                    precise float _4066 = _4031 * _4031;
                    precise float _4072 = _3971 * _3620;
                    precise float _4076 = _3972 * _3620;
                    precise float _4080 = _3973 * _3620;
                    precise float _4084 = _3999 + _3999;
                    precise float _4087 = (-16.0f) + _1649;
                    precise float _4092 = (-0.0f) - mad(mad(_4066, -0.698131024837493896484375f, -0.872663974761962890625f), _4031, 1.57079637050628662109375f);
                    precise float _4093 = 0.3183098733425140380859375f * _4092;
                    precise float _4097 = ((_4092 == 0.0f) ? 0.0f : _4093) + 1.0f;
                    float _4098 = saturate(_4097);
                    precise float _4099 = 0.071428574621677398681640625f * _4087;
                    float _4104 = mad(_4014, _3622, mad(_3986.y, _3621, ((_3972 == 0.0f) || _3703) ? 0.0f : _4076));
                    float _4105 = mad(_4013, _3622, mad(_3986.x, _3621, ((_3971 == 0.0f) || _3703) ? 0.0f : _4072));
                    float _4106 = mad(_4015, _3622, mad(_3986.z, _3621, ((_3973 == 0.0f) || _3703) ? 0.0f : _4080));
                    precise float _4107 = (-0.0f) - _4098;
                    float _4110 = mad(_4062.y, _4104, _4045.y);
                    float _4112 = mad(_4062.x, _4105, _4045.x);
                    float _4114 = mad(_4062.z, _4106, _4045.z);
                    bool _4116 = _4029 != 0u;
                    precise float _4118 = 0.5f - _4084;
                    float _4120 = abs(_4112);
                    float _4121 = abs(_4110);
                    uint _4123 = asuint(_4120);
                    uint _4124 = asuint(_4121);
                    float _4130 = (((_4123 | _4124) & 2147483647u) == 0u) ? asfloat(_4123 & _4124) : max(_4120, _4121);
                    uint _4131 = asuint(_4130);
                    float _4133 = round(mad(mad(_4107, _4016, -1.0f), saturate((_4087 == 0.0f) ? 0.0f : _4099), mad(_4098, _4016, 2.0f)));
                    uint _4134 = asuint(_4133);
                    uint _4135 = asuint(_4118);
                    float _4142 = max(1.0f, _4133);
                    uint _4165;
                    if (_4029 == 0u)
                    {
                        _4165 = _4131;
                    }
                    else
                    {
                        precise float _4143 = (-0.5f) + _4114;
                        precise float _4145 = (-0.4000000059604644775390625f) + abs(_4143);
                        float _4151 = max_zero(_4145);
                        precise float _4152 = 5.000000476837158203125f * _4151;
                        float _4155 = (_4151 == 0.0f) ? 0.0f : _4152;
                        uint _4156 = asuint(_4155);
                        _4165 = asuint((((_4156 | _4131) & 2147483647u) == 0u) ? asfloat(_4156 & _4131) : max(_4155, _4130));
                    }
                    float3 _4190 = asfloat(uint3(march_k[84], march_k[83], march_k[82]));
                    float _4191 = _4190.x;
                    uint _4192 = asuint(_4191);
                    float _4193 = _4190.y;
                    float _4195 = _4190.z;
                    uint _4196 = asuint(_4195);
                    float _4197 = asfloat(_4135);
                    uint _4227;
                    if (_4197 > asfloat(_4165))
                    {
                        _4227 = (asuint(asfloat(march_k[88])) == 1065353216u) ? 9u : 8u;
                    }
                    else
                    {
                        _4227 = 8u;
                    }
                    float3 _4252 = asfloat(uint3(march_k[91], march_k[90], march_k[89]));
                    float3 _4268 = asfloat(uint3(march_k[94], march_k[93], march_k[92]));
                    float _4272 = mad(_4252.x, _4105, _4268.x);
                    float _4274 = mad(_4252.y, _4104, _4268.y);
                    float _4276 = mad(_4252.z, _4106, _4268.z);
                    float _4278 = abs(_4272);
                    float _4279 = abs(_4274);
                    uint _4281 = asuint(_4278);
                    uint _4282 = asuint(_4279);
                    float _4288 = (((_4281 | _4282) & 2147483647u) == 0u) ? asfloat(_4281 & _4282) : max(_4278, _4279);
                    uint _4289 = asuint(_4288);
                    uint _4310;
                    if (_4116)
                    {
                        precise float _4290 = (-0.5f) + _4276;
                        precise float _4292 = (-0.4000000059604644775390625f) + abs(_4290);
                        float _4297 = max_zero(_4292);
                        precise float _4298 = 5.000000476837158203125f * _4297;
                        float _4300 = (_4297 == 0.0f) ? 0.0f : _4298;
                        uint _4301 = asuint(_4300);
                        _4310 = asuint((((_4301 | _4289) & 2147483647u) == 0u) ? asfloat(_4301 & _4289) : max(_4300, _4288));
                    }
                    else
                    {
                        _4310 = _4289;
                    }
                    float3 _4335 = asfloat(uint3(march_k[97], march_k[96], march_k[95]));
                    float3 _4352 = asfloat(uint3(march_k[100], march_k[99], march_k[98]));
                    uint _4359 = (_4197 > asfloat(_4310)) ? (2u | _4227) : _4227;
                    float _4360 = mad(_4335.x, _4105, _4352.x);
                    float _4362 = mad(_4335.y, _4104, _4352.y);
                    uint _4363 = asuint(_4362);
                    float _4364 = mad(_4335.z, _4106, _4352.z);
                    uint _4365 = asuint(_4364);
                    float _4366 = abs(_4360);
                    float _4367 = abs(_4362);
                    uint _4369 = asuint(_4366);
                    uint _4370 = asuint(_4367);
                    float _4376 = (((_4369 | _4370) & 2147483647u) == 0u) ? asfloat(_4369 & _4370) : max(_4366, _4367);
                    uint _4377 = asuint(_4376);
                    uint _4398;
                    if (_4116)
                    {
                        precise float _4378 = (-0.5f) + _4364;
                        precise float _4380 = (-0.4000000059604644775390625f) + abs(_4378);
                        float _4385 = max_zero(_4380);
                        precise float _4386 = 5.000000476837158203125f * _4385;
                        float _4388 = (_4385 == 0.0f) ? 0.0f : _4386;
                        uint _4389 = asuint(_4388);
                        _4398 = asuint((((_4389 | _4377) & 2147483647u) == 0u) ? asfloat(_4389 & _4377) : max(_4388, _4376));
                    }
                    else
                    {
                        _4398 = _4377;
                    }
                    float3 _4423 = asfloat(uint3(march_k[103], march_k[102], march_k[101]));
                    float3 _4439 = asfloat(uint3(march_k[106], march_k[105], march_k[104]));
                    float _4447 = mad(_4423.y, _4104, _4439.y);
                    float _4449 = mad(_4423.x, _4105, _4439.x);
                    uint _4450 = asuint(_4449);
                    float _4451 = mad(_4423.z, _4106, _4439.z);
                    float _4453 = abs(_4449);
                    float _4454 = abs(_4447);
                    uint _4456 = asuint(_4453);
                    uint _4457 = asuint(_4454);
                    float _4463 = (((_4456 | _4457) & 2147483647u) == 0u) ? asfloat(_4456 & _4457) : max(_4453, _4454);
                    uint _4464 = asuint(_4463);
                    uint _4485;
                    if (_4116)
                    {
                        precise float _4465 = (-0.5f) + _4451;
                        precise float _4467 = (-0.4000000059604644775390625f) + abs(_4465);
                        float _4472 = max_zero(_4467);
                        precise float _4473 = 5.000000476837158203125f * _4472;
                        float _4475 = (_4472 == 0.0f) ? 0.0f : _4473;
                        uint _4476 = asuint(_4475);
                        _4485 = asuint((((_4476 | _4464) & 2147483647u) == 0u) ? asfloat(_4476 & _4464) : max(_4475, _4463));
                    }
                    else
                    {
                        _4485 = _4464;
                    }
                    uint _4486 = firstbitlow((_4197 > asfloat(_4398)) ? (4u | _4359) : _4359);
                    bool _4487 = 1u == _4486;
                    bool _4488 = 2u == _4486;
                    bool _4489 = 3u == _4486;
                    precise float _4494 = 0.5f + float(int(_4486));
                    uint _4500 = _4489 ? asuint(_4451) : (_4488 ? _4365 : (_4487 ? asuint(_4276) : asuint(_4114)));
                    precise float _4502 = _4494 + asfloat(_4489 ? asuint(_4447) : (_4488 ? _4363 : (_4487 ? asuint(_4274) : asuint(_4110))));
                    precise float _4504 = 0.5f + asfloat(_4489 ? _4450 : (_4488 ? asuint(_4360) : (_4487 ? asuint(_4272) : asuint(_4112))));
                    uint _4505 = asuint(_4504);
                    precise float _4506 = 0.25f * _4502;
                    float _4508 = (_4502 == 0.0f) ? 0.0f : _4506;
                    uint _4509 = asuint(_4508);
                    bool _4510 = 1.0f < _4142;
                    uint _5948;
                    uint _5949;
                    uint _5950;
                    uint _5951;
                    uint _5952;
                    uint _5953;
                    uint _5954;
                    uint _5955;
                    uint _5956;
                    uint _5957;
                    if (_4510)
                    {
                        float3 _4534 = asfloat(uint3(march_k[72], march_k[71], march_k[70]));
                        float _4535 = _4534.x;
                        float _4536 = _4534.y;
                        float _4537 = _4534.z;
                        float3 _4550 = asfloat(uint3(march_k[75], march_k[74], march_k[73]));
                        float _4551 = _4550.x;
                        float _4552 = _4550.y;
                        float _4553 = _4550.z;
                        precise float _4554 = _1668 + _1649;
                        precise float _4558 = 1.0f / _4142;
                        precise float _4561 = _737 + mad(_1649, _577, _915);
                        precise float _4563 = _738 + mad(_1649, _578, _919);
                        precise float _4564 = _737 + mad(_4554, _577, _915);
                        precise float _4565 = _738 + mad(_4554, _578, _919);
                        float3 _4578 = asfloat(uint3(march_k[87], march_k[86], march_k[85]));
                        precise float _4582 = _739 + mad(_1649, _579, _910);
                        precise float _4583 = _739 + mad(_4554, _579, _910);
                        precise float _4584 = _1262 * _4558;
                        bool _4586 = _4558 == 0.0f;
                        float _4588 = ((_1262 == 0.0f) || _4586) ? 0.0f : _4584;
                        precise float _4589 = _4535 * _4561;
                        bool _4590 = _4535 == 0.0f;
                        bool _4591 = _4561 == 0.0f;
                        precise float _4594 = _4536 * _4561;
                        bool _4595 = _4536 == 0.0f;
                        precise float _4598 = _4537 * _4561;
                        bool _4599 = _4537 == 0.0f;
                        precise float _4602 = _4535 * _4564;
                        bool _4603 = _4564 == 0.0f;
                        precise float _4606 = _4536 * _4564;
                        precise float _4609 = _4537 * _4564;
                        float _4618 = mad(_4013, _4582, mad(_4551, _4563, (_4590 || _4591) ? 0.0f : _4589));
                        float _4620 = mad(_4014, _4582, mad(_4552, _4563, (_4595 || _4591) ? 0.0f : _4594));
                        precise float _4622 = (-1.0f) + _1262;
                        float _4624 = mad(_4015, _4582, mad(_4553, _4563, (_4599 || _4591) ? 0.0f : _4598));
                        precise float _4625 = mad(_4013, _4583, mad(_4551, _4565, (_4590 || _4603) ? 0.0f : _4602)) - _4618;
                        uint _4626 = asuint(_4625);
                        precise float _4627 = mad(_4014, _4583, mad(_4552, _4565, (_4595 || _4603) ? 0.0f : _4606)) - _4620;
                        uint _4628 = asuint(_4627);
                        precise float _4629 = _4622 + _4142;
                        uint _4630 = asuint(_4629);
                        precise float _4631 = mad(_4015, _4583, mad(_4553, _4565, (_4599 || _4603) ? 0.0f : _4609)) - _4624;
                        float _4632 = mad(_4588, _4625, _4618);
                        float _4633 = mad(_4588, _4627, _4620);
                        uint _4634 = asuint(_4633);
                        precise float _4635 = _4629 * _4558;
                        float _4638 = ((_4629 == 0.0f) || _4586) ? 0.0f : _4635;
                        float _4639 = mad(_4588, _4631, _4624);
                        float _4640 = mad(_4578.x, _4632, _4191);
                        float _4642 = mad(_4578.y, _4633, _4193);
                        float _4644 = mad(_4638, _4625, _4618);
                        float _4645 = mad(_4638, _4627, _4620);
                        float _4646 = mad(_4638, _4631, _4624);
                        float _4647 = mad(_4578.z, _4639, _4195);
                        float _4649 = abs(_4640);
                        float _4650 = abs(_4642);
                        uint _4652 = asuint(_4649);
                        uint _4653 = asuint(_4650);
                        float _4659 = (((_4652 | _4653) & 2147483647u) == 0u) ? asfloat(_4652 & _4653) : max(_4649, _4650);
                        uint _4660 = asuint(_4659);
                        uint _4681;
                        if (_4116)
                        {
                            precise float _4661 = (-0.5f) + _4647;
                            precise float _4663 = (-0.4000000059604644775390625f) + abs(_4661);
                            float _4668 = max_zero(_4663);
                            precise float _4669 = 5.000000476837158203125f * _4668;
                            float _4671 = (_4668 == 0.0f) ? 0.0f : _4669;
                            uint _4672 = asuint(_4671);
                            _4681 = asuint((((_4672 | _4660) & 2147483647u) == 0u) ? asfloat(_4672 & _4660) : max(_4671, _4659));
                        }
                        else
                        {
                            _4681 = _4660;
                        }
                        uint _4710;
                        if (_4197 > asfloat(_4681))
                        {
                            _4710 = (asuint(asfloat(march_k[88])) == 1065353216u) ? 9u : 8u;
                        }
                        else
                        {
                            _4710 = 8u;
                        }
                        float3 _4735 = asfloat(uint3(march_k[91], march_k[90], march_k[89]));
                        float3 _4751 = asfloat(uint3(march_k[94], march_k[93], march_k[92]));
                        float _4755 = mad(_4735.x, _4632, _4751.x);
                        float _4757 = mad(_4735.y, _4633, _4751.y);
                        float _4759 = mad(_4735.z, _4639, _4751.z);
                        float _4761 = abs(_4755);
                        float _4762 = abs(_4757);
                        uint _4764 = asuint(_4761);
                        uint _4765 = asuint(_4762);
                        float _4771 = (((_4764 | _4765) & 2147483647u) == 0u) ? asfloat(_4764 & _4765) : max(_4761, _4762);
                        uint _4772 = asuint(_4771);
                        uint _4793;
                        if (_4116)
                        {
                            precise float _4773 = (-0.5f) + _4759;
                            precise float _4775 = (-0.4000000059604644775390625f) + abs(_4773);
                            float _4780 = max_zero(_4775);
                            precise float _4781 = 5.000000476837158203125f * _4780;
                            float _4783 = (_4780 == 0.0f) ? 0.0f : _4781;
                            uint _4784 = asuint(_4783);
                            _4793 = asuint((((_4784 | _4772) & 2147483647u) == 0u) ? asfloat(_4784 & _4772) : max(_4783, _4771));
                        }
                        else
                        {
                            _4793 = _4772;
                        }
                        float3 _4818 = asfloat(uint3(march_k[97], march_k[96], march_k[95]));
                        float3 _4834 = asfloat(uint3(march_k[100], march_k[99], march_k[98]));
                        uint _4841 = (_4197 > asfloat(_4793)) ? (2u | _4710) : _4710;
                        float _4842 = mad(_4818.x, _4632, _4834.x);
                        float _4844 = mad(_4818.y, _4633, _4834.y);
                        float _4846 = mad(_4818.z, _4639, _4834.z);
                        float _4848 = abs(_4842);
                        float _4849 = abs(_4844);
                        uint _4851 = asuint(_4848);
                        uint _4852 = asuint(_4849);
                        float _4858 = (((_4851 | _4852) & 2147483647u) == 0u) ? asfloat(_4851 & _4852) : max(_4848, _4849);
                        uint _4859 = asuint(_4858);
                        uint _4880;
                        if (_4116)
                        {
                            precise float _4860 = (-0.5f) + _4846;
                            precise float _4862 = (-0.4000000059604644775390625f) + abs(_4860);
                            float _4867 = max_zero(_4862);
                            precise float _4868 = 5.000000476837158203125f * _4867;
                            float _4870 = (_4867 == 0.0f) ? 0.0f : _4868;
                            uint _4871 = asuint(_4870);
                            _4880 = asuint((((_4871 | _4859) & 2147483647u) == 0u) ? asfloat(_4871 & _4859) : max(_4870, _4858));
                        }
                        else
                        {
                            _4880 = _4859;
                        }
                        float3 _4905 = asfloat(uint3(march_k[103], march_k[102], march_k[101]));
                        float3 _4921 = asfloat(uint3(march_k[106], march_k[105], march_k[104]));
                        float _4929 = mad(_4905.x, _4632, _4921.x);
                        float _4931 = mad(_4905.y, _4633, _4921.y);
                        float _4933 = mad(_4905.z, _4639, _4921.z);
                        float _4935 = abs(_4929);
                        float _4936 = abs(_4931);
                        uint _4938 = asuint(_4935);
                        uint _4939 = asuint(_4936);
                        float _4945 = (((_4938 | _4939) & 2147483647u) == 0u) ? asfloat(_4938 & _4939) : max(_4935, _4936);
                        uint _4946 = asuint(_4945);
                        uint _4967;
                        if (_4116)
                        {
                            precise float _4947 = (-0.5f) + _4933;
                            precise float _4949 = (-0.4000000059604644775390625f) + abs(_4947);
                            float _4954 = max_zero(_4949);
                            precise float _4955 = 5.000000476837158203125f * _4954;
                            float _4957 = (_4954 == 0.0f) ? 0.0f : _4955;
                            uint _4958 = asuint(_4957);
                            _4967 = asuint((((_4958 | _4946) & 2147483647u) == 0u) ? asfloat(_4958 & _4946) : max(_4957, _4945));
                        }
                        else
                        {
                            _4967 = _4946;
                        }
                        uint _4968 = firstbitlow((_4197 > asfloat(_4880)) ? (4u | _4841) : _4841);
                        float3 _4993 = asfloat(uint3(march_k[87], march_k[86], march_k[85]));
                        bool _4997 = 1u == _4968;
                        bool _4998 = 2u == _4968;
                        bool _4999 = 3u == _4968;
                        precise float _5006 = 0.5f + float(int(_4968));
                        float _5010 = mad(_4993.x, _4644, _4191);
                        float _5012 = mad(_4993.y, _4645, _4193);
                        precise float _5016 = _5006 + asfloat(_4999 ? asuint(_4931) : (_4998 ? asuint(_4844) : (_4997 ? asuint(_4757) : asuint(_4642))));
                        float _5017 = mad(_4993.z, _4646, _4195);
                        precise float _5020 = 0.5f + asfloat(_4999 ? asuint(_4929) : (_4998 ? asuint(_4842) : (_4997 ? asuint(_4755) : asuint(_4640))));
                        float _5021 = abs(_5010);
                        float _5022 = abs(_5012);
                        uint _5024 = asuint(_5021);
                        uint _5025 = asuint(_5022);
                        float _5031 = (((_5024 | _5025) & 2147483647u) == 0u) ? asfloat(_5024 & _5025) : max(_5021, _5022);
                        uint _5032 = asuint(_5031);
                        precise float _5033 = 0.25f * _5016;
                        float _5035 = (_5016 == 0.0f) ? 0.0f : _5033;
                        uint _5056;
                        if (_4116)
                        {
                            precise float _5036 = (-0.5f) + _5017;
                            precise float _5038 = (-0.4000000059604644775390625f) + abs(_5036);
                            float _5043 = max_zero(_5038);
                            precise float _5044 = 5.000000476837158203125f * _5043;
                            float _5046 = (_5043 == 0.0f) ? 0.0f : _5044;
                            uint _5047 = asuint(_5046);
                            _5056 = asuint((((_5047 | _5032) & 2147483647u) == 0u) ? asfloat(_5047 & _5032) : max(_5046, _5031));
                        }
                        else
                        {
                            _5056 = _5032;
                        }
                        uint _5085;
                        if (_4197 > asfloat(_5056))
                        {
                            _5085 = (asuint(asfloat(march_k[88])) == 1065353216u) ? 9u : 8u;
                        }
                        else
                        {
                            _5085 = 8u;
                        }
                        float3 _5110 = asfloat(uint3(march_k[91], march_k[90], march_k[89]));
                        float3 _5126 = asfloat(uint3(march_k[94], march_k[93], march_k[92]));
                        float _5130 = mad(_5110.x, _4644, _5126.x);
                        float _5132 = mad(_5110.y, _4645, _5126.y);
                        float _5134 = mad(_5110.z, _4646, _5126.z);
                        float _5136 = abs(_5130);
                        float _5137 = abs(_5132);
                        uint _5139 = asuint(_5136);
                        uint _5140 = asuint(_5137);
                        float _5146 = (((_5139 | _5140) & 2147483647u) == 0u) ? asfloat(_5139 & _5140) : max(_5136, _5137);
                        uint _5147 = asuint(_5146);
                        uint _5168;
                        if (_4116)
                        {
                            precise float _5148 = (-0.5f) + _5134;
                            precise float _5150 = (-0.4000000059604644775390625f) + abs(_5148);
                            float _5155 = max_zero(_5150);
                            precise float _5156 = 5.000000476837158203125f * _5155;
                            float _5158 = (_5155 == 0.0f) ? 0.0f : _5156;
                            uint _5159 = asuint(_5158);
                            _5168 = asuint((((_5159 | _5147) & 2147483647u) == 0u) ? asfloat(_5159 & _5147) : max(_5158, _5146));
                        }
                        else
                        {
                            _5168 = _5147;
                        }
                        float3 _5193 = asfloat(uint3(march_k[97], march_k[96], march_k[95]));
                        float3 _5209 = asfloat(uint3(march_k[100], march_k[99], march_k[98]));
                        uint _5216 = (_4197 > asfloat(_5168)) ? (2u | _5085) : _5085;
                        float _5217 = mad(_5193.x, _4644, _5209.x);
                        float _5219 = mad(_5193.y, _4645, _5209.y);
                        float _5221 = mad(_5193.z, _4646, _5209.z);
                        float _5223 = abs(_5217);
                        float _5224 = abs(_5219);
                        uint _5226 = asuint(_5223);
                        uint _5227 = asuint(_5224);
                        float _5233 = (((_5226 | _5227) & 2147483647u) == 0u) ? asfloat(_5226 & _5227) : max(_5223, _5224);
                        uint _5234 = asuint(_5233);
                        uint _5255;
                        if (_4116)
                        {
                            precise float _5235 = (-0.5f) + _5221;
                            precise float _5237 = (-0.4000000059604644775390625f) + abs(_5235);
                            float _5242 = max_zero(_5237);
                            precise float _5243 = 5.000000476837158203125f * _5242;
                            float _5245 = (_5242 == 0.0f) ? 0.0f : _5243;
                            uint _5246 = asuint(_5245);
                            _5255 = asuint((((_5246 | _5234) & 2147483647u) == 0u) ? asfloat(_5246 & _5234) : max(_5245, _5233));
                        }
                        else
                        {
                            _5255 = _5234;
                        }
                        float3 _5283 = asfloat(uint3(march_k[103], march_k[102], march_k[101]));
                        float3 _5299 = asfloat(uint3(march_k[106], march_k[105], march_k[104]));
                        float _5303 = asfloat(_4999 ? asuint(_4933) : (_4998 ? asuint(_4846) : (_4997 ? asuint(_4759) : asuint(_4647))));
                        bool _5304 = 1.0f < _5303;
                        bool _5306 = 0.0f > _5303;
                        uint _5307 = firstbitlow((_4197 > asfloat(_5255)) ? (4u | _5216) : _5216);
                        bool _5308 = 1u == _5307;
                        bool _5309 = 2u == _5307;
                        bool _5310 = 3u == _5307;
                        precise float _5320 = 0.5f + float(int(_5307));
                        precise float _5328 = _5320 + asfloat(_5310 ? asuint(mad(_5283.y, _4645, _5299.y)) : (_5309 ? asuint(_5219) : (_5308 ? asuint(_5132) : asuint(_5012))));
                        uint _5329 = _5310 ? asuint(mad(_5283.z, _4646, _5299.z)) : (_5309 ? asuint(_5221) : (_5308 ? asuint(_5134) : asuint(_5017)));
                        precise float _5331 = 0.5f + asfloat(_5310 ? asuint(mad(_5283.x, _4644, _5299.x)) : (_5309 ? asuint(_5217) : (_5308 ? asuint(_5130) : asuint(_5010))));
                        precise float _5332 = 0.25f * _5328;
                        float _5334 = (_5328 == 0.0f) ? 0.0f : _5332;
                        bool _5336 = _5304 ? false : (!_5306);
                        uint _9123;
                        uint _9124;
                        uint _9125;
                        uint _9126;
                        uint _9127;
                        uint _9128;
                        uint _9129;
                        uint _9130;
                        uint _9131;
                        uint _9132;
                        if (4294967295u == (_5336 ? ((_5304 ? false : (_5306 ? false : (abs(asfloat(_5336 ? (_4999 ? _4967 : (_5336 ? (_4998 ? _4880 : (_5336 ? (_4997 ? _4793 : _4681) : _4681)) : _4681)) : _4681)) <= 0.5f))) ? 4294967295u : 0u) : 0u))
                        {
                            uint _5393;
                            uint _5394;
                            uint _5395;
                            if (heap_tex2d(march_k[107]).SampleLevel(samp5, float2(_4504, _4508), 0.0f).x < asfloat(_4500))
                            {
                                float4 _5385 = heap_tex2d(march_k[108]).SampleLevel(samp0, float2(_4504, _4508), 0.0f);
                                _5393 = asuint(_5385.x);
                                _5394 = asuint(_5385.y);
                                _5395 = asuint(_5385.z);
                            }
                            else
                            {
                                _5393 = 1065353216u;
                                _5394 = 1065353216u;
                                _5395 = 1065353216u;
                            }
                            precise float _5408 = (-1.0f) + _4142;
                            bool _5410 = 1.0f < _5408;
                            uint _5419 = asuint(heap_tex2d(march_k[109]).SampleCmpLevelZero(samp6, float2(_5020, _5035), _5303).xxxx.x);
                            bool _5420 = _4968 == _5307;
                            uint _5488;
                            uint _5489;
                            uint _5490;
                            uint _5491;
                            uint _5492;
                            uint _5493;
                            if (_5420)
                            {
                                uint _5466;
                                uint _5467;
                                uint _5468;
                                uint _5469;
                                uint _5470;
                                if (_5410)
                                {
                                    bool _9040;
                                    uint _5421 = 0u;
                                    uint _5423 = 1065353216u;
                                    uint _5425 = _5419;
                                    uint _5424;
                                    uint _5426;
                                    uint _5440;
                                    uint _5452;
                                    uint _5454;
                                    bool _5463;
                                    for (;;)
                                    {
                                        precise float _5427 = 1.0f / _5408;
                                        precise float _5436 = _5328 - _5016;
                                        precise float _5437 = _5331 - _5020;
                                        precise float _5439 = asfloat(_5329) - _5303;
                                        _5440 = asuint(_5439);
                                        precise float _5441 = 0.25f * _5436;
                                        float _5444 = asfloat(_5423);
                                        precise float _5445 = _5444 * _5427;
                                        float _5449 = ((_5444 == 0.0f) || (_5427 == 0.0f)) ? 0.0f : _5445;
                                        precise float _5450 = 1.0f + _5444;
                                        _5424 = asuint(_5450);
                                        float _5451 = mad(_5449, _5437, _5020);
                                        _5452 = asuint(_5451);
                                        float _5453 = mad((_5436 == 0.0f) ? 0.0f : _5441, _5449, _5035);
                                        _5454 = asuint(_5453);
                                        precise float _5462 = heap_tex2d(march_k[109]).SampleCmpLevelZero(samp6, float2(_5451, _5453), mad(_5449, _5439, _5303)).xxxx.x + asfloat(_5425);
                                        _5426 = asuint(_5462);
                                        _5463 = _5450 >= _5408;
                                        if (_5463)
                                        {
                                            _9040 = false;
                                            break;
                                        }
                                        else
                                        {
                                            uint _5422 = _5421 + 1u;
                                            if (_5422 < 4096u)
                                            {
                                                _5421 = _5422;
                                                _5423 = _5424;
                                                _5425 = _5426;
                                                continue;
                                            }
                                            else
                                            {
                                                _9040 = true;
                                                break;
                                            }
                                        }
                                    }
                                    if (_9040)
                                    {
                                        _9038 = false;
                                        _9050 = _235;
                                        _9052 = _235;
                                        _9054 = _235;
                                        _9056 = _235;
                                        _9058 = _235;
                                        _9060 = _235;
                                        _9062 = _235;
                                        _9064 = _235;
                                        _9066 = _235;
                                        _9068 = _235;
                                        _9070 = _235;
                                        _9072 = _235;
                                        _9074 = _235;
                                        _9076 = _235;
                                        _9078 = _235;
                                        _9080 = _235;
                                        _9082 = _235;
                                        _9084 = _235;
                                        _9086 = _235;
                                        break;
                                    }
                                    _5466 = _5454;
                                    _5467 = _5452;
                                    _5468 = _5440;
                                    _5469 = _5424;
                                    _5470 = _5426;
                                }
                                else
                                {
                                    _5466 = _4196;
                                    _5467 = _4192;
                                    _5468 = _4626;
                                    _5469 = _4628;
                                    _5470 = _5419;
                                }
                                precise float _5486 = heap_tex2d(march_k[109]).SampleCmpLevelZero(samp6, float2(_5331, _5334), asfloat(_5329)).xxxx.x + asfloat(_5470);
                                _5488 = asuint(_5486);
                                _5489 = _5466;
                                _5490 = _5467;
                                _5491 = _5468;
                                _5492 = _5469;
                                _5493 = _5470;
                            }
                            else
                            {
                                _5488 = asuint(_4193);
                                _5489 = _4196;
                                _5490 = _4192;
                                _5491 = _4626;
                                _5492 = _4628;
                                _5493 = _5419;
                            }
                            uint _5914;
                            uint _5915;
                            uint _5916;
                            if (_5420)
                            {
                                _5914 = _5488;
                                _5915 = _5493;
                                _5916 = _4500;
                            }
                            else
                            {
                                uint _5895;
                                uint _5896;
                                if (_5410)
                                {
                                    uint _5497;
                                    uint _5499;
                                    uint _5890;
                                    bool _9042;
                                    uint _5494 = 0u;
                                    uint _5496 = _5493;
                                    uint _5498 = 1065353216u;
                                    float _5534;
                                    float _5555;
                                    float _5556;
                                    float _5557;
                                    uint _5560;
                                    uint _5563;
                                    float _5565;
                                    uint _5566;
                                    float _5577;
                                    uint _5578;
                                    for (;;)
                                    {
                                        precise float _5500 = _4629 - _1262;
                                        float3 _5525 = asfloat(uint3(march_k[87], march_k[86], march_k[85]));
                                        precise float _5529 = 1.0f / _5408;
                                        precise float _5530 = _5500 * _4558;
                                        float _5533 = ((_5500 == 0.0f) || _4586) ? 0.0f : _5530;
                                        _5534 = asfloat(_5498);
                                        precise float _5535 = _5534 * _5529;
                                        float _5539 = ((_5534 == 0.0f) || (_5529 == 0.0f)) ? 0.0f : _5535;
                                        float _5540 = asfloat(_5491);
                                        precise float _5541 = _5540 * _5533;
                                        bool _5543 = _5533 == 0.0f;
                                        float _5546 = asfloat(_5492);
                                        precise float _5547 = _5546 * _5533;
                                        precise float _5551 = _4631 * _5533;
                                        _5555 = mad(_5539, ((_5540 == 0.0f) || _5543) ? 0.0f : _5541, _4632);
                                        _5556 = mad(_5539, ((_5546 == 0.0f) || _5543) ? 0.0f : _5547, _4633);
                                        _5557 = mad(_5539, ((_4631 == 0.0f) || _5543) ? 0.0f : _5551, _4639);
                                        float _5559 = mad(_5525.x, _5555, asfloat(_5490));
                                        _5560 = asuint(_5559);
                                        float _5562 = mad(_5525.y, _5556, asfloat(_5488));
                                        _5563 = asuint(_5562);
                                        _5565 = mad(_5525.z, _5557, asfloat(_5489));
                                        _5566 = asuint(_5565);
                                        float _5567 = abs(_5559);
                                        float _5568 = abs(_5562);
                                        uint _5570 = asuint(_5567);
                                        uint _5571 = asuint(_5568);
                                        _5577 = (((_5570 | _5571) & 2147483647u) == 0u) ? asfloat(_5570 & _5571) : max(_5567, _5568);
                                        _5578 = asuint(_5577);
                                        uint _5599;
                                        if (_4116)
                                        {
                                            precise float _5579 = (-0.5f) + _5565;
                                            precise float _5581 = (-0.4000000059604644775390625f) + abs(_5579);
                                            float _5586 = max_zero(_5581);
                                            precise float _5587 = 5.000000476837158203125f * _5586;
                                            float _5589 = (_5586 == 0.0f) ? 0.0f : _5587;
                                            uint _5590 = asuint(_5589);
                                            _5599 = asuint((((_5590 | _5578) & 2147483647u) == 0u) ? asfloat(_5590 & _5578) : max(_5589, _5577));
                                        }
                                        else
                                        {
                                            _5599 = _5578;
                                        }
                                        uint _5628;
                                        if (_4197 > asfloat(_5599))
                                        {
                                            _5628 = (asuint(asfloat(march_k[88])) == 1065353216u) ? 9u : 8u;
                                        }
                                        else
                                        {
                                            _5628 = 8u;
                                        }
                                        float3 _5653 = asfloat(uint3(march_k[91], march_k[90], march_k[89]));
                                        float3 _5669 = asfloat(uint3(march_k[94], march_k[93], march_k[92]));
                                        float _5673 = mad(_5653.x, _5555, _5669.x);
                                        float _5675 = mad(_5653.y, _5556, _5669.y);
                                        float _5677 = mad(_5653.z, _5557, _5669.z);
                                        float _5679 = abs(_5673);
                                        float _5680 = abs(_5675);
                                        uint _5682 = asuint(_5679);
                                        uint _5683 = asuint(_5680);
                                        float _5689 = (((_5682 | _5683) & 2147483647u) == 0u) ? asfloat(_5682 & _5683) : max(_5679, _5680);
                                        uint _5690 = asuint(_5689);
                                        uint _5711;
                                        if (_4116)
                                        {
                                            precise float _5691 = (-0.5f) + _5677;
                                            precise float _5693 = (-0.4000000059604644775390625f) + abs(_5691);
                                            float _5698 = max_zero(_5693);
                                            precise float _5699 = 5.000000476837158203125f * _5698;
                                            float _5701 = (_5698 == 0.0f) ? 0.0f : _5699;
                                            uint _5702 = asuint(_5701);
                                            _5711 = asuint((((_5702 | _5690) & 2147483647u) == 0u) ? asfloat(_5702 & _5690) : max(_5701, _5689));
                                        }
                                        else
                                        {
                                            _5711 = _5690;
                                        }
                                        float3 _5736 = asfloat(uint3(march_k[97], march_k[96], march_k[95]));
                                        float3 _5752 = asfloat(uint3(march_k[100], march_k[99], march_k[98]));
                                        uint _5759 = (_4197 > asfloat(_5711)) ? (2u | _5628) : _5628;
                                        float _5760 = mad(_5736.x, _5555, _5752.x);
                                        float _5762 = mad(_5736.y, _5556, _5752.y);
                                        float _5764 = mad(_5736.z, _5557, _5752.z);
                                        float _5766 = abs(_5760);
                                        float _5767 = abs(_5762);
                                        uint _5769 = asuint(_5766);
                                        uint _5770 = asuint(_5767);
                                        float _5776 = (((_5769 | _5770) & 2147483647u) == 0u) ? asfloat(_5769 & _5770) : max(_5766, _5767);
                                        uint _5777 = asuint(_5776);
                                        uint _5798;
                                        if (_4116)
                                        {
                                            precise float _5778 = (-0.5f) + _5764;
                                            precise float _5780 = (-0.4000000059604644775390625f) + abs(_5778);
                                            float _5785 = max_zero(_5780);
                                            precise float _5786 = 5.000000476837158203125f * _5785;
                                            float _5788 = (_5785 == 0.0f) ? 0.0f : _5786;
                                            uint _5789 = asuint(_5788);
                                            _5798 = asuint((((_5789 | _5777) & 2147483647u) == 0u) ? asfloat(_5789 & _5777) : max(_5788, _5776));
                                        }
                                        else
                                        {
                                            _5798 = _5777;
                                        }
                                        float3 _5826 = asfloat(uint3(march_k[103], march_k[102], march_k[101]));
                                        float3 _5842 = asfloat(uint3(march_k[106], march_k[105], march_k[104]));
                                        precise float _5855 = 1.0f + _5534;
                                        _5499 = asuint(_5855);
                                        uint _5856 = firstbitlow((_4197 > asfloat(_5798)) ? (4u | _5759) : _5759);
                                        bool _5857 = 1u == _5856;
                                        bool _5858 = 2u == _5856;
                                        bool _5859 = 3u == _5856;
                                        precise float _5870 = 0.5f + float(int(_5856));
                                        precise float _5877 = _5870 + asfloat(_5859 ? asuint(mad(_5826.y, _5556, _5842.y)) : (_5858 ? asuint(_5762) : (_5857 ? asuint(_5675) : _5563)));
                                        precise float _5880 = 0.5f + asfloat(_5859 ? asuint(mad(_5826.x, _5555, _5842.x)) : (_5858 ? asuint(_5760) : (_5857 ? asuint(_5673) : _5560)));
                                        precise float _5881 = 0.25f * _5877;
                                        float4 _5888 = heap_tex2d(march_k[109]).SampleCmpLevelZero(samp6, float2(_5880, (_5877 == 0.0f) ? 0.0f : _5881), asfloat(_5859 ? asuint(mad(_5826.z, _5557, _5842.z)) : (_5858 ? asuint(_5764) : (_5857 ? asuint(_5677) : _5566)))).xxxx;
                                        float _5889 = _5888.x;
                                        _5890 = asuint(_5889);
                                        precise float _5892 = _5889 + asfloat(_5496);
                                        _5497 = asuint(_5892);
                                        if (_5855 >= _5408)
                                        {
                                            _9042 = false;
                                            break;
                                        }
                                        else
                                        {
                                            uint _5495 = _5494 + 1u;
                                            if (_5495 < 4096u)
                                            {
                                                _5494 = _5495;
                                                _5496 = _5497;
                                                _5498 = _5499;
                                                continue;
                                            }
                                            else
                                            {
                                                _9042 = true;
                                                break;
                                            }
                                        }
                                    }
                                    if (_9042)
                                    {
                                        _9038 = false;
                                        _9050 = _235;
                                        _9052 = _235;
                                        _9054 = _235;
                                        _9056 = _235;
                                        _9058 = _235;
                                        _9060 = _235;
                                        _9062 = _235;
                                        _9064 = _235;
                                        _9066 = _235;
                                        _9068 = _235;
                                        _9070 = _235;
                                        _9072 = _235;
                                        _9074 = _235;
                                        _9076 = _235;
                                        _9078 = _235;
                                        _9080 = _235;
                                        _9082 = _235;
                                        _9084 = _235;
                                        _9086 = _235;
                                        break;
                                    }
                                    _5895 = _5497;
                                    _5896 = _5890;
                                }
                                else
                                {
                                    _5895 = _5493;
                                    _5896 = _4500;
                                }
                                precise float _5912 = heap_tex2d(march_k[109]).SampleCmpLevelZero(samp6, float2(_5331, _5334), asfloat(_5329)).xxxx.x + asfloat(_5895);
                                _5914 = asuint(_5912);
                                _5915 = _5895;
                                _5916 = _5896;
                            }
                            float _5917 = asfloat(_5914);
                            precise float _5918 = _5917 * _4558;
                            float _5921 = ((_5917 == 0.0f) || _4586) ? 0.0f : _5918;
                            float _5922 = asfloat(_5393);
                            precise float _5923 = _5921 * _5922;
                            bool _5924 = _5921 == 0.0f;
                            float _5929 = asfloat(_5394);
                            precise float _5930 = _5921 * _5929;
                            float _5935 = asfloat(_5395);
                            precise float _5936 = _5921 * _5935;
                            _9123 = _5491;
                            _9124 = _4630;
                            _9125 = _4634;
                            _9126 = _5915;
                            _9127 = asuint(_5408);
                            _9128 = _5916;
                            _9129 = _5329;
                            _9130 = asuint((_5924 || (_5922 == 0.0f)) ? 0.0f : _5923);
                            _9131 = asuint((_5924 || (_5929 == 0.0f)) ? 0.0f : _5930);
                            _9132 = asuint((_5924 || (_5935 == 0.0f)) ? 0.0f : _5936);
                        }
                        else
                        {
                            _9123 = _4626;
                            _9124 = _4630;
                            _9125 = _4634;
                            _9126 = _4505;
                            _9127 = _4509;
                            _9128 = _4500;
                            _9129 = _5329;
                            _9130 = _3268;
                            _9131 = _3268;
                            _9132 = _3268;
                        }
                        _5948 = _9123;
                        _5949 = _9124;
                        _5950 = _9125;
                        _5951 = _9126;
                        _5952 = _9127;
                        _5953 = _9128;
                        _5954 = _9129;
                        _5955 = _9130;
                        _5956 = _9131;
                        _5957 = _9132;
                    }
                    else
                    {
                        _5948 = _4165;
                        _5949 = _4310;
                        _5950 = _4485;
                        _5951 = _4505;
                        _5952 = _4509;
                        _5953 = _4500;
                        _5954 = _4398;
                        _5955 = _4365;
                        _5956 = _4363;
                        _5957 = _4450;
                    }
                    uint _9111;
                    uint _9116;
                    uint _9121;
                    if (_4510)
                    {
                        _9111 = _5955;
                        _9116 = _5956;
                        _9121 = _5957;
                    }
                    else
                    {
                        float _5958 = asfloat(_5953);
                        bool _5959 = 0.0f > _5958;
                        bool _5960 = 1.0f < _5958;
                        bool _5962 = _5959 ? false : (!_5960);
                        uint _9110;
                        uint _9115;
                        uint _9120;
                        if (4294967295u == (_5962 ? ((_5959 ? false : (_5960 ? false : (abs(asfloat(_5962 ? (_4489 ? _5950 : (_5962 ? (_4488 ? _5954 : (_5962 ? (_4487 ? _5949 : _5948) : 0u)) : 0u)) : 0u)) <= 0.5f))) ? 4294967295u : 0u) : 0u))
                        {
                            float _5991 = asfloat(_5951);
                            float _5992 = asfloat(_5952);
                            float4 _5994 = heap_tex2d(march_k[110]).SampleLevel(samp5, float2(_5991, _5992), 0.0f);
                            uint _9109;
                            uint _9114;
                            uint _9119;
                            if (_5958 <= _5994.y)
                            {
                                uint _6037;
                                uint _6038;
                                uint _6039;
                                if (heap_tex2d(march_k[107]).SampleLevel(samp5, float2(_5991, _5992), 0.0f).x < _5958)
                                {
                                    float4 _6029 = heap_tex2d(march_k[108]).SampleLevel(samp0, float2(_5991, _5992), 0.0f);
                                    _6037 = asuint(_6029.x);
                                    _6038 = asuint(_6029.y);
                                    _6039 = asuint(_6029.z);
                                }
                                else
                                {
                                    _6037 = 1065353216u;
                                    _6038 = 1065353216u;
                                    _6039 = 1065353216u;
                                }
                                uint _9108;
                                uint _9113;
                                uint _9118;
                                if (_5958 >= _5994.x)
                                {
                                    float4 _6057 = heap_tex2d(march_k[111]).SampleCmpLevelZero(samp6, float2(_5991, _5992), _5958).xxxx;
                                    float _6058 = _6057.x;
                                    float _6059 = asfloat(_6037);
                                    precise float _6060 = _6058 * _6059;
                                    bool _6061 = _6058 == 0.0f;
                                    float _6066 = asfloat(_6038);
                                    precise float _6067 = _6058 * _6066;
                                    float _6072 = asfloat(_6039);
                                    precise float _6073 = _6058 * _6072;
                                    _9108 = asuint((_6061 || (_6059 == 0.0f)) ? 0.0f : _6060);
                                    _9113 = asuint((_6061 || (_6066 == 0.0f)) ? 0.0f : _6067);
                                    _9118 = asuint((_6061 || (_6072 == 0.0f)) ? 0.0f : _6073);
                                }
                                else
                                {
                                    _9108 = _6037;
                                    _9113 = _6038;
                                    _9118 = _6039;
                                }
                                _9109 = _9108;
                                _9114 = _9113;
                                _9119 = _9118;
                            }
                            else
                            {
                                _9109 = 0u;
                                _9114 = 0u;
                                _9119 = 0u;
                            }
                            _9110 = _9109;
                            _9115 = _9114;
                            _9120 = _9119;
                        }
                        else
                        {
                            _9110 = _3268;
                            _9115 = _3268;
                            _9120 = _3268;
                        }
                        _9111 = _9110;
                        _9116 = _9115;
                        _9121 = _9120;
                    }
                    _9112 = _9111;
                    _9117 = _9116;
                    _9122 = _9121;
                }
                else
                {
                    _9112 = _3268;
                    _9117 = _3268;
                    _9122 = _3268;
                }
                _6081 = _9112;
                _6082 = _9117;
                _6083 = _9122;
            }
            precise float _6119 = asfloat(_6081) - _3870;
            precise float _6121 = asfloat(_6082) - _3870;
            precise float _6123 = asfloat(_6083) - _3870;
            float _6131 = asfloat(march_k[195]);
            float _6148 = asfloat(march_k[196]);
            float _6175 = asfloat(march_k[197]);
            float _6221 = mad(_6175, _3620, asfloat(march_k[112]));
            float _6222 = mad(_6175, _3621, asfloat(march_k[113]));
            float _6223 = log2(mad(asfloat(march_k[114]), _1670, 1.0f));
            float4 _6226 = heap_tex2darr(march_k[115]).SampleLevel(samp0, float3(_6221, _6222, 0.0f), 0.0f);
            float4 _6232 = heap_tex2darr(march_k[116]).SampleLevel(samp0, float3(_6221, _6222, 0.0f), 0.0f);
            float _6234 = _6232.x;
            float _6235 = _6232.y;
            float _6236 = _6232.z;
            precise float _6237 = 0.00012500000593718141317367553710938f * _1680;
            bool _6239 = _1680 == 0.0f;
            float _6254 = log2(_6239 ? 0.0f : _6237);
            precise float _6255 = _6131 * _6223;
            float _6259 = ((_6131 == 0.0f) || (_6223 == 0.0f)) ? 0.0f : _6255;
            float _6260 = mad(_1468, _6123, _3870);
            precise float _6261 = 0.25f * _6254;
            float4 _6267 = heap_tex1d(march_k[117]).SampleLevel(samp0, exp2((_6254 == 0.0f) ? 0.0f : _6261), 0.0f);
            float _6268 = _6267.x;
            float _6269 = _6267.y;
            float _6270 = _6267.z;
            float4 _6290 = asfloat(uint4(_235, _235, _235, march_k[118]));
            float _6291 = _6290.w;
            precise float _6292 = _6226.y - _6235;
            precise float _6293 = _6226.x - _6234;
            precise float _6294 = 0.886227548122406005859375f * _6235;
            float _6297 = (_6235 == 0.0f) ? 0.0f : _6294;
            precise float _6298 = _6226.z - _6236;
            precise float _6299 = _6291 * _1680;
            float _6303 = saturate(((_6291 == 0.0f) || _6239) ? 0.0f : _6299);
            precise float _6304 = 0.886227548122406005859375f * _6292;
            float _6306 = (_6292 == 0.0f) ? 0.0f : _6304;
            precise float _6307 = 0.886227548122406005859375f * _6234;
            float _6309 = (_6234 == 0.0f) ? 0.0f : _6307;
            precise float _6310 = 0.886227548122406005859375f * _6293;
            float _6312 = (_6293 == 0.0f) ? 0.0f : _6310;
            precise float _6313 = _6148 * _6297;
            bool _6314 = (march_k[198] != 0u);
            precise float _6318 = 0.886227548122406005859375f * _6298;
            float _6320 = (_6298 == 0.0f) ? 0.0f : _6318;
            precise float _6321 = _6148 * _6306;
            precise float _6325 = _6148 * _6309;
            precise float _6329 = 0.886227548122406005859375f * _6236;
            float _6331 = (_6236 == 0.0f) ? 0.0f : _6329;
            precise float _6332 = _6148 * _6320;
            float _6336 = mad((_6314 || (_6306 == 0.0f)) ? 0.0f : _6321, _6303, (_6314 || (_6297 == 0.0f)) ? 0.0f : _6313);
            precise float _6337 = _6148 * _6312;
            precise float _6341 = _6148 * _6331;
            float _6352 = asfloat(march_k[199]);
            float _6360 = asfloat(march_k[200]);
            float _6368 = asfloat(march_k[201]);
            float _6376 = asfloat(march_k[202]);
            precise float _6377 = _6336 * _3865;
            float _6380 = ((_6336 == 0.0f) || _3868) ? 0.0f : _6377;
            float _6382 = mad((_6314 || (_6312 == 0.0f)) ? 0.0f : _6337, _6303, (_6314 || (_6309 == 0.0f)) ? 0.0f : _6325);
            float _6383 = mad((_6314 || (_6320 == 0.0f)) ? 0.0f : _6332, _6303, (_6314 || (_6331 == 0.0f)) ? 0.0f : _6341);
            precise float _6384 = _6380 * _6380;
            precise float _6387 = _6382 * _3865;
            float _6390 = ((_6382 == 0.0f) || _3868) ? 0.0f : _6387;
            precise float _6392 = _6383 * _3865;
            float _6395 = ((_6383 == 0.0f) || _3868) ? 0.0f : _6392;
            float _6399 = sqrt(mad(_6395, _6395, mad(_6390, _6390, _6384)));
            float _6400 = mad(_1468, _6121, _3870);
            float _6401 = mad(_1468, _6119, _3870);
            uint _6541;
            uint _6542;
            uint _6543;
            if (1.0f > _6259)
            {
                float _6437 = asfloat(march_k[203]);
                float _6462 = asfloat(march_k[204]);
                precise float _6463 = _6259 - _6462;
                precise float _6465 = (-0.949999988079071044921875f) + _6259;
                precise float _6471 = 19.999996185302734375f * _6465;
                float _6475 = saturate((_6465 == 0.0f) ? 0.0f : _6471);
                float4 _6477 = heap_tex3d(march_k[119]).SampleLevel(samp0, float3(_518, _501, max_zero(_6463)), 0.0f);
                float _6479 = _6477.x;
                float _6480 = _6477.y;
                float _6481 = _6477.z;
                precise float _6482 = 0.886227548122406005859375f * _6481;
                float _6484 = (_6481 == 0.0f) ? 0.0f : _6482;
                precise float _6486 = 0.886227548122406005859375f * _6480;
                float _6488 = (_6480 == 0.0f) ? 0.0f : _6486;
                precise float _6490 = 0.886227548122406005859375f * _6479;
                float _6492 = (_6479 == 0.0f) ? 0.0f : _6490;
                float _6497 = max_zero(_6484);
                float _6501 = max_zero(_6488);
                float _6505 = max_zero(_6492);
                float _6506 = asfloat(march_k[205]);
                precise float _6508 = _6437 * _6497;
                bool _6509 = (march_k[206] != 0u);
                precise float _6514 = _6437 * _6501;
                precise float _6519 = _6437 * _6505;
                float _6523 = mad(mad(_6506, _6497, _6383), _6475, (_6509 || (_6497 == 0.0f)) ? 0.0f : _6508);
                float _6524 = mad(mad(_6506, _6501, _6336), _6475, (_6509 || (_6501 == 0.0f)) ? 0.0f : _6514);
                float _6525 = mad(mad(_6506, _6505, _6382), _6475, (_6509 || (_6505 == 0.0f)) ? 0.0f : _6519);
                precise float _6526 = _6523 * _3865;
                precise float _6531 = _6524 * _3865;
                precise float _6536 = _6525 * _3865;
                _6541 = asuint(((_6524 == 0.0f) || _3868) ? 0.0f : _6531);
                _6542 = asuint(((_6525 == 0.0f) || _3868) ? 0.0f : _6536);
                _6543 = asuint(((_6523 == 0.0f) || _3868) ? 0.0f : _6526);
            }
            else
            {
                _6541 = asuint(_6380);
                _6542 = asuint(_6390);
                _6543 = asuint(_6395);
            }
            float _6544 = asfloat(_3619);
            float _6545 = asfloat(_3618);
            float _6546 = asfloat(_3617);
            float _6553 = (((_3619 | _3618) & 2147483647u) == 0u) ? asfloat(_3619 & _3618) : max(_6544, _6545);
            uint _6555 = asuint(_6553);
            float3 _6587 = asfloat(uint3(march_k[122], march_k[121], march_k[120]));
            float _6588 = _6587.x;
            float _6589 = _6587.y;
            float _6590 = _6587.z;
            float4 _6602 = asfloat(uint4(_235, _235, march_k[124], march_k[123]));
            float3 _6613 = asfloat(uint3(_235, _235, march_k[125]));
            float _6614 = _6613.z;
            float _6615 = mad(_6602.z, (((_6555 | _3617) & 2147483647u) == 0u) ? asfloat(_6555 & _3617) : max(_6553, _6546), -1.0f);
            precise float _6616 = _6615 * (-2.0f);
            float _6619 = saturate((_6615 == 0.0f) ? 0.0f : _6616);
            float _6620 = asfloat(_3251 ? asuint((_3257 || (_3242 == 0.0f)) ? 0.0f : _3256) : asuint(_3242));
            precise float _6621 = _6619 * _6620;
            float _6625 = ((_6619 == 0.0f) || (_6620 == 0.0f)) ? 0.0f : _6621;
            precise float _6627 = (-0.0f) - _6625;
            float _6628 = mad(_6627, _6625, 1.0f);
            float _6630 = log2(mad(_1514, _6625, mad(_6625, _6625, 1.0f)));
            precise float _6631 = 1.5f * _6630;
            precise float _6635 = 1.0f / exp2((_6630 == 0.0f) ? 0.0f : _6631);
            float _6636 = asfloat(_2650);
            precise float _6637 = _6614 * _6636;
            bool _6639 = _6636 == 0.0f;
            float _6641 = ((_6614 == 0.0f) || _6639) ? 0.0f : _6637;
            float _6642 = asfloat(_6542);
            precise float _6643 = _6641 * _6642;
            bool _6644 = _6641 == 0.0f;
            float _6647 = (_6644 || (_6642 == 0.0f)) ? 0.0f : _6643;
            float _6648 = asfloat(_6541);
            precise float _6649 = _6641 * _6648;
            float _6652 = (_6644 || (_6648 == 0.0f)) ? 0.0f : _6649;
            float _6653 = asfloat(_6543);
            precise float _6654 = _6641 * _6653;
            float _6657 = (_6644 || (_6653 == 0.0f)) ? 0.0f : _6654;
            precise float _6658 = _6628 * _6635;
            float _6662 = ((_6628 == 0.0f) || (_6635 == 0.0f)) ? 0.0f : _6658;
            precise float _6663 = _2162 * _6652;
            bool _6664 = (march_k[207] != 0u);
            precise float _6668 = _2162 * _6657;
            precise float _6672 = _2162 * _6647;
            precise float _6676 = 0.079577468335628509521484375f * _6662;
            float _6678 = (_6662 == 0.0f) ? 0.0f : _6676;
            float _6679 = asfloat(_3292);
            uint _6717;
            uint _6718;
            uint _6719;
            uint _6720;
            if (0.0f < _6679)
            {
                float _6689 = asfloat(_3298);
                precise float _6690 = 0.3125f * _6689;
                float _6693 = (_6689 == 0.0f) ? 0.0f : _6690;
                float4 _6696 = heap_tex2d(march_k[126]).SampleLevel(samp0, float2(_6693, _1541), 0.0f);
                float _6698 = _6696.x;
                float _6699 = _6696.y;
                float _6700 = _6696.z;
                precise float _6701 = _6698 * _6679;
                bool _6703 = _6679 == 0.0f;
                precise float _6707 = _6699 * _6679;
                precise float _6712 = _6700 * _6679;
                _6717 = asuint(_6693);
                _6718 = asuint(((_6700 == 0.0f) || _6703) ? 0.0f : _6712);
                _6719 = asuint(((_6698 == 0.0f) || _6703) ? 0.0f : _6701);
                _6720 = asuint(((_6699 == 0.0f) || _6703) ? 0.0f : _6707);
            }
            else
            {
                _6717 = _3298;
                _6718 = 0u;
                _6719 = 0u;
                _6720 = 0u;
            }
            float _6721 = asfloat(_3304);
            bool _6722 = 0.0f < _6721;
            precise float _6723 = 1.25f * _1715;
            precise float _6729 = _1595 * _6721;
            bool _6731 = _6721 == 0.0f;
            precise float _6736 = _1591 * _6721;
            precise float _6742 = _1587 * _6721;
            float _6749 = asfloat(_6722 ? asuint(saturate((_1715 == 0.0f) ? 0.0f : _6723)) : _1716);
            precise float _6776 = _3621 * _3621;
            precise float _6779 = _6590 * _3873;
            bool _6781 = _3873 == 0.0f;
            float _6783 = ((_6590 == 0.0f) || _6781) ? 0.0f : _6779;
            precise float _6784 = 1.0f - _3873;
            precise float _6785 = _6589 * _3873;
            float _6788 = ((_6589 == 0.0f) || _6781) ? 0.0f : _6785;
            precise float _6790 = _6788 * _6269;
            float _6794 = ((_6788 == 0.0f) || (_6269 == 0.0f)) ? 0.0f : _6790;
            precise float _6796 = _6376 * _6794;
            bool _6797 = (march_k[208] != 0u);
            float _6800 = (_6797 || (_6794 == 0.0f)) ? 0.0f : _6796;
            float3 _6826 = asfloat(uint3(march_k[129], march_k[128], march_k[127]));
            float4 _6856 = float4(asfloat(march_k[209]), asfloat(march_k[210]), asfloat(march_k[211]), asfloat(march_k[212]));
            float4 _6877 = float4(asfloat(march_k[213]), asfloat(march_k[214]), asfloat(march_k[215]), asfloat(march_k[216]));
            float _6880 = asfloat(march_k[217]);
            precise float _6883 = 1.0f / asfloat(uint3(_235, _235, march_k[130])).z;
            precise float _6888 = _1680 * _6883;
            precise float _6893 = 1.0f + log2((_6239 || (_6883 == 0.0f)) ? 0.0f : _6888);
            precise float _6894 = _6602.w + _6893;
            float4 _6902 = heap_tex2d(march_k[131]).SampleLevel(samp3, float2(mad(_6856.z, _1679, _6856.x), mad(_6856.w, _1678, _6856.y)), max_zero(_6894));
            float4 _6921 = asfloat(uint4(_235, march_k[134], march_k[133], march_k[132]));
            float _6924 = _6921.w;
            float4 _6941 = float4(asfloat(march_k[218]), asfloat(march_k[219]), asfloat(march_k[220]), asfloat(march_k[221]));
            float _6944 = asfloat(march_k[222]);
            float4 _6959 = asfloat(uint4(_235, march_k[137], march_k[136], march_k[135]));
            precise float _6963 = _3873 + (-0.5f);
            precise float _6964 = _6963 * 2.0f;
            float _6965 = saturate(_6964);
            precise float _6966 = _6588 * _3873;
            float _6969 = ((_6588 == 0.0f) || _6781) ? 0.0f : _6966;
            float _6971 = mad(_6965, asfloat(_6722 ? asuint(mad(asfloat(_6722 ? asuint(((_1595 == 0.0f) || _6731) ? 0.0f : _6729) : _3292), _6749, asfloat(_6719))) : _6719), _6678);
            float _6973 = mad(_6965, asfloat(_6722 ? asuint(mad(asfloat(_6722 ? asuint(((_1591 == 0.0f) || _6731) ? 0.0f : _6736) : _6717), _6749, asfloat(_6720))) : _6720), _6678);
            float _6975 = mad(_6965, asfloat(_6722 ? asuint(mad(asfloat(_6722 ? asuint(((_1587 == 0.0f) || _6731) ? 0.0f : _6742) : _3304), _6749, asfloat(_6718))) : _6718), _6678);
            precise float _6976 = _6969 * _6268;
            float _6980 = ((_6969 == 0.0f) || (_6268 == 0.0f)) ? 0.0f : _6976;
            float _6981 = mad(0.5f, _6784, _3873);
            precise float _6982 = _6376 * _6980;
            float _6985 = (_6797 || (_6980 == 0.0f)) ? 0.0f : _6982;
            precise float _6986 = _6981 * _1581;
            float _6990 = ((_6981 == 0.0f) || (_1581 == 0.0f)) ? 0.0f : _6986;
            precise float _6992 = _6990 * _6399;
            float _6996 = ((_6990 == 0.0f) || (_6399 == 0.0f)) ? 0.0f : _6992;
            precise float _6997 = 1.0f - mad(_6921.z, _1680, _6921.y);
            float _6999 = log2(saturate(_6997));
            precise float _7000 = _6783 * _6270;
            float _7004 = ((_6783 == 0.0f) || (_6270 == 0.0f)) ? 0.0f : _7000;
            precise float _7005 = _6376 * _7004;
            float _7008 = (_6797 || (_7004 == 0.0f)) ? 0.0f : _7005;
            precise float _7010 = _6985 * _6971;
            precise float _7015 = _6800 * _6973;
            precise float _7020 = _6924 * _6999;
            precise float _7025 = _7008 * _6975;
            float _7030 = asfloat(march_k[223]);
            precise float _7031 = _6352 * _6996;
            bool _7033 = _6996 == 0.0f;
            float _7036 = exp2(((_6924 == 0.0f) || (_6999 == 0.0f)) ? 0.0f : _7020);
            precise float _7037 = _6360 * _6996;
            float _7041 = mad(_7030, saturate(mad(sqrt(mad(_3622, _3622, mad(_3620, _3620, _6776))), _6877.x, _6877.y)), _6880);
            precise float _7042 = _6368 * _6996;
            float _7046 = mad(_6826.x, _6902.x, _6959.y);
            float _7047 = mad(_6826.y, _6902.y, _6959.z);
            float _7048 = mad(_6826.z, _6902.z, _6959.w);
            precise float _7049 = _7036 * _7046;
            bool _7050 = _7036 == 0.0f;
            float _7053 = (_7050 || (_7046 == 0.0f)) ? 0.0f : _7049;
            precise float _7054 = _7036 * _7047;
            float _7057 = (_7050 || (_7047 == 0.0f)) ? 0.0f : _7054;
            precise float _7058 = _7036 * _7048;
            float _7061 = (_7050 || (_7048 == 0.0f)) ? 0.0f : _7058;
            precise float _7062 = _7053 * _7041;
            bool _7064 = _7041 == 0.0f;
            float _7066 = ((_7053 == 0.0f) || _7064) ? 0.0f : _7062;
            precise float _7067 = _7057 * _7041;
            float _7070 = ((_7057 == 0.0f) || _7064) ? 0.0f : _7067;
            precise float _7071 = _7061 * _7041;
            float _7074 = ((_7061 == 0.0f) || _7064) ? 0.0f : _7071;
            uint _7099;
            if (_6944 == (-1.0f))
            {
                _7099 = 1065353216u;
            }
            else
            {
                precise float _7075 = _1678 - _6941.y;
                precise float _7076 = _1679 - _6941.x;
                precise float _7078 = _7075 * _7075;
                float _7083 = asfloat(march_k[224]);
                float _7084 = asfloat(march_k[225]);
                float _7085 = mad(_6944, sqrt(mad(_7076, _7076, _7078)), _7084);
                precise float _7086 = _7085 * _7083;
                float _7091 = saturate(((_7085 == 0.0f) || (_7083 == 0.0f)) ? 0.0f : _7086);
                precise float _7092 = (-2.0f) * _7091;
                precise float _7093 = _7092 + 3.0f;
                precise float _7094 = _7091 * _7091;
                _7099 = asuint(mad(_7094, _7093, 9.9999997473787516355514526367188e-05f));
            }
            precise float _7115 = (((_6985 == 0.0f) || (_6971 == 0.0f)) ? 0.0f : _7010) + (((_6352 == 0.0f) || _7033) ? 0.0f : _7031);
            precise float _7116 = (-0.25f) + _3873;
            float _7117 = asfloat(_7099);
            precise float _7118 = _7070 * _7117;
            bool _7120 = _7117 == 0.0f;
            float _7122 = ((_7070 == 0.0f) || _7120) ? 0.0f : _7118;
            precise float _7124 = _7066 * _7117;
            float _7127 = ((_7066 == 0.0f) || _7120) ? 0.0f : _7124;
            precise float _7128 = _7074 * _7117;
            float _7131 = ((_7074 == 0.0f) || _7120) ? 0.0f : _7128;
            precise float _7132 = _2232 * _6401;
            float _7136 = ((_2232 == 0.0f) || (_6401 == 0.0f)) ? 0.0f : _7132;
            precise float _7137 = 1.33333337306976318359375f * _7116;
            float _7141 = saturate((_7116 == 0.0f) ? 0.0f : _7137);
            _1648 = asuint(_7141);
            float _7142 = asfloat(_3863 ? _3268 : 1065353216u);
            precise float _7143 = _7142 * _7122;
            bool _7144 = _7142 == 0.0f;
            bool _7145 = _7122 == 0.0f;
            precise float _7148 = _7122 * _6636;
            precise float _7151 = (((_6800 == 0.0f) || (_6973 == 0.0f)) ? 0.0f : _7015) + (((_6360 == 0.0f) || _7033) ? 0.0f : _7037);
            precise float _7152 = (((_7008 == 0.0f) || (_6975 == 0.0f)) ? 0.0f : _7025) + (((_6368 == 0.0f) || _7033) ? 0.0f : _7042);
            precise float _7153 = _7142 * _7127;
            bool _7154 = _7127 == 0.0f;
            precise float _7157 = _7142 * _7131;
            bool _7158 = _7131 == 0.0f;
            precise float _7161 = _7127 * _6636;
            precise float _7164 = _7131 * _6636;
            precise float _7167 = _2224 * _6400;
            float _7171 = ((_2224 == 0.0f) || (_6400 == 0.0f)) ? 0.0f : _7167;
            precise float _7172 = _2228 * _6260;
            float _7176 = ((_2228 == 0.0f) || (_6260 == 0.0f)) ? 0.0f : _7172;
            float _7177 = mad((_7145 || _6639) ? 0.0f : _7148, _7142, (_6664 || (_6652 == 0.0f)) ? 0.0f : _6663);
            float _7186 = asfloat(march_k[226]);
            precise float _7188 = _7136 * _7141;
            bool _7190 = _7141 == 0.0f;
            float _7192 = ((_7136 == 0.0f) || _7190) ? 0.0f : _7188;
            float _7195 = mad((_7154 || _6639) ? 0.0f : _7161, _7142, (_6664 || (_6647 == 0.0f)) ? 0.0f : _6672);
            precise float _7196 = _7171 * _7141;
            float _7199 = ((_7171 == 0.0f) || _7190) ? 0.0f : _7196;
            float _7203 = mad((_7158 || _6639) ? 0.0f : _7164, _7142, (_6664 || (_6657 == 0.0f)) ? 0.0f : _6668);
            precise float _7204 = _7176 * _7141;
            float _7207 = ((_7176 == 0.0f) || _7190) ? 0.0f : _7204;
            precise float _7209 = _6545 + _2179;
            uint _7210 = asuint(_7209);
            precise float _7211 = _6544 + _2184;
            uint _7212 = asuint(_7211);
            precise float _7213 = _7195 * _2184;
            precise float _7219 = _7203 * _2189;
            precise float _7226 = _7177 * _2179;
            precise float _7232 = _6546 + _2189;
            uint _7233 = asuint(_7232);
            float _7235 = min(_7192, 0.0f);
            bool _7243 = (march_k[227] != 0u);
            float _7245 = (((asuint(_7192) & 2147483647u) > 2139095040u) || _7243) ? min(_7235, _7186) : max(_7235, min(max(_7192, 0.0f), _7186));
            float _7246 = min(_7199, 0.0f);
            float _7254 = (((asuint(_7199) & 2147483647u) > 2139095040u) || _7243) ? min(_7246, _7186) : max(_7246, min(max(_7199, 0.0f), _7186));
            float _7255 = min(_7207, 0.0f);
            float _7263 = (((asuint(_7207) & 2147483647u) > 2139095040u) || _7243) ? min(_7255, _7186) : max(_7255, min(max(_7207, 0.0f), _7186));
            float _7265 = asfloat(_1283);
            precise float _7267 = _7245 * _6636;
            precise float _7271 = _1668 + _1649;
            _1609 = asuint(_7271);
            precise float _7272 = _7254 * _6636;
            precise float _7276 = _7263 * _6636;
            float _7280 = mad(((_7245 == 0.0f) || _6639) ? 0.0f : _7267, _7142, mad(mad(mad(_7115, _6401, (_7144 || _7154) ? 0.0f : _7153), _6636, _6647), _6544, ((_7195 == 0.0f) || (_2184 == 0.0f)) ? 0.0f : _7213));
            float _7282 = mad(((_7254 == 0.0f) || _6639) ? 0.0f : _7272, _7142, mad(mad(mad(_7151, _6400, (_7144 || _7145) ? 0.0f : _7143), _6636, _6652), _6545, ((_7177 == 0.0f) || (_2179 == 0.0f)) ? 0.0f : _7226));
            float _7283 = mad(((_7263 == 0.0f) || _6639) ? 0.0f : _7276, _7142, mad(mad(mad(_7152, _6260, (_7144 || _7158) ? 0.0f : _7157), _6636, _6657), _6546, ((_7203 == 0.0f) || (_2189 == 0.0f)) ? 0.0f : _7219));
            float _7290 = (((_7212 | _7210) & 2147483647u) == 0u) ? asfloat(_7212 & _7210) : max(_7211, _7209);
            uint _7292 = asuint(_7290);
            float _7298 = (((_7292 | _7233) & 2147483647u) == 0u) ? asfloat(_7292 & _7233) : max(_7290, _7232);
            uint _7299 = asuint(_7298);
            float _7300 = asfloat(_3616);
            float _7309 = max(9.9999999747524270787835121154785e-07f, _7300);
            float _7310 = asfloat(_3615);
            float _7317 = max(9.9999999747524270787835121154785e-07f, _7310);
            float _7318 = asfloat(_3614);
            float _7325 = max(9.9999999747524270787835121154785e-07f, _7318);
            if ((_1649 < _7265) ? (!(_7265 < _7271)) : true)
            {
                _1617 = _1616;
                _1619 = _1618;
                _1621 = _1620;
                _1633 = _1632;
                _1637 = _1636;
                _1639 = _1638;
                _1641 = _1640;
            }
            else
            {
                precise float _7328 = _7265 - _1649;
                precise float _7329 = 1.0f / _7309;
                precise float _7330 = (-1.44269502162933349609375f) * _7328;
                float _7332 = (_7328 == 0.0f) ? 0.0f : _7330;
                precise float _7333 = 1.0f / _7317;
                precise float _7334 = _7332 * _7300;
                bool _7335 = _7332 == 0.0f;
                precise float _7339 = _7332 * _7310;
                precise float _7343 = _7332 * _7318;
                precise float _7347 = 1.0f / _7325;
                float _7348 = exp2((_7335 || (_7300 == 0.0f)) ? 0.0f : _7334);
                float _7349 = exp2((_7335 || (_7310 == 0.0f)) ? 0.0f : _7339);
                float _7350 = exp2((_7335 || (_7318 == 0.0f)) ? 0.0f : _7343);
                precise float _7351 = 1.0f - _7348;
                precise float _7352 = 1.0f - _7349;
                precise float _7353 = _7351 * _7280;
                float _7357 = ((_7351 == 0.0f) || (_7280 == 0.0f)) ? 0.0f : _7353;
                float _7358 = asfloat(_1624);
                precise float _7359 = _7348 * _7358;
                precise float _7365 = 1.0f - _7350;
                precise float _7366 = _7352 * _7282;
                float _7370 = ((_7352 == 0.0f) || (_7282 == 0.0f)) ? 0.0f : _7366;
                precise float _7371 = _7357 * _7329;
                precise float _7376 = _7365 * _7283;
                float _7380 = ((_7365 == 0.0f) || (_7283 == 0.0f)) ? 0.0f : _7376;
                precise float _7381 = _7370 * _7333;
                float _7386 = asfloat(_1629);
                precise float _7387 = _7350 * _7386;
                precise float _7393 = _7380 * _7347;
                float _7398 = asfloat(_1627);
                precise float _7399 = _7349 * _7398;
                _1617 = asuint(mad(((_7380 == 0.0f) || (_7347 == 0.0f)) ? 0.0f : _7393, _7386, asfloat(_1606)));
                _1619 = asuint(mad(((_7370 == 0.0f) || (_7333 == 0.0f)) ? 0.0f : _7381, _7398, asfloat(_1604)));
                _1621 = asuint(mad(((_7357 == 0.0f) || (_7329 == 0.0f)) ? 0.0f : _7371, _7358, asfloat(_1602)));
                _1633 = 1u;
                _1637 = asuint(((_7350 == 0.0f) || (_7386 == 0.0f)) ? 0.0f : _7387);
                _1639 = asuint(((_7348 == 0.0f) || (_7358 == 0.0f)) ? 0.0f : _7359);
                _1641 = asuint(((_7349 == 0.0f) || (_7398 == 0.0f)) ? 0.0f : _7399);
            }
            precise float _7414 = (-1.44269502162933349609375f) * _1668;
            float _7416 = (_1668 == 0.0f) ? 0.0f : _7414;
            precise float _7417 = 1.0f / _7317;
            precise float _7418 = _7416 * _7300;
            bool _7419 = _7416 == 0.0f;
            precise float _7423 = _7416 * _7310;
            precise float _7427 = _7416 * _7318;
            precise float _7431 = 1.0f / _7325;
            float _7432 = exp2((_7419 || (_7300 == 0.0f)) ? 0.0f : _7418);
            float _7433 = exp2((_7419 || (_7318 == 0.0f)) ? 0.0f : _7427);
            float _7434 = exp2((_7419 || (_7310 == 0.0f)) ? 0.0f : _7423);
            precise float _7435 = 1.0f / _7309;
            precise float _7436 = 1.0f - _7432;
            precise float _7437 = 1.0f - _7433;
            precise float _7438 = 1.0f - _7434;
            precise float _7439 = _7436 * _7280;
            float _7443 = ((_7436 == 0.0f) || (_7280 == 0.0f)) ? 0.0f : _7439;
            precise float _7444 = _7437 * _7283;
            float _7448 = ((_7437 == 0.0f) || (_7283 == 0.0f)) ? 0.0f : _7444;
            precise float _7449 = 1.0f / _1312;
            precise float _7450 = _7438 * _7282;
            float _7454 = ((_7438 == 0.0f) || (_7282 == 0.0f)) ? 0.0f : _7450;
            precise float _7455 = _7443 * _7435;
            float _7459 = ((_7443 == 0.0f) || (_7435 == 0.0f)) ? 0.0f : _7455;
            uint _7460 = asuint(_7459);
            precise float _7462 = asfloat(_1600) + 1.0f;
            precise float _7464 = _7454 * _7417;
            float _7468 = ((_7454 == 0.0f) || (_7417 == 0.0f)) ? 0.0f : _7464;
            uint _7469 = asuint(_7468);
            precise float _7470 = _7448 * _7431;
            float _7474 = ((_7448 == 0.0f) || (_7431 == 0.0f)) ? 0.0f : _7470;
            uint _7475 = asuint(_7474);
            float _7476 = asfloat(_1624);
            float _7478 = mad(_7459, _7476, asfloat(_1602));
            _1603 = asuint(_7478);
            precise float _7479 = _7432 * _7476;
            float _7483 = ((_7432 == 0.0f) || (_7476 == 0.0f)) ? 0.0f : _7479;
            _1626 = asuint(_7483);
            _1601 = asuint(_7462);
            float _7484 = asfloat(_1627);
            float _7486 = mad(_7468, _7484, asfloat(_1604));
            _1605 = asuint(_7486);
            float _7493 = (((_7460 | _7469) & 2147483647u) == 0u) ? asfloat(_7460 & _7469) : max(_7459, _7468);
            uint _7495 = asuint(_7493);
            float _7501 = (((_7495 | _7475) & 2147483647u) == 0u) ? asfloat(_7495 & _7475) : max(_7493, _7474);
            uint _7502 = asuint(_7501);
            float _7503 = asfloat(_1622);
            precise float _7504 = _1649 - _7503;
            precise float _7505 = _7483 * _7483;
            float _7507 = _7505;
            float _7508 = asfloat(_1629);
            float _7510 = mad(_7474, _7508, asfloat(_1606));
            _1607 = asuint(_7510);
            precise float _7511 = _7271 * _7449;
            bool _7512 = _7271 == 0.0f;
            float _7516 = saturate((_7512 || (_7449 == 0.0f)) ? 0.0f : _7511);
            float _7525 = max(9.9999999600419720025001879548654e-13f, _7501);
            precise float _7526 = _7434 * _7484;
            float _7530 = ((_7434 == 0.0f) || (_7484 == 0.0f)) ? 0.0f : _7526;
            _1628 = asuint(_7530);
            precise float _7531 = _7507 * _7507;
            precise float _7534 = _7433 * _7508;
            float _7538 = ((_7433 == 0.0f) || (_7508 == 0.0f)) ? 0.0f : _7534;
            _1630 = asuint(_7538);
            _1615 = asuint(mad(_7525, _1649, asfloat(_1614)));
            precise float _7542 = _7525 + asfloat(_1612);
            _1613 = asuint(_7542);
            _1623 = asuint(mad(_7531, _7504, _7503));
            uint _7798;
            if (1.0f > _7516)
            {
                precise float _7558 = _1402 + (-1.0f);
                float4 _7587 = float4(asfloat(march_k[228]), asfloat(march_k[229]), asfloat(march_k[230]), asfloat(march_k[231]));
                float _7588 = asfloat(march_k[232]);
                float _7589 = asfloat(march_k[233]);
                float _7591 = asfloat(march_k[234]);
                float _7615 = asfloat(march_k[235]);
                float3 _7624 = asfloat(uint3(_235, _235, march_k[138]));
                float _7625 = _7624.z;
                float _7634 = asfloat(march_k[236]);
                float _7635 = asfloat(march_k[237]);
                float _7636 = asfloat(march_k[238]);
                float _7650 = log2(mad(_7587.z, _7271, 1.0f));
                float _7651 = asfloat(march_k[239]);
                precise float _7653 = _7634 * _501;
                float _7657 = asfloat(march_k[240]);
                precise float _7659 = _7635 * _518;
                float _7663 = asfloat(march_k[241]);
                float _7665 = floor(((_7634 == 0.0f) || _1215) ? 0.0f : _7653);
                float _7667 = floor(((_7635 == 0.0f) || _1210) ? 0.0f : _7659);
                precise float _7669 = _7591 * _7650;
                float _7673 = ((_7591 == 0.0f) || (_7650 == 0.0f)) ? 0.0f : _7669;
                uint _7675 = asuint(_7651) | asuint(_7665);
                precise float _7680 = _1401 + (-1.0f);
                uint _7682 = asuint(_7657) | asuint(_7667);
                precise float _7687 = _7636 * _7673;
                float _7699 = floor(((_7636 == 0.0f) || (_7673 == 0.0f)) ? 0.0f : _7687);
                float _7701 = asfloat(_1642);
                precise float _7702 = 1.0f - _7701;
                uint _7707 = asuint(_7663) | asuint(_7699);
                float _7718 = (((_1626 | _1628) & 2147483647u) == 0u) ? asfloat(_1626 & _1628) : max(_7483, _7530);
                uint _7720 = asuint(_7718);
                uint _7727 = uint(int(((_7707 & 2147483647u) == 0u) ? asfloat(_7707) : min(_7663, _7699)));
                precise float _7728 = 1.0f - ((((_7720 | _1630) & 2147483647u) == 0u) ? asfloat(_7720 & _1630) : max(_7718, _7538));
                float _7732 = float(int(_7727));
                precise float _7733 = _7588 * _7271;
                precise float _7737 = _7625 * _7732;
                float _7741 = ((_7625 == 0.0f) || (_7732 == 0.0f)) ? 0.0f : _7737;
                precise float _7743 = _7615 * _7741;
                precise float _7749 = (-1.0f) + exp2(((_7588 == 0.0f) || _7512) ? 0.0f : _7733);
                precise float _7750 = _7589 * _7749;
                precise float _7756 = (-1.0f) + exp2(((_7615 == 0.0f) || (_7741 == 0.0f)) ? 0.0f : _7743);
                float _7757 = mad(saturate(((_7589 == 0.0f) || (_7749 == 0.0f)) ? 0.0f : _7750), mad(mad(_7516, _7680, 1.0f), _1400, -0.100000001490116119384765625f), 0.100000001490116119384765625f);
                float _7759 = asfloat(march_k[242]);
                float _7760 = mad(_7756, _7759, _7271);
                precise float _7766 = (-0.0f) - saturate(_7702);
                float _7768 = saturate(mad(_7766, _7516, heap_tex3d(march_k[139]).SampleLevel(samp0, float3(_518, _501, _7673), 0.0f).x));
                float _7769 = mad(0.100000001490116119384765625f, _7728, 1.0f);
                float _7770 = mad(_7558, _7768, 1.0f);
                precise float _7771 = _7701 - _7768;
                precise float _7778 = heap_tex3d(march_k[140]).Load(int4(uint3(uint(int(((_7682 & 2147483647u) == 0u) ? asfloat(_7682) : min(_7657, _7667))), uint(int(((_7675 & 2147483647u) == 0u) ? asfloat(_7675) : min(_7651, _7665))), _7727), 0u)).x - (max_zero(_7760));
                precise float _7779 = _7770 * _7757;
                float _7783 = ((_7770 == 0.0f) || (_7757 == 0.0f)) ? 0.0f : _7779;
                precise float _7785 = _7769 * _7778;
                float _7789 = ((_7769 == 0.0f) || (_7778 == 0.0f)) ? 0.0f : _7785;
                uint _7792 = asuint(_7783) | asuint(_7789);
                _1643 = asuint(max_zero(_7771));
                _7798 = asuint(((_7792 & 2147483647u) == 0u) ? asfloat(_7792) : min(_7783, _7789));
            }
            else
            {
                _1643 = _1642;
                _7798 = _1669;
            }
            _1646 = asuint(max(0.100000001490116119384765625f, asfloat(_7798)));
            if (_576)
            {
                float _7825 = asfloat(march_k[243]);
                float _7835 = asfloat(march_k[244]);
                float _7836 = asfloat(_1608);
                precise float _7837 = _7836 * _7835;
                bool _7839 = (march_k[245] != 0u);
                precise float _7843 = _7271 * _7835;
                float _7849 = log2(mad(saturate(((_7836 == 0.0f) || _7839) ? 0.0f : _7837), _757, 1.0f));
                float _7850 = log2(mad(saturate((_7512 || _7839) ? 0.0f : _7843), _757, 1.0f));
                precise float _7851 = _7825 * _7849;
                bool _7852 = (march_k[246] != 0u);
                precise float _7856 = _7825 * _7850;
                uint _7860 = uint(int((_7852 || (_7849 == 0.0f)) ? 0.0f : _7851));
                uint _7861 = uint(int((_7852 || (_7850 == 0.0f)) ? 0.0f : _7856));
                if (int(_7860) < int(_7861))
                {
                    uint _7865 = _7860;
                    uint _7866;
                    bool _7897;
                    for (;;)
                    {
                        heap_rwtex3d(march_k[141])[uint3(_418, _419, _7865)] = float4(_7478, _7486, _7510, 0.0f);
                        heap_rwtex3d(march_k[142])[uint3(_418, _419, _7865)] = float4(_7483, _7530, _7538, 1.0f);
                        _7866 = 1u + _7865;
                        _7897 = _7866 == _7861;
                        if (_7897)
                        {
                            break;
                        }
                        else
                        {
                            _7865 = _7866;
                            continue;
                        }
                    }
                }
            }
            _1599 = _1598 + 1u;
            float _7912 = asfloat(_1635);
            _1611 = (_7271 > _1249) ? _1610 : asuint((((_1610 | _7299) & 2147483647u) == 0u) ? asfloat(_1610 & _7299) : max(asfloat(_1610), _7298));
            bool _7921 = (_7271 > _1191) ? false : (((0.0f < _7912) || (0.0f > _7912)) ? false : (!(int(_1599) > int(9999u))));
            if ((_1311 >= _7483) ? ((_1311 >= _7530) ? ((_1311 >= _7538) ? false : _7921) : _7921) : _7921)
            {
                _1598 = _1599;
                _1600 = _1601;
                _1602 = _1603;
                _1604 = _1605;
                _1606 = _1607;
                _1608 = _1609;
                _1610 = _1611;
                _1612 = _1613;
                _1614 = _1615;
                _1616 = _1617;
                _1618 = _1619;
                _1620 = _1621;
                _1622 = _1623;
                _1624 = _1626;
                _1627 = _1628;
                _1629 = _1630;
                _1631 = _1609;
                _1632 = _1633;
                _1634 = _1635;
                _1636 = _1637;
                _1638 = _1639;
                _1640 = _1641;
                _1642 = _1643;
                _1644 = _1646;
                _1647 = _1648;
                continue;
            }
            else
            {
                _9038 = true;
                _9050 = _1601;
                _9052 = _1603;
                _9054 = _1605;
                _9056 = _1607;
                _9058 = _1609;
                _9060 = _1611;
                _9062 = _1613;
                _9064 = _1615;
                _9066 = _1617;
                _9068 = _1619;
                _9070 = _1621;
                _9072 = _1623;
                _9074 = _1626;
                _9076 = _1628;
                _9078 = _1630;
                _9080 = _1633;
                _9082 = _1637;
                _9084 = _1639;
                _9086 = _1641;
                break;
            }
        }
        uint _9087;
        uint _9088;
        uint _9089;
        uint _9090;
        uint _9091;
        uint _9092;
        uint _9093;
        uint _9094;
        uint _9095;
        uint _9096;
        uint _9097;
        uint _9098;
        uint _9099;
        uint _9100;
        uint _9101;
        uint _9102;
        uint _9103;
        uint _9104;
        uint _9105;
        uint _9106;
        uint _9107;
        bool _9163;
        if (_9038)
        {
            _9087 = _9052;
            _9088 = _9054;
            _9089 = _9056;
            _9090 = _9060;
            _9091 = _9062;
            _9092 = _9064;
            _9093 = _9066;
            _9094 = _9068;
            _9095 = _9070;
            _9096 = _9072;
            _9097 = _9074;
            _9098 = _9076;
            _9099 = _9078;
            _9100 = _9080;
            _9101 = _1635;
            _9102 = _9082;
            _9103 = _9084;
            _9104 = _9058;
            _9105 = _9086;
            _9106 = _9050;
            _9107 = _9058;
            _9163 = true;
        }
        else
        {
            _9087 = _235;
            _9088 = _235;
            _9089 = _235;
            _9090 = _235;
            _9091 = _235;
            _9092 = _235;
            _9093 = _235;
            _9094 = _235;
            _9095 = _235;
            _9096 = _235;
            _9097 = _235;
            _9098 = _235;
            _9099 = _235;
            _9100 = _235;
            _9101 = _235;
            _9102 = _235;
            _9103 = _235;
            _9104 = _235;
            _9105 = _235;
            _9106 = _235;
            _9107 = _235;
            _9163 = false;
        }
        _7926 = _9087;
        _7927 = _9088;
        _7928 = _9089;
        _7929 = _9090;
        _7930 = _9091;
        _7931 = _9092;
        _7932 = _9093;
        _7933 = _9094;
        _7934 = _9095;
        _7935 = _9096;
        _7936 = _9097;
        _7937 = _9098;
        _7938 = _9099;
        _7939 = _9100;
        _7940 = _9101;
        _7941 = _9102;
        _7942 = _9103;
        _7943 = _9104;
        _7944 = _9105;
        _7945 = _9106;
        _7946 = _9107;
        _9036 = _9163;
    }
    if (_9036)
    {
        bool _9046;
        if (_576)
        {
            uint _7951 = asuint(asfloat(table_lists.Load<uint>((_680 >> 2u) * 4 + 0)));
            uint _7952 = min(_7951, NULL_SLOT);
            uint _7961 = asuint(asfloat(view_shifts.Load<uint>((min((min(_7951, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
            uint _7962 = 576u + _7961;
            precise float _7970 = 1.0f / asfloat(heap_bab(_7952).Load<uint>((min(((_7962 < _7961) ? 576u : _7962), 2147483584u) >> 2u) * 4 + 0));
            float _7971 = asfloat(_7946);
            precise float _7972 = _7971 * _7970;
            bool _7974 = _7970 == 0.0f;
            precise float _7979 = 68.0f * _748;
            float _7981 = (_748 == 0.0f) ? 0.0f : _7979;
            float _7982 = log2(mad(saturate(((_7971 == 0.0f) || _7974) ? 0.0f : _7972), _757, 1.0f));
            precise float _7983 = _7981 * _7982;
            bool _7984 = _7981 == 0.0f;
            uint _7988 = uint(int((_7984 || (_7982 == 0.0f)) ? 0.0f : _7983));
            bool _9165;
            if (int(68u) > int(_7988))
            {
                precise float _7990 = _1191 * _7970;
                float _7996 = log2(mad(saturate(((_1191 == 0.0f) || _7974) ? 0.0f : _7990), _757, 1.0f));
                precise float _7997 = _7981 * _7996;
                uint _8001 = uint(int((_7984 || (_7996 == 0.0f)) ? 0.0f : _7997));
                uint _8004 = _7988;
                uint _8005;
                bool _8043;
                for (;;)
                {
                    heap_rwtex3d(min(asuint(asfloat(table_lists.Load<uint>((min((((_96 + 384u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT))[uint3(_418, _419, _8004)] = float4(asfloat(_7926), asfloat(_7927), asfloat(_7928), 0.0f);
                    heap_rwtex3d(min(asuint(asfloat(table_lists.Load<uint>((min((((_96 + 352u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT))[uint3(_418, _419, _8004)] = float4(asfloat(_7936), asfloat(_7937), asfloat(_7938), asfloat((int(_8004) > int(_8001)) ? 0u : 1065353216u));
                    _8005 = 1u + _8004;
                    _8043 = 68u == _8005;
                    if (_8043)
                    {
                        break;
                    }
                    else
                    {
                        _8004 = _8005;
                        continue;
                    }
                }
                bool _9164;
                _9164 = true;
                _9165 = _9164;
            }
            else
            {
                _9165 = true;
            }
            _9046 = _9165;
        }
        else
        {
            _9046 = true;
        }
        if (_9046)
        {
            uint _8049 = asuint(asfloat(table_lists.Load<uint>((_125 >> 2u) * 4 + 0)));
            uint _8050 = min(_8049, NULL_SLOT);
            uint _8059 = asuint(asfloat(view_shifts.Load<uint>((min((min(_8049, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
            precise float _8060 = 1.0f - _1311;
            precise float _8062 = asfloat(_7936) - _1311;
            precise float _8064 = asfloat(_7937) - _1311;
            precise float _8066 = asfloat(_7938) - _1311;
            precise float _8068 = asfloat(_7942) - _1311;
            precise float _8069 = 1.0f / _8060;
            precise float _8072 = asfloat(_7944) - _1311;
            precise float _8074 = asfloat(_7941) - _1311;
            uint _8075 = asuint(_8069);
            uint _8076 = 56u + _8059;
            uint _8086 = (_8075 >> 23u) & 255u;
            bool _8090 = _8086 == 255u;
            bool _8091 = (_8075 & 8388607u) == 0u;
            uint _8096 = _8090 ? 9u : ((_8086 == 0u) ? (_8091 ? 6u : 7u) : 8u);
            float _8110 = asfloat((((516u >> (((!_8091) && _8090) ? uint((_8075 & 4194304u) != 0u) : (((_8075 >> 31u) != 0u) ? (11u - _8096) : _8096))) & 1u) != 0u) ? (_8075 & 2147483647u) : _8075);
            precise float _8111 = _8110 * _8066;
            bool _8112 = _8110 == 0.0f;
            float _8116 = saturate((_8112 || (_8066 == 0.0f)) ? 0.0f : _8111);
            precise float _8118 = _8110 * _8068;
            precise float _8124 = _8110 * _8062;
            float _8128 = saturate((_8112 || (_8062 == 0.0f)) ? 0.0f : _8124);
            precise float _8130 = _8110 * _8064;
            float _8134 = saturate((_8112 || (_8064 == 0.0f)) ? 0.0f : _8130);
            precise float _8136 = _8110 * _8072;
            precise float _8142 = _8110 * _8074;
            float _8148 = asfloat(_7943);
            uint _8349;
            uint _8350;
            uint _8351;
            uint _8352;
            uint _8353;
            uint _8354;
            uint _8355;
            uint _8356;
            uint _8357;
            if ((0.0f < asfloat(_7940)) ? (!(asfloat(heap_bab(_8050).Load<uint>((min(((_8076 < _8059) ? 56u : _8076), 2147483584u) >> 2u) * 4 + 0)) < _8148)) : true)
            {
                _8349 = asuint(_8116);
                _8350 = asuint(_8134);
                _8351 = _7926;
                _8352 = _7927;
                _8353 = _7928;
                _8354 = _7930;
                _8355 = _7931;
                _8356 = asuint(_8128);
                _8357 = _7935;
            }
            else
            {
                uint _8172 = asuint(asfloat(table_lists.Load<uint>((min((((_157 + 192u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
                uint _8173 = min(_8172, NULL_SLOT);
                uint _8182 = asuint(asfloat(view_shifts.Load<uint>((min((min(_8172, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
                uint _8187 = asuint(asfloat(table_lists.Load<uint>((_162 >> 2u) * 4 + 0)));
                uint _8188 = min(_8187, NULL_SLOT);
                uint _8197 = asuint(asfloat(view_shifts.Load<uint>((min((min(_8187, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
                uint _8200 = 1772u + _8197;
                uint _8209 = 1776u + _8197;
                uint _8218 = 1760u + _8197;
                uint _8227 = 1764u + _8197;
                float4 _8240 = heap_tex2d(min(asuint(asfloat(table_lists.Load<uint>((min((((_157 + 608u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT)).SampleLevel(samp0, float2(mad(asfloat(heap_bab(_8188).Load<uint>((min(((_8218 < _8197) ? 1760u : _8218), 2147483584u) >> 2u) * 4 + 0)), mad(_8148, _577, _915), asfloat(heap_bab(_8188).Load<uint>((min(((_8200 < _8197) ? 1772u : _8200), 2147483584u) >> 2u) * 4 + 0))), mad(asfloat(heap_bab(_8188).Load<uint>((min(((_8227 < _8197) ? 1764u : _8227), 2147483584u) >> 2u) * 4 + 0)), mad(_8148, _578, _919), asfloat(heap_bab(_8188).Load<uint>((min(((_8209 < _8197) ? 1776u : _8209), 2147483584u) >> 2u) * 4 + 0)))), 0.0f);
                float _8242 = _8240.x;
                float _8243 = _8240.y;
                float _8244 = _8240.z;
                uint _8249 = asuint(asfloat(table_lists.Load<uint>((_200 >> 2u) * 4 + 0)));
                bool _8251 = (_8249 >> 31u) != 0u;
                uint _8255 = min((_8251 ? HEAP_VIEW_SLOT : _8249), NULL_SLOT);
                uint _8259 = min(((_8251 ? (_8249 << 4u) : 0u) + 2576u), 2147483584u) >> 2u;
                float2 _8266 = asfloat(uint2(heap_bab(_8255).Load<uint>(_8259 * 4 + 0), heap_bab(_8255).Load<uint>((_8259 + 1u) * 4 + 0)));
                uint _8269 = 8u + _8182;
                float _8276 = asfloat(heap_bab(_8173).Load<uint>((min(((_8269 < _8182) ? 8u : _8269), 2147483584u) >> 2u) * 4 + 0));
                float _8278 = saturate(mad(_8148, _8266.x, _8266.y));
                uint _8279 = asuint(_8278);
                float _8287 = max(0.0500000007450580596923828125f, _8278);
                precise float _8288 = _8276 * _8242;
                bool _8289 = _8276 == 0.0f;
                float _8292 = (_8289 || (_8242 == 0.0f)) ? 0.0f : _8288;
                uint _8293 = asuint(_8292);
                precise float _8294 = _8276 * _8243;
                float _8297 = (_8289 || (_8243 == 0.0f)) ? 0.0f : _8294;
                uint _8298 = asuint(_8297);
                precise float _8299 = _8276 * _8244;
                float _8302 = (_8289 || (_8244 == 0.0f)) ? 0.0f : _8299;
                uint _8303 = asuint(_8302);
                precise float _8304 = _8292 * _8128;
                precise float _8309 = _8297 * _8134;
                precise float _8314 = _8302 * _8116;
                float _8325 = (((_8293 | _8298) & 2147483647u) == 0u) ? asfloat(_8293 & _8298) : max(_8292, _8297);
                uint _8327 = asuint(_8325);
                float _8333 = (((_8327 | _8303) & 2147483647u) == 0u) ? asfloat(_8327 & _8303) : max(_8325, _8302);
                precise float _8347 = _8333 + asfloat(_7930);
                _8349 = 0u;
                _8350 = 0u;
                _8351 = asuint(mad(((_8292 == 0.0f) || (_8128 == 0.0f)) ? 0.0f : _8304, _8287, asfloat(_7926)));
                _8352 = asuint(mad(((_8297 == 0.0f) || (_8134 == 0.0f)) ? 0.0f : _8309, _8287, asfloat(_7927)));
                _8353 = asuint(mad(((_8302 == 0.0f) || (_8116 == 0.0f)) ? 0.0f : _8314, _8287, asfloat(_7928)));
                _8354 = asuint(_8347);
                _8355 = asuint(mad(_8333, _8148, asfloat(_7931)));
                _8356 = 0u;
                _8357 = _7943;
            }
            precise float _8360 = _823 + _823;
            bool _8361 = (0u == _1284) || (0u != _7939);
            float _8366 = asfloat(_8357);
            uint _8368 = _8357 | _403;
            uint _8432;
            uint _8433;
            uint _8434;
            if (_8360 > _402)
            {
                uint _8383 = asuint(asfloat(table_lists.Load<uint>((_200 >> 2u) * 4 + 0)));
                bool _8385 = (_8383 >> 31u) != 0u;
                uint _8389 = min((_8385 ? HEAP_VIEW_SLOT : _8383), NULL_SLOT);
                uint _8393 = min(((_8385 ? (_8383 << 4u) : 0u) + 2576u), 2147483584u) >> 2u;
                float2 _8400 = asfloat(uint2(heap_bab(_8389).Load<uint>(_8393 * 4 + 0), heap_bab(_8389).Load<uint>((_8393 + 1u) * 4 + 0)));
                float _8404 = saturate(mad(_402, _8400.x, _8400.y));
                uint _8405 = asuint(_8404);
                float _8412 = max(0.0500000007450580596923828125f, _8404);
                float _8413 = asfloat(_8356);
                precise float _8414 = _8412 * _8413;
                bool _8415 = _8412 == 0.0f;
                float _8420 = asfloat(_8350);
                precise float _8421 = _8412 * _8420;
                float _8426 = asfloat(_8349);
                precise float _8427 = _8412 * _8426;
                _8432 = asuint((_8415 || (_8426 == 0.0f)) ? 0.0f : _8427);
                _8433 = asuint((_8415 || (_8420 == 0.0f)) ? 0.0f : _8421);
                _8434 = asuint((_8415 || (_8413 == 0.0f)) ? 0.0f : _8414);
            }
            else
            {
                _8432 = _8349;
                _8433 = _8350;
                _8434 = _8356;
            }
            uint _8443 = asuint(asfloat(table_lists.Load<uint>((min((((_157 + 192u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
            uint _8444 = min(_8443, NULL_SLOT);
            uint _8453 = asuint(asfloat(view_shifts.Load<uint>((min((min(_8443, 2097151u) << 2u), 2147483584u) >> 2u) * 4 + 0)));
            float _8454 = asfloat(_8354);
            precise float _8455 = 1.0f / _8454;
            bool _8456 = 0.0f < _8454;
            uint _8466 = min(asuint(asfloat(table_lists.Load<uint>((min((((_96 + 576u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
            precise float _8470 = 0.5f - _518;
            precise float _8471 = 0.5f - _501;
            float _8472 = asfloat(_8355);
            precise float _8473 = _8472 * _8455;
            uint _8479 = _8456 ? asuint(((_8472 == 0.0f) || (_8455 == 0.0f)) ? 0.0f : _8473) : _8355;
            uint _8486 = asuint(asfloat(table_lists.Load<uint>((_200 >> 2u) * 4 + 0)));
            bool _8488 = (_8486 >> 31u) != 0u;
            uint _8492 = min((_8488 ? HEAP_VIEW_SLOT : _8486), NULL_SLOT);
            uint _8496 = min(((_8488 ? (_8486 << 4u) : 0u) + 2576u), 2147483584u) >> 2u;
            float2 _8503 = asfloat(uint2(heap_bab(_8492).Load<uint>(_8496 * 4 + 0), heap_bab(_8492).Load<uint>((_8496 + 1u) * 4 + 0)));
            uint _8510 = asuint(asfloat(table_lists.Load<uint>((_710 >> 2u) * 4 + 0)));
            bool _8512 = (_8510 >> 31u) != 0u;
            uint _8515 = _8512 ? (_8510 << 4u) : 0u;
            uint _8516 = min((_8512 ? HEAP_VIEW_SLOT : _8510), NULL_SLOT);
            uint _8521 = min((_8515 + 416u), 2147483584u) >> 2u;
            float4 _8531 = asfloat(uint4(heap_bab(_8516).Load<uint>(_8521 * 4 + 0), heap_bab(_8516).Load<uint>((_8521 + 1u) * 4 + 0), _235, heap_bab(_8516).Load<uint>((_8521 + 3u) * 4 + 0)));
            float _8532 = _8531.x;
            float _8533 = _8531.y;
            float _8534 = _8531.w;
            uint _8537 = min((_8515 + 432u), 2147483584u) >> 2u;
            float4 _8547 = asfloat(uint4(heap_bab(_8516).Load<uint>(_8537 * 4 + 0), heap_bab(_8516).Load<uint>((_8537 + 1u) * 4 + 0), _235, heap_bab(_8516).Load<uint>((_8537 + 3u) * 4 + 0)));
            uint _8553 = min((_8515 + 448u), 2147483584u) >> 2u;
            float4 _8563 = asfloat(uint4(heap_bab(_8516).Load<uint>(_8553 * 4 + 0), heap_bab(_8516).Load<uint>((_8553 + 1u) * 4 + 0), _235, heap_bab(_8516).Load<uint>((_8553 + 3u) * 4 + 0)));
            uint _8570 = min((_8515 + 464u), 2147483584u) >> 2u;
            float4 _8580 = asfloat(uint4(heap_bab(_8516).Load<uint>(_8570 * 4 + 0), heap_bab(_8516).Load<uint>((_8570 + 1u) * 4 + 0), _235, heap_bab(_8516).Load<uint>((_8570 + 3u) * 4 + 0)));
            uint _8585 = 4u + _8453;
            float _8592 = asfloat(heap_bab(_8444).Load<uint>((min(((_8585 < _8453) ? 4u : _8585), 2147483584u) >> 2u) * 4 + 0));
            float _8593 = asfloat((_8456 || (0.0f > _8454)) ? _8479 : ((_8366 > _1285) ? asuint(((_8368 & 2147483647u) == 0u) ? asfloat(_8368) : min(_8366, _402)) : _403));
            precise float _8597 = _737 + mad(_8593, _577, _915);
            precise float _8598 = _738 + mad(_8593, _578, _919);
            precise float _8599 = _739 + mad(_8593, _579, _910);
            precise float _8600 = _8534 * _8597;
            bool _8602 = _8597 == 0.0f;
            precise float _8605 = _8532 * _8597;
            precise float _8609 = _8533 * _8597;
            float _8613 = asfloat(_8351);
            precise float _8614 = _8592 * _8613;
            bool _8615 = _8592 == 0.0f;
            float _8618 = (_8615 || (_8613 == 0.0f)) ? 0.0f : _8614;
            float _8619 = asfloat(_8352);
            precise float _8620 = _8592 * _8619;
            float _8623 = (_8615 || (_8619 == 0.0f)) ? 0.0f : _8620;
            precise float _8680 = _8580.w + mad(_8563.w, _8599, mad(_8547.w, _8598, ((_8534 == 0.0f) || _8602) ? 0.0f : _8600));
            precise float _8701 = _8580.y + mad(_8563.y, _8599, mad(_8547.y, _8598, ((_8533 == 0.0f) || _8602) ? 0.0f : _8609));
            precise float _8702 = 1.0f / _8680;
            float _8705 = saturate(mad(asfloat(_1283), _8503.x, _8503.y));
            uint _8706 = asuint(_8705);
            precise float _8707 = _8580.x + mad(_8563.x, _8599, mad(_8547.x, _8598, ((_8532 == 0.0f) || _8602) ? 0.0f : _8605));
            float _8708 = asfloat(_8361 ? _7934 : _8351);
            precise float _8709 = _8592 * _8708;
            float _8713 = asfloat(_8361 ? _7932 : _8353);
            precise float _8714 = _8592 * _8713;
            precise float _8718 = 1.0f / (max(1.0f, asfloat(_7945)));
            float _8725 = max(0.0500000007450580596923828125f, _8705);
            float _8726 = asfloat(_8361 ? _7933 : _8352);
            precise float _8727 = _8592 * _8726;
            float _8731 = asfloat(_8353);
            precise float _8732 = _8592 * _8731;
            float _8735 = (_8615 || (_8731 == 0.0f)) ? 0.0f : _8732;
            precise float _8736 = _8707 * _8702;
            bool _8738 = _8702 == 0.0f;
            precise float _8741 = _8701 * _8702;
            float _8745 = asfloat(_8361 ? asuint(saturate((_8112 || (_8068 == 0.0f)) ? 0.0f : _8118)) : _8356);
            precise float _8746 = _8725 * _8745;
            bool _8747 = _8725 == 0.0f;
            float _8751 = asfloat(_8361 ? asuint(saturate((_8112 || (_8074 == 0.0f)) ? 0.0f : _8142)) : _8349);
            precise float _8752 = _8725 * _8751;
            float _8756 = asfloat(_8361 ? asuint(saturate((_8112 || (_8072 == 0.0f)) ? 0.0f : _8136)) : _8350);
            precise float _8757 = _8725 * _8756;
            precise float _8761 = _8454 * _8718;
            heap_rwtex2d(min(asuint(asfloat(table_lists.Load<uint>((min((((_96 + 512u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT))[uint2(_397, _396)] = float4(_8618, _8623, _8735, 0.0f);
            heap_rwtex2d(min(asuint(asfloat(table_lists.Load<uint>((min((((_96 + 448u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT))[uint2(_397, _396)] = float4((_8615 || (_8708 == 0.0f)) ? 0.0f : _8709, (_8615 || (_8726 == 0.0f)) ? 0.0f : _8727, (_8615 || (_8713 == 0.0f)) ? 0.0f : _8714, 0.0f);
            float _8772 = asfloat(_8434);
            float _8773 = asfloat(_8433);
            float _8774 = asfloat(_8432);
            heap_rwtex2d(min(asuint(asfloat(table_lists.Load<uint>((min((((_96 + 320u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT))[uint2(_397, _396)] = float4(_8772, _8773, _8774, 0.0f);
            heap_rwtex2d(min(asuint(asfloat(table_lists.Load<uint>((min((((_96 + 288u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT))[uint2(_397, _396)] = float4((_8747 || (_8745 == 0.0f)) ? 0.0f : _8746, (_8747 || (_8756 == 0.0f)) ? 0.0f : _8757, (_8747 || (_8751 == 0.0f)) ? 0.0f : _8752, 0.0f);
            heap_rwtex2d(min(asuint(asfloat(table_lists.Load<uint>((min((((_96 + 480u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT))[uint2(_397, _396)] = float4(mad(0.5f, ((_8707 == 0.0f) || _8738) ? 0.0f : _8736, _8470), mad(-0.5f, ((_8701 == 0.0f) || _8738) ? 0.0f : _8741, _8471), asfloat(_8479), ((_8454 == 0.0f) || (_8718 == 0.0f)) ? 0.0f : _8761);
            uint _8796 = min(asuint(asfloat(table_lists.Load<uint>((min((((_96 + 416u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT);
            precise float _8807 = 0.7153999805450439453125f * _8623;
            float _8829 = (((_8434 | _8433) & 2147483647u) == 0u) ? asfloat(_8434 & _8433) : max(_8772, _8773);
            uint _8831 = asuint(_8829);
            float4 rmw0 = heap_rwtex2d(_8466)[uint2(_397, _396)];
            heap_rwtex2d(_8466)[uint2(_397, _396)] = float4(max(9.9999999747524270787835121154785e-07f, asfloat(_7929)), rmw0.yzw);
            float4 _8844 = heap_rwtex2d(_8796)[uint2(_397, _396)];
            heap_rwtex2d(_8796)[uint2(_397, _396)] = float4(mad(_8844.x, (((_8831 | _8432) & 2147483647u) == 0u) ? asfloat(_8831 & _8432) : max(_8829, _8774), mad(0.07209999859333038330078125f, _8735, mad(0.2125000059604644775390625f, _8618, (_8623 == 0.0f) ? 0.0f : _8807))), _8844.yzw);
            heap_rwtex2d(min(asuint(asfloat(table_lists.Load<uint>((min((((_96 + 544u) >> 5u) << 2u), 2147483584u) >> 2u) * 4 + 0))), NULL_SLOT))[uint2(_397, _396)] = 0.0f.xxxx;
            return;
        }
    }
}

[numthreads(8, 4, 1)]
void main(SPIRV_Cross_Input stage_input)
{
    gl_WorkGroupID = stage_input.gl_WorkGroupID;
    gl_LocalInvocationID = stage_input.gl_LocalInvocationID;
    comp_main();
}
