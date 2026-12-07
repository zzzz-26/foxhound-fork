// c3f65a5eb6b8cbb3, pixel, drawn with vertex program 022926508d7aa8ba (the translation's).
// It sorts items (one item per instance; what kind of item is not read here) into 32 depth slices per cell of a
// 2-D grid, as bits: the pixel is a cell, its x and y (0x48, 0x4c) the address of the views it writes and,
// over the grid's size, the cell's corner rays.
//
// What it reads. User data dword 8 is table A, dword 9 table B (ud[2].x, .y). The instance's index TEXCOORD3
// (flat, 0x44) selects its record in the buffer at B +0 (s[40:43], 0x30; 136 bytes a record in the translation):
// dword 3 (0x58), whose bits 0-8 are the item's number n; dwords 32 and 33 (0x60), the item's depth range;
// three rows of 3 dwords at 0, 16, 32 and four of 4 at 48, 64, 80, 96 (0x150-0x180), which the box test reads. The constant view
// at A +0xc80 (s[36:39], 0x28) holds per item 9 rows of 16 bytes from row 9n: row 9n+3 (0x84; .x bits 16-31 an
// f16 tested against 0 at 0xd8, .w bits 0-1 the item's type (0xbc) and bit 2 its test (0x190)), rows 9n+2, 7,
// 8, 9, 10 (0x720-0x744); and at dwords 0, 1 the grid's size (0x188) and 4, 5 the depth range of the slices
// (0xa4). The view at B +0x20 (s[44:47], 0x8c): dword 0x34 (0x9c) and the rows at 0x10, 0x1c, 0x28 that make
// the cell's corner rays (0x198-0x1a8, 0x22c-0x270). The texture at A +0x6c0 (0x3c), its .y at the cell (0x7c):
// the far end of the cell's slices, clamped by dword 0x34 and dword 5 (0xb0 v_med3_f32).
//
// What it writes. No target (0x179c exp null). Image atomics OR: the 3-D view at B +0x60 (s[12:19], 0x274) at
// the cell and layer 6i + (n >> 5) the bit n & 31 (0xbdc), at layer 6i + 5 the bit n >> 5 (0xbe8); the 2-D view
// at B +0x80 (s[28:35], 0x284) at the cell the bit i (0xbf4); for an item of type 1 whose row 9n+10 is all
// zeros (0x7c8-0x804) and that passes the second test (0xb28-0xb9c), the 2-D view at B +0x40 (s[20:27], 0x27c)
// the bit i (0xc14). i is the slice. Each is made where the slice passes the item's test: with bit 2 clear, one
// on rows 9n+2 and 9n+7 to 9n+10 (0x984-0xa88); with it set, one on the record's box (0xa90-0xb24), then the
// second.
//
// The code. Two copies of one body (the console's own: type 0 at 0xc8-0xc38, any other type at 0xc3c-0x1798;
// type 0 also needs the f16 not 0, 0xd8-0xe4). Each takes the slices from s = the cell's depth less dword 4 and
// the item's depth range (0xec-0x138): start = uint(min(31, 32 * saturate((near - d4) / s))), end = uint(min(31,
// 32 * saturate((min(depth, far) - d4) / s))), and runs only where start <= end (0x13c, 0xc9c) and the item's
// near depth is below the cell's (0xc4, 0xc44).
//
// The loops. Each copy loops over the slices i = start .. end (type 0: 0x838-0xc34, entered at 0x840 by the
// branch at 0x830; other types: 0x1398-0x1794, entered at 0x13a0 by the branch at 0x1394). The console's exit is
// the one exit: i + 1 > end (0xc28, 0x1788 v_cmpx_gt_u32; the lane leaves the loop's EXEC, 0xc30, 0x1790).
// end is not written in the loop. start and end are integers 0 to 31 whatever the data: saturate makes 0 to 1
// (a NaN 0), times 32 0 to 32, min with 31 (0x124-0x12c, 0xc84-0xc8c) 0 to 31, the conversion an integer (0x134,
// 0x138, 0xc94, 0xc98). So each loop makes end - start + 1 passes, 32 at most, and ends for any buffer,
// texture or constant (a null view's zeros too). No other loop. The translator's guard (a counter against 128
// that discards the pixel, in the present translation) is not in this file.
//
// Made from: the translation saved by a build whose translator had no guard, decompiled.
// The present translation is that
// code with the guard and with three table words and two t253 shifts read again in each copy.
// The bindings and the signature are restored, Saturate is saturate, vector
// loads are one LoadN. Names are the decompile's.
//
// The interface is the translation's (README "The one rule"): user data b0 space0, 12 dwords; t252 and t253
// space1; views from the heap typed as the translation's handles. The signature is the translation's: SV_Position
// (register 0, xyzw, x and y read, noperspective), TEXCOORD3 (register 1, x, uint, nointerpolation); no outputs.
//
// Wave operations: none, in the listing (no first-lane read, ballot, DPP or group-shared access) and in the
// translation.
//
// Reads:
// - the tables' lists (t252): no bound on their offset, ((ud + K) >> 5) << 2 being below 2^29;
// - the slots of B +0x60, +0x80 and +0x40 are read once, before each copy's loop (the console's s_load_dwordx8 at
//   0x274-0x284 and 0xdd8-0xde8, before its loop), not on every slice that hits; each keeps min(word, 999999);
// - the index into t253 keeps min(word, 2097151), after which its second bound (2147483584) never applies.
//
// Float forms: the host's plain form where the form shows the two give the same value:
// - 4 v_min_f32 with 31 (0x124, 0x12c, 0xc84, 0xc8c): the select for two zeros tests 31's bits or'ed with the
//   value's, never a zero; min(31, x);
// - 4 v_mul_legacy_f32 by 32 (0x114, 0x11c, 0xc74, 0xc7c) of a saturate, finite: only the sign of a zero
//   differs, and the one reader is min(31, x) then the conversion to an integer, which gives 0 for either; 32 * x;
// - 6 v_max_f32 of 0 and x (0xb3c, 0xb60, 0xb78, 0x169c, 0x16c0, 0x16d8): +0 for +-0 and a NaN, x above 0, +0
//   below; max_zero(x).
//
// Kept as the translation has it, with the reason:
// - the offsets through B +0 and B +0x20, base + k with its wrap test and min(x, 2147483584): base is the
//   view's t253 shift or, for a constant view, its list word << 4, which the listing does not bound, and at
//   B +0 k is TEXCOORD3 * 136 plus the field, the index not bounded either; the constant view A +0xc80's
//   offsets min(base + row, 2147483584), base its list word << 4;
// - x of the image atomics' address, min(x, 2147483584): x is the cell's position, which the listing takes from
//   the rasterizer and does not bound;
// - every other legacy multiply, min/max select and median: an operand is a title constant or a value made from
//   one, which the listing does not show finite, or not 0 where the other is infinite or NaN, and the sign of a
//   zero is not shown unread.
//
// Not established:
// - The decompile is taken to compute what the translation computes (dxil-spirv and SPIRV-Cross); the results
//   were not compared with the translation's or the console's by running either. The compiled atomics and loads
//   match in number those of the translation without the guard but for one atomic, its slot's read and the
//   second test that feeds only it: 0xc14's in the copy for type 0, where its condition (type 1, 0x1c0 and
//   0x804) cannot hold; the compiler drops it (8 atomics and 90 loads there, 7 and 89 here; the present
//   translation reads 10 more, its repeated table words and shifts).
// - The t253 shift is taken to be 0, 4, 8 or 12 as the README states.
// - v_rcp_f32, v_rsq_f32, v_sqrt_f32 and the conversions are the host's, which may differ from the console's in
//   the last bits and out of range; the console's fused multiply-adds are mad, which the host may round as a
//   multiply and an add.
// - What the items are (lights, volumes, decals) and what the two tests stand for is not read here.

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[3]; };   // ud[2].x table A (dword 8), .y table B (dword 9)

ByteAddressBuffer _27 : register(t252, space1);   // the tables' lists of view slots
ByteAddressBuffer _31 : register(t253, space1);   // per slot, the raw view's shift

ByteAddressBuffer heap_bab(uint i) { ByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }
Texture2D<float4> heap_tex2d(uint i) { Texture2D<float4> r = ResourceDescriptorHeap[i]; return r; }
// The translation's image atomics (atomicBinOp OR, its result not read) through the view at heap slot i.
void or_tex3d(uint i, uint3 c, uint v) { RWTexture3D<uint> t = ResourceDescriptorHeap[i]; uint o; InterlockedOr(t[c], v, o); }
void or_tex2d(uint i, uint2 c, uint v) { RWTexture2D<uint> t = ResourceDescriptorHeap[i]; uint o; InterlockedOr(t[c], v, o); }

// The console's v_max_f32 of 0 and x as the translation gives it: +0 for +-0 and a NaN, x above 0.
float max_zero(float x) { return x > 0.0f ? x : 0.0f; }

static float4 gl_FragCoord;
static uint TEXCOORD_3;

// The translation's signature: SV_Position (register 0, xyzw, x and y read, noperspective), TEXCOORD3 (register
// 1, x, uint, nointerpolation); no outputs.
struct SPIRV_Cross_Input
{
    noperspective float4 gl_FragCoord : SV_Position;
    nointerpolation uint TEXCOORD_3 : TEXCOORD3;
};

uint spvPackHalf2x16(float2 value)
{
    uint2 Packed = f32tof16(value);
    return Packed.x | (Packed.y << 16);
}

float2 spvUnpackHalf2x16(uint value)
{
    return f16tof32(uint2(value & 0xffff, value >> 16));
}

void frag_main()
{
    uint4 _54 = ud[2];
    uint _55 = _54.y;
    uint _57 = uint(gl_FragCoord.y);
    uint _58 = uint(gl_FragCoord.x);
    uint _59 = TEXCOORD_3 * 136u;
    uint _61 = _59 + 12u;
    uint _74 = asuint(asfloat(_27.Load<uint>((((_55 >> 5u) << 2u) >> 2u) * 4 + 0)));
    bool _78 = (_74 >> 31u) != 0u;
    uint _92 = _78 ? (_74 << 4u) : asuint(asfloat(_31.Load<uint>(((min(_74, 2097151u) << 2u) >> 2u) * 4 + 0)));
    uint _93 = _61 + _92;
    uint _96 = min((_78 ? HEAP_VIEW_SLOT : _74), NULL_SLOT);
    uint _105 = asuint(asfloat(heap_bab(_96).Load<uint>((min(((_93 < _92) ? _61 : _93), 2147483584u) >> 2u) * 4 + 0)));
    uint _106 = _59 + 128u;
    uint _108 = _106 + _92;
    uint _112 = min(((_108 < _92) ? _106 : _108), 2147483584u) >> 2u;
    float2 _121 = asfloat(heap_bab(_96).Load2(_112 * 4));
    float _122 = _121.x;
    uint _123 = asuint(_122);
    float _124 = _121.y;
    uint _125 = asuint(_124);
    uint _126 = 511u & _105;
    uint _131 = ((_126 << 8u) >> 8u) * 9u;
    uint _134 = _54.x;
    float4 _149 = heap_tex2d(min(asuint(asfloat(_27.Load<uint>(((((_134 + 1728u) >> 5u) << 2u) >> 2u) * 4 + 0))), NULL_SLOT)).Load(int3(uint2(_58, _57), 0u));
    float _151 = _149.y;
    uint _153 = (_131 + 3u) * 16u;
    uint _164 = asuint(asfloat(_27.Load<uint>(((((_134 + 3200u) >> 5u) << 2u) >> 2u) * 4 + 0)));
    bool _166 = (_164 >> 31u) != 0u;
    uint _169 = _166 ? (_164 << 4u) : 0u;
    uint _170 = min((_166 ? HEAP_VIEW_SLOT : _164), NULL_SLOT);
    uint _189 = asuint(asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_153 + 12u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0)));
    uint _199 = asuint(asfloat(_27.Load<uint>(((((_55 + 32u) >> 5u) << 2u) >> 2u) * 4 + 0)));
    bool _201 = (_199 >> 31u) != 0u;
    uint _204 = min((_201 ? HEAP_VIEW_SLOT : _199), NULL_SLOT);
    uint _214 = _201 ? (_199 << 4u) : asuint(asfloat(_31.Load<uint>(((min(_199, 2097151u) << 2u) >> 2u) * 4 + 0)));
    uint _215 = 52u + _214;
    float _223 = asfloat(heap_bab(_204).Load<uint>((min(((_215 < _214) ? 52u : _215), 2147483584u) >> 2u) * 4 + 0));
    uint _227 = min((_169 + 16u), 2147483584u) >> 2u;
    float2 _234 = asfloat(heap_bab(_170).Load2(_227 * 4));
    float _235 = _234.x;
    float _236 = _234.y;
    float _238 = min(_151, _223);
    float _253 = ((((asuint(_151) & 2147483647u) > 2139095040u) || ((asuint(_223) & 2147483647u) > 2139095040u)) || ((asuint(_236) & 2147483647u) > 2139095040u)) ? min(_238, _236) : max(_238, min(max(_151, _223), _236));
    uint _254 = asuint(_253);
    uint _255 = _189 & 3u;
    bool _256 = _122 < _253;
    bool _257 = 0u == _255;
    uint _1967;
    uint _1968;
    uint _1969;
    uint _1970;
    uint _1971;
    uint _1972;
    uint _1973;
    uint _1974;
    uint _1975;
    if (_257)
    {
        bool _263 = 0.0f != spvUnpackHalf2x16((asuint(asfloat(heap_bab(_170).Load<uint>((min((_169 + (_153 & 4294967292u)), 2147483584u) >> 2u) * 4 + 0))) >> 16u) & 65535u).x;
        uint _3656;
        uint _3658;
        uint _3660;
        uint _3662;
        uint _3664;
        uint _3666;
        uint _3668;
        uint _3670;
        uint _3672;
        if (_256 ? (!_263) : true)
        {
            _3656 = _131;
            _3658 = _254;
            _3660 = _105;
            _3662 = _126;
            _3664 = _255;
            _3666 = _189;
            _3668 = TEXCOORD_3;
            _3670 = _123;
            _3672 = _125;
        }
        else
        {
            precise float _268 = _253 - _235;
            uint _270 = _254 | _125;
            precise float _275 = _122 - _235;
            precise float _276 = 1.0f / _268;
            precise float _278 = (((_270 & 2147483647u) == 0u) ? asfloat(_270) : min(_253, _124)) - _235;
            precise float _279 = _278 * _276;
            bool _281 = _276 == 0.0f;
            float _284 = saturate(((_278 == 0.0f) || _281) ? 0.0f : _279);
            precise float _285 = _276 * _275;
            float _289 = saturate((_281 || (_275 == 0.0f)) ? 0.0f : _285);
            precise float _290 = 32.0f * _284;
            float _293 = _290;
            precise float _295 = 32.0f * _289;
            float _297 = _295;
            uint _313 = uint(min(31.0f, _293));
            uint _314 = uint(min(31.0f, _297));
            uint _3655;
            uint _3657;
            uint _3659;
            uint _3661;
            uint _3663;
            uint _3665;
            uint _3667;
            uint _3669;
            uint _3671;
            if (_314 <= _313)
            {
                uint slot_b60 = min(asuint(asfloat(_27.Load<uint>(((((_55 + 96u) >> 5u) << 2u) >> 2u) * 4 + 0))), NULL_SLOT);
                uint slot_b80 = min(asuint(asfloat(_27.Load<uint>(((((_55 + 128u) >> 5u) << 2u) >> 2u) * 4 + 0))), NULL_SLOT);
                uint slot_b40 = min(asuint(asfloat(_27.Load<uint>(((((_55 + 64u) >> 5u) << 2u) >> 2u) * 4 + 0))), NULL_SLOT);
                uint _316 = _59 + _92;
                uint _320 = min(((_316 < _92) ? _59 : _316), 2147483584u) >> 2u;
                float3 _332 = asfloat(heap_bab(_96).Load3(_320 * 4));
                float _333 = _332.x;
                float _334 = _332.y;
                float _335 = _332.z;
                uint _336 = _59 + 16u;
                uint _337 = _336 + _92;
                uint _341 = min(((_337 < _92) ? _336 : _337), 2147483584u) >> 2u;
                float3 _351 = asfloat(heap_bab(_96).Load3(_341 * 4));
                float _352 = _351.x;
                float _353 = _351.y;
                float _354 = _351.z;
                uint _355 = _59 + 32u;
                uint _356 = _355 + _92;
                uint _360 = min(((_356 < _92) ? _355 : _356), 2147483584u) >> 2u;
                float3 _370 = asfloat(heap_bab(_96).Load3(_360 * 4));
                float _371 = _370.x;
                float _372 = _370.y;
                float _373 = _370.z;
                uint _374 = _59 + 48u;
                uint _376 = _374 + _92;
                uint _380 = min(((_376 < _92) ? _374 : _376), 2147483584u) >> 2u;
                float4 _393 = asfloat(heap_bab(_96).Load4(_380 * 4));
                float _394 = _393.x;
                float _395 = _393.y;
                float _396 = _393.z;
                float _397 = _393.w;
                uint _398 = _59 + 96u;
                uint _400 = _398 + _92;
                uint _404 = min(((_400 < _92) ? _398 : _400), 2147483584u) >> 2u;
                float4 _417 = asfloat(heap_bab(_96).Load4(_404 * 4));
                float _418 = _417.x;
                float _419 = _417.y;
                float _420 = _417.z;
                float _421 = _417.w;
                uint _422 = _59 + 64u;
                uint _424 = _422 + _92;
                uint _428 = min(((_424 < _92) ? _422 : _424), 2147483584u) >> 2u;
                float4 _441 = asfloat(heap_bab(_96).Load4(_428 * 4));
                float _442 = _441.x;
                float _443 = _441.y;
                float _444 = _441.z;
                float _445 = _441.w;
                uint _446 = _59 + 80u;
                uint _448 = _446 + _92;
                uint _452 = min(((_448 < _92) ? _446 : _448), 2147483584u) >> 2u;
                float4 _465 = asfloat(heap_bab(_96).Load4(_452 * 4));
                float _466 = _465.x;
                float _467 = _465.y;
                float _468 = _465.z;
                float _469 = _465.w;
                uint _471 = min(_169, 2147483584u) >> 2u;
                float2 _478 = asfloat(heap_bab(_170).Load2(_471 * 4));
                uint _483 = 16u + _214;
                float _490 = asfloat(heap_bab(_204).Load<uint>((min(((_483 < _214) ? 16u : _483), 2147483584u) >> 2u) * 4 + 0));
                uint _491 = 20u + _214;
                float _499 = asfloat(heap_bab(_204).Load<uint>((min(((_491 < _214) ? 20u : _491), 2147483584u) >> 2u) * 4 + 0));
                uint _500 = 24u + _214;
                float _508 = asfloat(heap_bab(_204).Load<uint>((min(((_500 < _214) ? 24u : _500), 2147483584u) >> 2u) * 4 + 0));
                uint _509 = 28u + _214;
                float _517 = asfloat(heap_bab(_204).Load<uint>((min(((_509 < _214) ? 28u : _509), 2147483584u) >> 2u) * 4 + 0));
                uint _518 = 40u + _214;
                float _526 = asfloat(heap_bab(_204).Load<uint>((min(((_518 < _214) ? 40u : _518), 2147483584u) >> 2u) * 4 + 0));
                uint _527 = 44u + _214;
                float _535 = asfloat(heap_bab(_204).Load<uint>((min(((_527 < _214) ? 44u : _527), 2147483584u) >> 2u) * 4 + 0));
                uint _536 = 48u + _214;
                float _543 = asfloat(heap_bab(_204).Load<uint>((min(((_536 < _214) ? 48u : _536), 2147483584u) >> 2u) * 4 + 0));
                uint _544 = 32u + _214;
                float _551 = asfloat(heap_bab(_204).Load<uint>((min(((_544 < _214) ? 32u : _544), 2147483584u) >> 2u) * 4 + 0));
                uint _552 = 36u + _214;
                float _560 = asfloat(heap_bab(_204).Load<uint>((min(((_552 < _214) ? 36u : _552), 2147483584u) >> 2u) * 4 + 0));
                float _561 = float(_57);
                bool _562 = 0u == ((_189 >> 2u) & 1u);
                float _563 = float(_58);
                bool _564 = 1u == _255;
                precise float _567 = 1.0f + _561;
                precise float _569 = 1.0f + _563;
                uint _574 = _126 >> 5u;
                uint _576 = 1u << (_105 & 31u);
                precise float _577 = 1.0f / _478.y;
                precise float _578 = 1.0f / _478.x;
                precise float _579 = _561 * _577;
                bool _581 = _577 == 0.0f;
                precise float _584 = _567 * _577;
                precise float _588 = _563 * _578;
                bool _590 = _578 == 0.0f;
                precise float _593 = _569 * _578;
                float _597 = mad(((_561 == 0.0f) || _581) ? 0.0f : _579, -2.0f, 1.0f);
                float _599 = mad(((_567 == 0.0f) || _581) ? 0.0f : _584, -2.0f, 1.0f);
                float _600 = mad(((_563 == 0.0f) || _590) ? 0.0f : _588, 2.0f, -1.0f);
                float _603 = mad(((_569 == 0.0f) || _590) ? 0.0f : _593, 2.0f, -1.0f);
                float _610 = mad(_490, _600, mad(_597, _499, _508));
                float _612 = mad(_517, _600, mad(_597, _551, _560));
                float _613 = mad(_526, _600, mad(_597, _535, _543));
                float _615 = mad(_490, _603, mad(_599, _499, _508));
                float _617 = mad(_526, _603, mad(_599, _535, _543));
                float _618 = mad(_517, _603, mad(_599, _551, _560));
                precise float _619 = _353 * _353;
                bool _620 = _353 == 0.0f;
                precise float _622 = _372 * _372;
                bool _623 = _372 == 0.0f;
                precise float _625 = 1.0f + _419;
                precise float _626 = 1.0f + _418;
                precise float _627 = 1.0f - _419;
                precise float _628 = 1.0f - _418;
                precise float _630 = _625 * _442;
                bool _631 = _625 == 0.0f;
                bool _632 = _442 == 0.0f;
                precise float _635 = _626 - _421;
                precise float _636 = _625 * _443;
                bool _637 = _443 == 0.0f;
                precise float _640 = _626 + _421;
                precise float _641 = _625 * _444;
                bool _642 = _444 == 0.0f;
                precise float _645 = _627 * _442;
                bool _646 = _627 == 0.0f;
                precise float _649 = _635 * _394;
                bool _650 = _635 == 0.0f;
                bool _651 = _394 == 0.0f;
                precise float _654 = _635 * _395;
                bool _655 = _395 == 0.0f;
                precise float _658 = _640 * _395;
                bool _659 = _640 == 0.0f;
                float _661 = (_659 || _655) ? 0.0f : _658;
                precise float _662 = (-0.0f) - ((_631 || _632) ? 0.0f : _630);
                precise float _665 = (-0.0f) - ((_631 || _637) ? 0.0f : _636);
                precise float _667 = _635 * _396;
                bool _668 = _396 == 0.0f;
                precise float _671 = (-0.0f) - ((_631 || _642) ? 0.0f : _641);
                precise float _673 = _640 * _394;
                float _675 = (_659 || _651) ? 0.0f : _673;
                precise float _676 = _640 * _396;
                float _678 = (_659 || _668) ? 0.0f : _676;
                precise float _680 = (-0.0f) - _661;
                precise float _682 = (-0.0f) - _625;
                precise float _683 = (-0.0f) - ((_650 || _651) ? 0.0f : _649);
                precise float _687 = (-0.0f) - _675;
                precise float _689 = (-0.0f) - _678;
                precise float _691 = (-0.0f) - ((_650 || _655) ? 0.0f : _654);
                precise float _693 = (-0.0f) - ((_650 || _668) ? 0.0f : _667);
                precise float _695 = _628 - _421;
                precise float _696 = _628 + _421;
                precise float _697 = _627 * _443;
                precise float _700 = _627 * _444;
                precise float _703 = 1.0f - _420;
                precise float _704 = (-0.0f) - ((_646 || _632) ? 0.0f : _645);
                precise float _706 = _695 * _394;
                bool _707 = _695 == 0.0f;
                precise float _710 = (-0.0f) - ((_646 || _637) ? 0.0f : _697);
                precise float _712 = _695 * _395;
                precise float _715 = _695 * _396;
                precise float _718 = (-0.0f) - ((_646 || _642) ? 0.0f : _700);
                precise float _720 = _696 * _394;
                bool _721 = _696 == 0.0f;
                float _723 = (_721 || _651) ? 0.0f : _720;
                precise float _724 = _696 * _395;
                float _726 = (_721 || _655) ? 0.0f : _724;
                precise float _727 = _696 * _396;
                float _729 = (_721 || _668) ? 0.0f : _727;
                precise float _730 = 1.0f + _420;
                precise float _735 = (-0.0f) - _723;
                precise float _737 = (-0.0f) - _726;
                precise float _739 = (-0.0f) - _729;
                precise float _741 = (-0.0f) - _627;
                precise float _742 = (-0.0f) - ((_707 || _651) ? 0.0f : _706);
                precise float _744 = (-0.0f) - _730;
                precise float _756 = (-0.0f) - _703;
                precise float _758 = mad(_744, _466, mad(_627, _442, _723)) + _397;
                precise float _759 = mad(_744, _467, mad(_627, _443, _726)) + _445;
                precise float _760 = mad(_744, _466, mad(_627, _442, _735)) + _397;
                precise float _761 = (-0.0f) - ((_707 || _655) ? 0.0f : _712);
                precise float _764 = mad(_744, _467, mad(_627, _443, _737)) + _445;
                precise float _765 = (-0.0f) - ((_707 || _668) ? 0.0f : _715);
                precise float _767 = mad(_744, _468, mad(_627, _444, _739)) + _469;
                float _768 = rsqrt(mad(_354, _354, mad(_352, _352, _620 ? 0.0f : _619)));
                float _773 = rsqrt(mad(_373, _373, mad(_371, _371, _623 ? 0.0f : _622)));
                precise float _780 = mad(_703, _466, mad(_682, _442, _683)) + _397;
                precise float _782 = mad(_703, _467, mad(_682, _443, _691)) + _445;
                precise float _784 = mad(_756, _466, mad(_695, _394, _704)) + _397;
                precise float _785 = mad(_744, _468, mad(_627, _444, _729)) + _469;
                precise float _786 = mad(_756, _466, mad(_741, _442, _742)) + _397;
                precise float _788 = mad(_703, _466, mad(_635, _394, _662)) + _397;
                precise float _789 = mad(_703, _467, mad(_635, _395, _665)) + _445;
                precise float _790 = mad(_730, _466, mad(_625, _442, _675)) + _397;
                precise float _791 = mad(_730, _466, mad(_625, _442, _687)) + _397;
                precise float _792 = _773 * _371;
                bool _793 = _773 == 0.0f;
                float _796 = (_793 || (_371 == 0.0f)) ? 0.0f : _792;
                precise float _797 = _773 * _372;
                float _799 = (_793 || _623) ? 0.0f : _797;
                precise float _800 = mad(_730, _467, mad(_625, _443, _661)) + _445;
                precise float _801 = _773 * _373;
                float _804 = (_793 || (_373 == 0.0f)) ? 0.0f : _801;
                precise float _805 = mad(_730, _467, mad(_625, _443, _680)) + _445;
                precise float _806 = mad(_756, _467, mad(_695, _395, _710)) + _445;
                precise float _807 = mad(_756, _467, mad(_741, _443, _761)) + _445;
                precise float _808 = _768 * _352;
                bool _809 = _768 == 0.0f;
                float _812 = (_809 || (_352 == 0.0f)) ? 0.0f : _808;
                precise float _814 = mad(_730, _468, mad(_625, _444, _689)) + _469;
                precise float _815 = mad(_703, _468, mad(_682, _444, _693)) + _469;
                precise float _816 = mad(_703, _468, mad(_635, _396, _671)) + _469;
                precise float _817 = mad(_756, _468, mad(_741, _444, _765)) + _469;
                precise float _818 = _768 * _353;
                float _820 = (_809 || _620) ? 0.0f : _818;
                precise float _822 = mad(_730, _468, mad(_625, _444, _678)) + _469;
                precise float _823 = mad(_756, _468, mad(_695, _396, _718)) + _469;
                precise float _824 = _768 * _354;
                float _827 = (_809 || (_354 == 0.0f)) ? 0.0f : _824;
                precise float _828 = _804 * _812;
                precise float _833 = _789 - _334;
                precise float _834 = _807 - _334;
                precise float _835 = _816 - _335;
                precise float _836 = _784 - _333;
                precise float _837 = _806 - _334;
                precise float _838 = _799 * _827;
                bool _839 = _799 == 0.0f;
                precise float _843 = _800 - _334;
                precise float _844 = _767 - _335;
                precise float _845 = (-0.0f) - (((_804 == 0.0f) || (_812 == 0.0f)) ? 0.0f : _828);
                float _846 = mad(_796, _827, _845);
                precise float _847 = _764 - _334;
                precise float _848 = _788 - _333;
                precise float _849 = _833 * _820;
                bool _850 = _833 == 0.0f;
                bool _851 = _820 == 0.0f;
                precise float _854 = _833 * _799;
                precise float _857 = _823 - _335;
                precise float _858 = _796 * _820;
                precise float _862 = _790 - _333;
                precise float _863 = _822 - _335;
                precise float _864 = _759 - _334;
                precise float _865 = _785 - _335;
                precise float _866 = _843 * _820;
                bool _867 = _843 == 0.0f;
                precise float _870 = _760 - _333;
                precise float _871 = (-0.0f) - ((_839 || (_827 == 0.0f)) ? 0.0f : _838);
                float _872 = mad(_804, _820, _871);
                precise float _873 = _843 * _799;
                precise float _876 = _846 * _846;
                bool _877 = _846 == 0.0f;
                precise float _879 = _814 - _335;
                precise float _880 = _815 - _335;
                precise float _881 = _817 - _335;
                precise float _882 = _847 * _820;
                bool _883 = _847 == 0.0f;
                precise float _886 = _786 - _333;
                precise float _887 = _834 * _820;
                bool _888 = _834 == 0.0f;
                precise float _891 = _782 - _334;
                precise float _898 = _791 - _333;
                precise float _899 = _805 - _334;
                precise float _900 = (-0.0f) - (((_796 == 0.0f) || _851) ? 0.0f : _858);
                float _901 = mad(_799, _812, _900);
                precise float _903 = _837 * _820;
                bool _904 = _837 == 0.0f;
                precise float _907 = _758 - _333;
                precise float _908 = _899 * _820;
                bool _909 = _899 == 0.0f;
                precise float _912 = _780 - _333;
                precise float _913 = _891 * _820;
                bool _914 = _891 == 0.0f;
                precise float _917 = _864 * _820;
                bool _918 = _864 == 0.0f;
                float _921 = mad(_835, _827, mad(_848, _812, (_850 || _851) ? 0.0f : _849));
                uint _922 = asuint(_921);
                float _923 = mad(_863, _827, mad(_862, _812, (_867 || _851) ? 0.0f : _866));
                uint _924 = asuint(_923);
                float _925 = mad(_835, _804, mad(_848, _796, (_850 || _839) ? 0.0f : _854));
                uint _926 = asuint(_925);
                float _927 = mad(_863, _804, mad(_862, _796, (_867 || _839) ? 0.0f : _873));
                uint _928 = asuint(_927);
                float _929 = mad(_844, _827, mad(_870, _812, (_883 || _851) ? 0.0f : _882));
                uint _930 = asuint(_929);
                float _931 = mad(_881, _827, mad(_886, _812, (_888 || _851) ? 0.0f : _887));
                uint _932 = asuint(_931);
                uint _939 = _922 | _924;
                bool _941 = (_939 & 2147483647u) == 0u;
                float _943 = _941 ? asfloat(_939) : min(_921, _923);
                float _948 = _941 ? asfloat(_922 & _924) : max(_921, _923);
                uint _949 = asuint(_948);
                uint _951 = _926 | _928;
                bool _953 = (_951 & 2147483647u) == 0u;
                float _955 = _953 ? asfloat(_951) : min(_925, _927);
                float _960 = _953 ? asfloat(_926 & _928) : max(_925, _927);
                uint _961 = asuint(_960);
                uint _963 = _930 | _932;
                bool _965 = (_963 & 2147483647u) == 0u;
                float _967 = _965 ? asfloat(_963) : min(_929, _931);
                float _972 = _965 ? asfloat(_930 & _932) : max(_929, _931);
                uint _973 = asuint(_972);
                float _974 = rsqrt(mad(_901, _901, mad(_872, _872, _877 ? 0.0f : _876)));
                float _975 = mad(_857, _827, mad(_836, _812, (_904 || _851) ? 0.0f : _903));
                uint _976 = asuint(_975);
                float _977 = mad(_865, _827, mad(_907, _812, (_918 || _851) ? 0.0f : _917));
                uint _978 = asuint(_977);
                float _979 = mad(_879, _827, mad(_898, _812, (_909 || _851) ? 0.0f : _908));
                uint _980 = asuint(_979);
                float _981 = mad(_880, _827, mad(_912, _812, (_914 || _851) ? 0.0f : _913));
                uint _982 = asuint(_981);
                precise float _983 = _891 * _799;
                precise float _986 = _847 * _799;
                uint _990 = _976 | _978;
                bool _992 = (_990 & 2147483647u) == 0u;
                float _994 = _992 ? asfloat(_990) : min(_975, _977);
                uint _997 = asuint(_994) | asuint(_967);
                float _1001 = ((_997 & 2147483647u) == 0u) ? asfloat(_997) : min(_994, _967);
                precise float _1003 = _834 * _799;
                uint _1007 = _980 | _982;
                bool _1009 = (_1007 & 2147483647u) == 0u;
                float _1011 = _1009 ? asfloat(_1007) : min(_979, _981);
                precise float _1013 = _846 * _974;
                bool _1014 = _974 == 0.0f;
                float _1016 = (_877 || _1014) ? 0.0f : _1013;
                precise float _1017 = _872 * _974;
                float _1020 = ((_872 == 0.0f) || _1014) ? 0.0f : _1017;
                precise float _1021 = _837 * _799;
                precise float _1024 = _899 * _799;
                uint _1028 = asuint(_943) | asuint(_1011);
                float _1032 = ((_1028 & 2147483647u) == 0u) ? asfloat(_1028) : min(_943, _1011);
                uint _1035 = asuint(_1032) | asuint(_1001);
                precise float _1040 = _833 * _1016;
                bool _1041 = _1016 == 0.0f;
                precise float _1044 = _864 * _799;
                precise float _1051 = _891 * _1016;
                precise float _1054 = _847 * _1016;
                precise float _1061 = _864 * _1016;
                precise float _1064 = _834 * _1016;
                precise float _1067 = _901 * _974;
                float _1070 = ((_901 == 0.0f) || _1014) ? 0.0f : _1067;
                precise float _1071 = _837 * _1016;
                float _1075 = mad(_844, _804, mad(_870, _796, (_883 || _839) ? 0.0f : _986));
                uint _1076 = asuint(_1075);
                float _1078 = mad(_881, _804, mad(_886, _796, (_888 || _839) ? 0.0f : _1003));
                uint _1079 = asuint(_1078);
                float _1085 = _992 ? asfloat(_976 & _978) : max(_975, _977);
                uint _1087 = asuint(_1085);
                float _1093 = (((_1087 | _973) & 2147483647u) == 0u) ? asfloat(_1087 & _973) : max(_1085, _972);
                uint _1094 = asuint(_1093);
                float _1095 = mad(_857, _804, mad(_836, _796, (_904 || _839) ? 0.0f : _1021));
                uint _1096 = asuint(_1095);
                float _1097 = mad(_879, _804, mad(_898, _796, (_909 || _839) ? 0.0f : _1024));
                uint _1098 = asuint(_1097);
                float _1099 = mad(_880, _804, mad(_912, _796, (_914 || _839) ? 0.0f : _983));
                uint _1100 = asuint(_1099);
                float _1101 = mad(_865, _804, mad(_907, _796, (_918 || _839) ? 0.0f : _1044));
                uint _1102 = asuint(_1101);
                uint _1104 = _1076 | _1079;
                bool _1106 = (_1104 & 2147483647u) == 0u;
                float _1108 = _1106 ? asfloat(_1104) : min(_1075, _1078);
                float _1113 = _1106 ? asfloat(_1076 & _1079) : max(_1075, _1078);
                uint _1114 = asuint(_1113);
                float _1115 = mad(_844, _1070, mad(_870, _1020, (_883 || _1041) ? 0.0f : _1054));
                uint _1116 = asuint(_1115);
                float _1117 = mad(_881, _1070, mad(_886, _1020, (_888 || _1041) ? 0.0f : _1064));
                uint _1118 = asuint(_1117);
                precise float _1119 = _843 * _1016;
                precise float _1122 = _899 * _1016;
                float _1125 = mad(_880, _1070, mad(_912, _1020, (_914 || _1041) ? 0.0f : _1051));
                uint _1126 = asuint(_1125);
                float _1127 = mad(_857, _1070, mad(_836, _1020, (_904 || _1041) ? 0.0f : _1071));
                uint _1128 = asuint(_1127);
                float _1129 = mad(_865, _1070, mad(_907, _1020, (_918 || _1041) ? 0.0f : _1061));
                uint _1130 = asuint(_1129);
                uint _1132 = _1116 | _1118;
                bool _1134 = (_1132 & 2147483647u) == 0u;
                float _1136 = _1134 ? asfloat(_1132) : min(_1115, _1117);
                uint _1139 = _1096 | _1102;
                bool _1141 = (_1139 & 2147483647u) == 0u;
                float _1143 = _1141 ? asfloat(_1139) : min(_1095, _1101);
                uint _1146 = asuint(_1143) | asuint(_1108);
                float _1150 = ((_1146 & 2147483647u) == 0u) ? asfloat(_1146) : min(_1143, _1108);
                float _1155 = _1134 ? asfloat(_1116 & _1118) : max(_1115, _1117);
                uint _1156 = asuint(_1155);
                float _1160 = _1141 ? asfloat(_1096 & _1102) : max(_1095, _1101);
                uint _1162 = asuint(_1160);
                float _1168 = (((_1162 | _1114) & 2147483647u) == 0u) ? asfloat(_1162 & _1114) : max(_1160, _1113);
                uint _1169 = asuint(_1168);
                uint _1171 = _1098 | _1100;
                bool _1173 = (_1171 & 2147483647u) == 0u;
                float _1176 = _1173 ? asfloat(_1098 & _1100) : max(_1097, _1099);
                uint _1177 = asuint(_1176);
                uint _1181 = _1128 | _1130;
                bool _1183 = (_1181 & 2147483647u) == 0u;
                float _1185 = _1183 ? asfloat(_1181) : min(_1127, _1129);
                uint _1188 = asuint(_1185) | asuint(_1136);
                float _1192 = ((_1188 & 2147483647u) == 0u) ? asfloat(_1188) : min(_1185, _1136);
                float _1197 = _1183 ? asfloat(_1128 & _1130) : max(_1127, _1129);
                uint _1199 = asuint(_1197);
                float _1205 = (((_1199 | _1156) & 2147483647u) == 0u) ? asfloat(_1199 & _1156) : max(_1197, _1155);
                uint _1206 = asuint(_1205);
                float _1209 = _1173 ? asfloat(_1171) : min(_1097, _1099);
                float _1217 = (((_961 | _1177) & 2147483647u) == 0u) ? asfloat(_961 & _1177) : max(_960, _1176);
                uint _1219 = asuint(_1217);
                uint _1226 = (8u + _131) * 16u;
                float _1233 = asfloat(heap_bab(_170).Load<uint>((min((_169 + (_1226 & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _1241 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_1226 + 4u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _1249 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_1226 + 8u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _1257 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_1226 + 12u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                uint _1258 = (10u + _131) * 16u;
                float _1265 = asfloat(heap_bab(_170).Load<uint>((min((_169 + (_1258 & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _1273 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_1258 + 4u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _1281 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_1258 + 8u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _1290 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_1258 + 12u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _1294 = _1009 ? asfloat(_980 & _982) : max(_979, _981);
                uint _1295 = asuint(_1294);
                uint _1296 = (7u + _131) * 16u;
                float _1303 = asfloat(heap_bab(_170).Load<uint>((min((_169 + (_1296 & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _1311 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_1296 + 4u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _1319 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_1296 + 8u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _1327 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_1296 + 12u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                uint _1328 = (9u + _131) * 16u;
                float _1335 = asfloat(heap_bab(_170).Load<uint>((min((_169 + (_1328 & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _1343 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_1328 + 4u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _1351 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_1328 + 8u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _1359 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_1328 + 12u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                uint _1360 = (2u + _131) * 16u;
                float _1367 = asfloat(heap_bab(_170).Load<uint>((min((_169 + (_1360 & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _1375 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_1360 + 4u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _1383 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_1360 + 8u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _1384 = mad(_863, _1070, mad(_862, _1020, (_867 || _1041) ? 0.0f : _1119));
                uint _1385 = asuint(_1384);
                float _1386 = mad(_835, _1070, mad(_848, _1020, (_850 || _1041) ? 0.0f : _1040));
                uint _1387 = asuint(_1386);
                float _1388 = mad(_879, _1070, mad(_898, _1020, (_909 || _1041) ? 0.0f : _1122));
                uint _1389 = asuint(_1388);
                uint _1391 = asuint(_955) | asuint(_1209);
                float _1395 = ((_1391 & 2147483647u) == 0u) ? asfloat(_1391) : min(_955, _1209);
                uint _1398 = asuint(_1395) | asuint(_1150);
                precise float _1403 = 0.03125f * _268;
                float _1406 = (_268 == 0.0f) ? 0.0f : _1403;
                precise float _1408 = _617 + _613;
                uint _1410 = _1387 | _1385;
                bool _1412 = (_1410 & 2147483647u) == 0u;
                float _1414 = _1412 ? asfloat(_1410) : min(_1386, _1384);
                uint _1417 = _1389 | _1126;
                bool _1419 = (_1417 & 2147483647u) == 0u;
                float _1421 = _1419 ? asfloat(_1417) : min(_1388, _1125);
                float _1426 = _1419 ? asfloat(_1389 & _1126) : max(_1388, _1125);
                uint _1427 = asuint(_1426);
                float _1431 = _1412 ? asfloat(_1387 & _1385) : max(_1386, _1384);
                uint _1432 = asuint(_1431);
                float _1439 = (((_949 | _1295) & 2147483647u) == 0u) ? asfloat(_949 & _1295) : max(_948, _1294);
                uint _1441 = asuint(_1439);
                precise float _1448 = _615 + _610;
                uint _1450 = asuint(_1414) | asuint(_1421);
                float _1454 = ((_1450 & 2147483647u) == 0u) ? asfloat(_1450) : min(_1414, _1421);
                uint _1457 = asuint(_1454) | asuint(_1192);
                precise float _1462 = ((((_1219 | _1169) & 2147483647u) == 0u) ? asfloat(_1219 & _1169) : max(_1217, _1168)) - (((_1398 & 2147483647u) == 0u) ? asfloat(_1398) : min(_1395, _1150));
                precise float _1463 = _1462 * 0.5f;
                float _1471 = (((_1432 | _1427) & 2147483647u) == 0u) ? asfloat(_1432 & _1427) : max(_1431, _1426);
                uint _1473 = asuint(_1471);
                precise float _1480 = ((((_1441 | _1094) & 2147483647u) == 0u) ? asfloat(_1441 & _1094) : max(_1439, _1093)) - (((_1035 & 2147483647u) == 0u) ? asfloat(_1035) : min(_1032, _1001));
                precise float _1481 = _1480 * 0.5f;
                precise float _1482 = _618 + _612;
                uint _1484 = 1u << (_574 & 31u);
                precise float _1485 = ((((_1473 | _1206) & 2147483647u) == 0u) ? asfloat(_1473 & _1206) : max(_1471, _1205)) - (((_1457 & 2147483647u) == 0u) ? asfloat(_1457) : min(_1454, _1192));
                precise float _1486 = _1485 * 0.5f;
                precise float _1487 = 1.0f / _1257;
                bool _1488 = 0.0f == _1281;
                bool _1489 = 0.0f == _1265;
                bool _1490 = 0.0f == _1273;
                bool _1491 = 0.0f == _1290;
                precise float _1492 = 1.0f / _1327;
                precise float _1497 = 1.0f / _1359;
                float _1498 = asfloat((_256 && (_263 && _1488)) ? 953267991u : asuint(_1281));
                precise float _1499 = _1498 + _1498;
                precise float _1500 = _1487 * _1463;
                float _1504 = ((_1487 == 0.0f) || (_1463 == 0.0f)) ? 0.0f : _1500;
                precise float _1505 = _1492 * _1481;
                float _1509 = ((_1492 == 0.0f) || (_1481 == 0.0f)) ? 0.0f : _1505;
                precise float _1510 = 1.0f / _1499;
                precise float _1511 = _1497 * _1486;
                float _1515 = ((_1497 == 0.0f) || (_1486 == 0.0f)) ? 0.0f : _1511;
                uint _1516 = _314;
                uint _1517;
                uint _1593;
                float _1630;
                uint _1631;
                float _1636;
                uint _1637;
                float _1656;
                uint _1657;
                float _1665;
                uint _1666;
                for (;;)
                {
                    _1517 = 1u + _1516;
                    float _1520 = mad(_1406, float(_1516), _235);
                    float _1521 = mad(_1406, float(_1517), _235);
                    precise float _1522 = _1520 * _610;
                    bool _1523 = _1520 == 0.0f;
                    bool _1524 = _610 == 0.0f;
                    precise float _1527 = _1520 * _612;
                    bool _1528 = _612 == 0.0f;
                    precise float _1531 = _1520 * _613;
                    bool _1532 = _613 == 0.0f;
                    precise float _1535 = _1520 * _615;
                    bool _1536 = _615 == 0.0f;
                    precise float _1539 = _1520 * _618;
                    bool _1540 = _618 == 0.0f;
                    precise float _1543 = _1520 * _617;
                    bool _1544 = _617 == 0.0f;
                    precise float _1547 = _1521 + _1520;
                    precise float _1548 = _1521 * _612;
                    bool _1549 = _1521 == 0.0f;
                    precise float _1552 = _1521 * _610;
                    precise float _1555 = _1521 * _615;
                    precise float _1558 = _1521 * _618;
                    precise float _1561 = _1547 * _1482;
                    bool _1562 = _1547 == 0.0f;
                    float _1565 = (_1562 || (_1482 == 0.0f)) ? 0.0f : _1561;
                    precise float _1566 = _1547 * _1448;
                    float _1569 = (_1562 || (_1448 == 0.0f)) ? 0.0f : _1566;
                    precise float _1570 = _1547 * _1408;
                    float _1573 = (_1562 || (_1408 == 0.0f)) ? 0.0f : _1570;
                    precise float _1574 = _1521 * _613;
                    precise float _1577 = _1521 * _617;
                    precise float _1580 = (-0.0f) - ((_1523 || _1540) ? 0.0f : _1539);
                    float _1581 = mad(0.25f, _1565, _1580);
                    precise float _1583 = (-0.0f) - ((_1549 || _1528) ? 0.0f : _1548);
                    float _1584 = mad(0.25f, _1565, _1583);
                    precise float _1585 = (-0.0f) - ((_1523 || _1528) ? 0.0f : _1527);
                    float _1586 = mad(0.25f, _1565, _1585);
                    precise float _1587 = (-0.0f) - ((_1549 || _1536) ? 0.0f : _1555);
                    float _1588 = mad(0.25f, _1569, _1587);
                    precise float _1589 = (-0.0f) - ((_1549 || _1540) ? 0.0f : _1558);
                    float _1590 = mad(0.25f, _1565, _1589);
                    precise float _1591 = (-0.0f) - ((_1523 || _1536) ? 0.0f : _1535);
                    float _1592 = mad(0.25f, _1569, _1591);
                    _1593 = asuint(_1592);
                    precise float _1594 = _1581 * _1581;
                    precise float _1597 = (-0.0f) - ((_1549 || _1524) ? 0.0f : _1552);
                    float _1598 = mad(0.25f, _1569, _1597);
                    precise float _1599 = _1584 * _1584;
                    precise float _1602 = (-0.0f) - ((_1523 || _1524) ? 0.0f : _1522);
                    float _1603 = mad(0.25f, _1569, _1602);
                    precise float _1604 = _1586 * _1586;
                    precise float _1607 = _1590 * _1590;
                    precise float _1610 = (-0.0f) - ((_1523 || _1544) ? 0.0f : _1543);
                    float _1611 = mad(0.25f, _1573, _1610);
                    precise float _1613 = (-0.0f) - ((_1549 || _1532) ? 0.0f : _1574);
                    float _1614 = mad(0.25f, _1573, _1613);
                    precise float _1617 = (-0.0f) - ((_1523 || _1532) ? 0.0f : _1531);
                    float _1618 = mad(0.25f, _1573, _1617);
                    precise float _1619 = (-0.0f) - ((_1549 || _1544) ? 0.0f : _1577);
                    float _1620 = mad(0.25f, _1573, _1619);
                    float _1622 = mad(_1611, _1611, mad(_1592, _1592, (_1581 == 0.0f) ? 0.0f : _1594));
                    uint _1623 = asuint(_1622);
                    float _1624 = mad(_1614, _1614, mad(_1598, _1598, (_1584 == 0.0f) ? 0.0f : _1599));
                    uint _1625 = asuint(_1624);
                    float _1626 = mad(_1618, _1618, mad(_1603, _1603, (_1586 == 0.0f) ? 0.0f : _1604));
                    uint _1627 = asuint(_1626);
                    precise float _1628 = 0.25f * _1565;
                    _1630 = (_1565 == 0.0f) ? 0.0f : _1628;
                    _1631 = asuint(_1630);
                    float _1632 = mad(_1620, _1620, mad(_1588, _1588, (_1590 == 0.0f) ? 0.0f : _1607));
                    uint _1633 = asuint(_1632);
                    precise float _1634 = 0.25f * _1573;
                    _1636 = (_1573 == 0.0f) ? 0.0f : _1634;
                    _1637 = asuint(_1636);
                    float _1644 = (((_1627 | _1625) & 2147483647u) == 0u) ? asfloat(_1627 & _1625) : max(_1626, _1624);
                    uint _1646 = asuint(_1644);
                    float _1652 = (((_1646 | _1623) & 2147483647u) == 0u) ? asfloat(_1646 & _1623) : max(_1644, _1622);
                    uint _1653 = asuint(_1652);
                    precise float _1654 = 0.25f * _1569;
                    _1656 = (_1569 == 0.0f) ? 0.0f : _1654;
                    _1657 = asuint(_1656);
                    _1665 = sqrt((((_1653 | _1633) & 2147483647u) == 0u) ? asfloat(_1653 & _1633) : max(_1652, _1632));
                    _1666 = asuint(_1665);
                    uint _1784;
                    uint _1785;
                    uint _1786;
                    uint _1787;
                    uint _1788;
                    if (_562)
                    {
                        precise float _1667 = _1375 - _1630;
                        precise float _1668 = _1367 - _1656;
                        precise float _1669 = _1383 - _1636;
                        precise float _1670 = _1667 * _1667;
                        bool _1671 = _1667 == 0.0f;
                        float _1674 = mad(_1669, _1669, mad(_1668, _1668, _1671 ? 0.0f : _1670));
                        float _1675 = rsqrt(_1674);
                        float _1676 = sqrt(_1674);
                        precise float _1678 = _1675 * _1668;
                        bool _1679 = _1675 == 0.0f;
                        precise float _1683 = _1675 * _1667;
                        uint _1687 = asuint(_1676) | _1666;
                        float _1691 = ((_1687 & 2147483647u) == 0u) ? asfloat(_1687) : min(_1676, _1665);
                        precise float _1693 = _1675 * _1669;
                        precise float _1698 = mad((_1679 || (_1668 == 0.0f)) ? 0.0f : _1678, _1691, _1656) - _1367;
                        precise float _1700 = mad((_1679 || _1671) ? 0.0f : _1683, _1691, _1630) - _1375;
                        precise float _1701 = _1698 * _1319;
                        bool _1702 = _1698 == 0.0f;
                        precise float _1706 = _1698 * _1311;
                        precise float _1710 = mad((_1679 || (_1669 == 0.0f)) ? 0.0f : _1693, _1691, _1636) - _1383;
                        precise float _1711 = _1698 * _1303;
                        float _1718 = mad(_1710, _1351, mad(_1700, _1249, (_1702 || (_1319 == 0.0f)) ? 0.0f : _1701));
                        float _1719 = mad(_1710, _1343, mad(_1700, _1241, (_1702 || (_1311 == 0.0f)) ? 0.0f : _1706));
                        float _1720 = mad(_1710, _1335, mad(_1700, _1233, (_1702 || (_1303 == 0.0f)) ? 0.0f : _1711));
                        precise float _1723 = (-0.0f) - _1281;
                        float _1724 = mad(_1723, _1719, mad(_1273, _1718, 1.0f));
                        precise float _1725 = 4.0f * _1719;
                        precise float _1729 = _1724 * _1724;
                        precise float _1734 = sqrt(mad((_1719 == 0.0f) ? 0.0f : _1725, _1498, (_1724 == 0.0f) ? 0.0f : _1729)) - _1724;
                        precise float _1735 = _1734 * _1510;
                        float _1739 = ((_1734 == 0.0f) || (_1510 == 0.0f)) ? 0.0f : _1735;
                        precise float _1742 = _1739 * _1739;
                        precise float _1745 = 1.0f / mad(_1739, _1281, 1.0f);
                        precise float _1746 = _1718 * _1745;
                        float _1750 = ((_1718 == 0.0f) || (_1745 == 0.0f)) ? 0.0f : _1746;
                        precise float _1753 = 1.0f / mad(_1750, _1265, mad(_1739, _1290, 1.0f));
                        precise float _1754 = _1720 * _1753;
                        float _1758 = ((_1720 == 0.0f) || (_1753 == 0.0f)) ? 0.0f : _1754;
                        precise float _1761 = (-0.0f) - sqrt(mad(_1758, _1758, mad(_1750, _1750, (_1739 == 0.0f) ? 0.0f : _1742)));
                        float _1763 = saturate(mad(_1327, _1761, _1327));
                        float _1765 = saturate(mad(_1257, _1761, _1257));
                        float _1767 = saturate(mad(_1359, _1761, _1359));
                        precise float _1768 = _1765 * _1763;
                        float _1772 = ((_1765 == 0.0f) || (_1763 == 0.0f)) ? 0.0f : _1768;
                        precise float _1774 = _1772 * _1767;
                        float _1778 = ((_1772 == 0.0f) || (_1767 == 0.0f)) ? 0.0f : _1774;
                        _1784 = asuint(_1778);
                        _1785 = asuint(_1772);
                        _1786 = uint(_256 && (_263 && (0.0f < _1778)));
                        _1787 = asuint(_1720);
                        _1788 = 0u;
                    }
                    else
                    {
                        _1784 = _1666;
                        _1785 = _1637;
                        _1786 = _1631;
                        _1787 = _1657;
                        _1788 = _1593;
                    }
                    uint _1894;
                    uint _1895;
                    if (_562)
                    {
                        _1894 = _1786;
                        _1895 = _1788;
                    }
                    else
                    {
                        precise float _1790 = asfloat(_1786) - _1375;
                        precise float _1792 = asfloat(_1787) - _1367;
                        precise float _1794 = asfloat(_1785) - _1383;
                        float _1795 = asfloat(_1784);
                        precise float _1796 = _1795 + _1481;
                        precise float _1797 = _1790 * _820;
                        bool _1798 = _1790 == 0.0f;
                        precise float _1801 = _1790 * _799;
                        precise float _1804 = _1790 * _1016;
                        float _1810 = mad(_1794, _827, mad(_1792, _812, (_1798 || _851) ? 0.0f : _1797));
                        uint _1811 = asuint(_1810);
                        bool _1816 = abs(_1810) <= _1796;
                        precise float _1817 = _1795 + _1463;
                        precise float _1820 = _1795 + _1486;
                        float _1823 = abs(mad(_1794, _804, mad(_1792, _796, (_1798 || _839) ? 0.0f : _1801)));
                        float _1826 = abs(mad(_1794, _1070, mad(_1792, _1020, (_1798 || _1041) ? 0.0f : _1804)));
                        uint _1835 = uint(4294967295u == (_1816 ? ((_1816 && ((_1823 <= asfloat(_1816 ? asuint(_1817) : 0u)) && (_1826 <= asfloat(_1816 ? asuint(_1820) : _1811)))) ? 4294967295u : 0u) : 0u));
                        uint _3673;
                        uint _3674;
                        if (_564 ? (_1488 ? (_1489 ? (_1490 ? (!_1491) : true) : true) : true) : true)
                        {
                            _3673 = _1835;
                            _3674 = 0u;
                        }
                        else
                        {
                            precise float _1841 = _1481 - _1795;
                            precise float _1842 = _1841 - _1509;
                            uint _1884;
                            if (asfloat(2147483647u & _1811) <= max_zero(_1842))
                            {
                                precise float _1850 = _1463 - _1795;
                                precise float _1851 = _1850 - _1504;
                                bool _1857 = _1823 <= max_zero(_1851);
                                precise float _1858 = _1486 - _1795;
                                precise float _1862 = asfloat(_1857 ? asuint(_1858) : _1784) - _1515;
                                uint _1864 = _1857 ? asuint(_1862) : _1784;
                                _1884 = _1857 ? ((_256 && (_263 && (_564 && (_1488 && (_1489 && (_1490 && (_1491 && (_1857 && (_1826 <= asfloat(_1857 ? asuint(max_zero(asfloat(_1864))) : _1784)))))))))) ? 4294967295u : 0u) : 0u;
                            }
                            else
                            {
                                _1884 = 0u;
                            }
                            _3673 = _1835;
                            _3674 = uint(_256 && (_263 && (_564 && (_1488 && (_1489 && (_1490 && (_1491 && (4294967295u == _1884))))))));
                        }
                        _1894 = _3673;
                        _1895 = _3674;
                    }
                    if (0u != _1894)
                    {
                        uint _1899 = (_1516 << 2u) + (_1516 << 1u);
                        uint _1901 = 1u << (_1516 & 31u);
                        uint _1913 = slot_b60;
                        uint _1917 = min(_58, 2147483584u);
                        or_tex3d(_1913, uint3(_1917, _57, _1899 + _574), _576);
                        or_tex3d(_1913, uint3(_1917, _57, 5u + _1899), _1484);
                        or_tex2d(slot_b80, uint2(_1917, _57), _1901);
                        if (0u != _1895)
                        {
                            or_tex2d(slot_b40, uint2(_1917, _57), _1901);
                        }
                    }
                    if (_1517 > _313)
                    {
                        break;
                    }
                    else
                    {
                        _1516 = _1517;
                        continue;
                    }
                }
                _3655 = asuint(_1406);
                _3657 = _313;
                _3659 = _576;
                _3661 = _574;
                _3663 = asuint(_610);
                _3665 = asuint(_613);
                _3667 = asuint(_615);
                _3669 = asuint(_812);
                _3671 = asuint(_820);
            }
            else
            {
                _3655 = _131;
                _3657 = _313;
                _3659 = _105;
                _3661 = _126;
                _3663 = _255;
                _3665 = _189;
                _3667 = TEXCOORD_3;
                _3669 = _123;
                _3671 = _125;
            }
            _3656 = _3655;
            _3658 = _3657;
            _3660 = _3659;
            _3662 = _3661;
            _3664 = _3663;
            _3666 = _3665;
            _3668 = _3667;
            _3670 = _3669;
            _3672 = _3671;
        }
        _1967 = _3656;
        _1968 = _3658;
        _1969 = _3660;
        _1970 = _3662;
        _1971 = _3664;
        _1972 = _3666;
        _1973 = _3668;
        _1974 = _3670;
        _1975 = _3672;
    }
    else
    {
        _1967 = _131;
        _1968 = _254;
        _1969 = _105;
        _1970 = _126;
        _1971 = _255;
        _1972 = _189;
        _1973 = TEXCOORD_3;
        _1974 = _123;
        _1975 = _125;
    }
    if (!_257)
    {
        if (_256)
        {
            float _1976 = asfloat(_1968);
            precise float _1977 = _1976 - _235;
            uint _1980 = _1968 | _1975;
            precise float _1986 = asfloat(_1974) - _235;
            precise float _1987 = 1.0f / _1977;
            precise float _1988 = (((_1980 & 2147483647u) == 0u) ? asfloat(_1980) : min(_1976, asfloat(_1975))) - _235;
            precise float _1989 = _1988 * _1987;
            bool _1991 = _1987 == 0.0f;
            float _1994 = saturate(((_1988 == 0.0f) || _1991) ? 0.0f : _1989);
            precise float _1995 = _1987 * _1986;
            float _1999 = saturate((_1991 || (_1986 == 0.0f)) ? 0.0f : _1995);
            precise float _2000 = 32.0f * _1994;
            float _2002 = _2000;
            precise float _2004 = 32.0f * _1999;
            float _2006 = _2004;
            uint _2020 = uint(min(31.0f, _2002));
            uint _2021 = uint(min(31.0f, _2006));
            if (_2021 <= _2020)
            {
                uint slot_b60 = min(asuint(asfloat(_27.Load<uint>(((((_55 + 96u) >> 5u) << 2u) >> 2u) * 4 + 0))), NULL_SLOT);
                uint slot_b80 = min(asuint(asfloat(_27.Load<uint>(((((_55 + 128u) >> 5u) << 2u) >> 2u) * 4 + 0))), NULL_SLOT);
                uint slot_b40 = min(asuint(asfloat(_27.Load<uint>(((((_55 + 64u) >> 5u) << 2u) >> 2u) * 4 + 0))), NULL_SLOT);
                uint _2023 = _1973 * 136u;
                uint _2024 = _2023 + _92;
                uint _2028 = min(((_2024 < _92) ? _2023 : _2024), 2147483584u) >> 2u;
                float3 _2038 = asfloat(heap_bab(_96).Load3(_2028 * 4));
                float _2039 = _2038.x;
                float _2040 = _2038.y;
                float _2041 = _2038.z;
                uint _2042 = _2023 + 16u;
                uint _2043 = _2042 + _92;
                uint _2047 = min(((_2043 < _92) ? _2042 : _2043), 2147483584u) >> 2u;
                float3 _2057 = asfloat(heap_bab(_96).Load3(_2047 * 4));
                float _2058 = _2057.x;
                float _2059 = _2057.y;
                float _2060 = _2057.z;
                uint _2061 = _2023 + 32u;
                uint _2062 = _2061 + _92;
                uint _2066 = min(((_2062 < _92) ? _2061 : _2062), 2147483584u) >> 2u;
                float3 _2076 = asfloat(heap_bab(_96).Load3(_2066 * 4));
                float _2077 = _2076.x;
                float _2078 = _2076.y;
                float _2079 = _2076.z;
                uint _2080 = _2023 + 48u;
                uint _2081 = _2080 + _92;
                uint _2085 = min(((_2081 < _92) ? _2080 : _2081), 2147483584u) >> 2u;
                float4 _2098 = asfloat(heap_bab(_96).Load4(_2085 * 4));
                float _2099 = _2098.x;
                float _2100 = _2098.y;
                float _2101 = _2098.z;
                float _2102 = _2098.w;
                uint _2103 = _2023 + 96u;
                uint _2104 = _2103 + _92;
                uint _2108 = min(((_2104 < _92) ? _2103 : _2104), 2147483584u) >> 2u;
                float4 _2121 = asfloat(heap_bab(_96).Load4(_2108 * 4));
                float _2122 = _2121.x;
                float _2123 = _2121.y;
                float _2124 = _2121.z;
                float _2125 = _2121.w;
                uint _2126 = _2023 + 64u;
                uint _2127 = _2126 + _92;
                uint _2131 = min(((_2127 < _92) ? _2126 : _2127), 2147483584u) >> 2u;
                float4 _2144 = asfloat(heap_bab(_96).Load4(_2131 * 4));
                float _2145 = _2144.x;
                float _2146 = _2144.y;
                float _2147 = _2144.z;
                float _2148 = _2144.w;
                uint _2149 = _2023 + 80u;
                uint _2150 = _2149 + _92;
                uint _2154 = min(((_2150 < _92) ? _2149 : _2150), 2147483584u) >> 2u;
                float4 _2167 = asfloat(heap_bab(_96).Load4(_2154 * 4));
                float _2168 = _2167.x;
                float _2169 = _2167.y;
                float _2170 = _2167.z;
                float _2171 = _2167.w;
                uint _2173 = min(_169, 2147483584u) >> 2u;
                float2 _2180 = asfloat(heap_bab(_170).Load2(_2173 * 4));
                uint _2185 = 16u + _214;
                float _2192 = asfloat(heap_bab(_204).Load<uint>((min(((_2185 < _214) ? 16u : _2185), 2147483584u) >> 2u) * 4 + 0));
                uint _2193 = 20u + _214;
                float _2200 = asfloat(heap_bab(_204).Load<uint>((min(((_2193 < _214) ? 20u : _2193), 2147483584u) >> 2u) * 4 + 0));
                uint _2201 = 24u + _214;
                float _2208 = asfloat(heap_bab(_204).Load<uint>((min(((_2201 < _214) ? 24u : _2201), 2147483584u) >> 2u) * 4 + 0));
                uint _2209 = 28u + _214;
                float _2216 = asfloat(heap_bab(_204).Load<uint>((min(((_2209 < _214) ? 28u : _2209), 2147483584u) >> 2u) * 4 + 0));
                uint _2217 = 40u + _214;
                float _2224 = asfloat(heap_bab(_204).Load<uint>((min(((_2217 < _214) ? 40u : _2217), 2147483584u) >> 2u) * 4 + 0));
                uint _2225 = 44u + _214;
                float _2232 = asfloat(heap_bab(_204).Load<uint>((min(((_2225 < _214) ? 44u : _2225), 2147483584u) >> 2u) * 4 + 0));
                uint _2233 = 48u + _214;
                float _2240 = asfloat(heap_bab(_204).Load<uint>((min(((_2233 < _214) ? 48u : _2233), 2147483584u) >> 2u) * 4 + 0));
                uint _2241 = 32u + _214;
                float _2248 = asfloat(heap_bab(_204).Load<uint>((min(((_2241 < _214) ? 32u : _2241), 2147483584u) >> 2u) * 4 + 0));
                uint _2249 = 36u + _214;
                float _2256 = asfloat(heap_bab(_204).Load<uint>((min(((_2249 < _214) ? 36u : _2249), 2147483584u) >> 2u) * 4 + 0));
                float _2257 = float(_57);
                bool _2258 = 0u == ((_1972 >> 2u) & 1u);
                float _2259 = float(_58);
                bool _2260 = 1u == _1971;
                precise float _2262 = 1.0f + _2257;
                precise float _2264 = 1.0f + _2259;
                uint _2268 = _1970 >> 5u;
                uint _2270 = 1u << (_1969 & 31u);
                precise float _2271 = 1.0f / _2180.y;
                precise float _2272 = 1.0f / _2180.x;
                precise float _2273 = _2257 * _2271;
                bool _2275 = _2271 == 0.0f;
                precise float _2278 = _2262 * _2271;
                precise float _2282 = _2259 * _2272;
                bool _2284 = _2272 == 0.0f;
                precise float _2287 = _2264 * _2272;
                float _2291 = mad(((_2257 == 0.0f) || _2275) ? 0.0f : _2273, -2.0f, 1.0f);
                float _2292 = mad(((_2262 == 0.0f) || _2275) ? 0.0f : _2278, -2.0f, 1.0f);
                float _2293 = mad(((_2259 == 0.0f) || _2284) ? 0.0f : _2282, 2.0f, -1.0f);
                float _2294 = mad(((_2264 == 0.0f) || _2284) ? 0.0f : _2287, 2.0f, -1.0f);
                float _2301 = mad(_2192, _2293, mad(_2291, _2200, _2208));
                float _2302 = mad(_2216, _2293, mad(_2291, _2248, _2256));
                float _2303 = mad(_2224, _2293, mad(_2291, _2232, _2240));
                float _2304 = mad(_2192, _2294, mad(_2292, _2200, _2208));
                float _2305 = mad(_2224, _2294, mad(_2292, _2232, _2240));
                float _2306 = mad(_2216, _2294, mad(_2292, _2248, _2256));
                precise float _2307 = _2059 * _2059;
                bool _2308 = _2059 == 0.0f;
                precise float _2310 = _2078 * _2078;
                bool _2311 = _2078 == 0.0f;
                precise float _2313 = 1.0f + _2123;
                precise float _2314 = 1.0f + _2122;
                precise float _2315 = 1.0f - _2123;
                precise float _2316 = 1.0f - _2122;
                precise float _2318 = _2313 * _2145;
                bool _2319 = _2313 == 0.0f;
                bool _2320 = _2145 == 0.0f;
                precise float _2323 = _2314 - _2125;
                precise float _2324 = _2313 * _2146;
                bool _2325 = _2146 == 0.0f;
                precise float _2328 = _2314 + _2125;
                precise float _2329 = _2313 * _2147;
                bool _2330 = _2147 == 0.0f;
                precise float _2333 = _2315 * _2145;
                bool _2334 = _2315 == 0.0f;
                precise float _2337 = _2323 * _2099;
                bool _2338 = _2323 == 0.0f;
                bool _2339 = _2099 == 0.0f;
                precise float _2342 = _2323 * _2100;
                bool _2343 = _2100 == 0.0f;
                precise float _2346 = _2328 * _2100;
                bool _2347 = _2328 == 0.0f;
                float _2349 = (_2347 || _2343) ? 0.0f : _2346;
                precise float _2350 = (-0.0f) - ((_2319 || _2320) ? 0.0f : _2318);
                precise float _2352 = (-0.0f) - ((_2319 || _2325) ? 0.0f : _2324);
                precise float _2354 = _2323 * _2101;
                bool _2355 = _2101 == 0.0f;
                precise float _2358 = (-0.0f) - ((_2319 || _2330) ? 0.0f : _2329);
                precise float _2360 = _2328 * _2099;
                float _2362 = (_2347 || _2339) ? 0.0f : _2360;
                precise float _2363 = _2328 * _2101;
                float _2365 = (_2347 || _2355) ? 0.0f : _2363;
                precise float _2367 = (-0.0f) - _2349;
                precise float _2369 = (-0.0f) - _2313;
                precise float _2370 = (-0.0f) - ((_2338 || _2339) ? 0.0f : _2337);
                precise float _2374 = (-0.0f) - _2362;
                precise float _2376 = (-0.0f) - _2365;
                precise float _2378 = (-0.0f) - ((_2338 || _2343) ? 0.0f : _2342);
                precise float _2380 = (-0.0f) - ((_2338 || _2355) ? 0.0f : _2354);
                precise float _2382 = _2316 - _2125;
                precise float _2383 = _2316 + _2125;
                precise float _2384 = _2315 * _2146;
                precise float _2387 = _2315 * _2147;
                precise float _2390 = 1.0f - _2124;
                precise float _2391 = (-0.0f) - ((_2334 || _2320) ? 0.0f : _2333);
                precise float _2393 = _2382 * _2099;
                bool _2394 = _2382 == 0.0f;
                precise float _2397 = (-0.0f) - ((_2334 || _2325) ? 0.0f : _2384);
                precise float _2399 = _2382 * _2100;
                precise float _2402 = _2382 * _2101;
                precise float _2405 = (-0.0f) - ((_2334 || _2330) ? 0.0f : _2387);
                precise float _2407 = _2383 * _2099;
                bool _2408 = _2383 == 0.0f;
                float _2410 = (_2408 || _2339) ? 0.0f : _2407;
                precise float _2411 = _2383 * _2100;
                float _2413 = (_2408 || _2343) ? 0.0f : _2411;
                precise float _2414 = _2383 * _2101;
                float _2416 = (_2408 || _2355) ? 0.0f : _2414;
                precise float _2417 = 1.0f + _2124;
                precise float _2422 = (-0.0f) - _2410;
                precise float _2424 = (-0.0f) - _2413;
                precise float _2426 = (-0.0f) - _2416;
                precise float _2428 = (-0.0f) - _2315;
                precise float _2429 = (-0.0f) - ((_2394 || _2339) ? 0.0f : _2393);
                precise float _2431 = (-0.0f) - _2417;
                precise float _2443 = (-0.0f) - _2390;
                precise float _2445 = mad(_2431, _2168, mad(_2315, _2145, _2410)) + _2102;
                precise float _2446 = mad(_2431, _2169, mad(_2315, _2146, _2413)) + _2148;
                precise float _2447 = mad(_2431, _2168, mad(_2315, _2145, _2422)) + _2102;
                precise float _2448 = (-0.0f) - ((_2394 || _2343) ? 0.0f : _2399);
                precise float _2451 = mad(_2431, _2169, mad(_2315, _2146, _2424)) + _2148;
                precise float _2452 = (-0.0f) - ((_2394 || _2355) ? 0.0f : _2402);
                precise float _2454 = mad(_2431, _2170, mad(_2315, _2147, _2426)) + _2171;
                float _2455 = rsqrt(mad(_2060, _2060, mad(_2058, _2058, _2308 ? 0.0f : _2307)));
                float _2460 = rsqrt(mad(_2079, _2079, mad(_2077, _2077, _2311 ? 0.0f : _2310)));
                precise float _2467 = mad(_2390, _2168, mad(_2369, _2145, _2370)) + _2102;
                precise float _2469 = mad(_2390, _2169, mad(_2369, _2146, _2378)) + _2148;
                precise float _2471 = mad(_2443, _2168, mad(_2382, _2099, _2391)) + _2102;
                precise float _2472 = mad(_2431, _2170, mad(_2315, _2147, _2416)) + _2171;
                precise float _2473 = mad(_2443, _2168, mad(_2428, _2145, _2429)) + _2102;
                precise float _2475 = mad(_2390, _2168, mad(_2323, _2099, _2350)) + _2102;
                precise float _2476 = mad(_2390, _2169, mad(_2323, _2100, _2352)) + _2148;
                precise float _2477 = mad(_2417, _2168, mad(_2313, _2145, _2362)) + _2102;
                precise float _2478 = mad(_2417, _2168, mad(_2313, _2145, _2374)) + _2102;
                precise float _2479 = _2460 * _2077;
                bool _2480 = _2460 == 0.0f;
                float _2483 = (_2480 || (_2077 == 0.0f)) ? 0.0f : _2479;
                precise float _2484 = _2460 * _2078;
                float _2486 = (_2480 || _2311) ? 0.0f : _2484;
                precise float _2487 = mad(_2417, _2169, mad(_2313, _2146, _2349)) + _2148;
                precise float _2488 = _2460 * _2079;
                float _2491 = (_2480 || (_2079 == 0.0f)) ? 0.0f : _2488;
                precise float _2492 = mad(_2417, _2169, mad(_2313, _2146, _2367)) + _2148;
                precise float _2493 = mad(_2443, _2169, mad(_2382, _2100, _2397)) + _2148;
                precise float _2494 = mad(_2443, _2169, mad(_2428, _2146, _2448)) + _2148;
                precise float _2495 = _2455 * _2058;
                bool _2496 = _2455 == 0.0f;
                float _2499 = (_2496 || (_2058 == 0.0f)) ? 0.0f : _2495;
                precise float _2500 = mad(_2417, _2170, mad(_2313, _2147, _2376)) + _2171;
                precise float _2501 = mad(_2390, _2170, mad(_2369, _2147, _2380)) + _2171;
                precise float _2502 = mad(_2390, _2170, mad(_2323, _2101, _2358)) + _2171;
                precise float _2503 = mad(_2443, _2170, mad(_2428, _2147, _2452)) + _2171;
                precise float _2504 = _2455 * _2059;
                float _2506 = (_2496 || _2308) ? 0.0f : _2504;
                precise float _2507 = mad(_2417, _2170, mad(_2313, _2147, _2365)) + _2171;
                precise float _2508 = mad(_2443, _2170, mad(_2382, _2101, _2405)) + _2171;
                precise float _2509 = _2455 * _2060;
                float _2512 = (_2496 || (_2060 == 0.0f)) ? 0.0f : _2509;
                precise float _2513 = _2491 * _2499;
                precise float _2518 = _2476 - _2040;
                precise float _2519 = _2494 - _2040;
                precise float _2520 = _2502 - _2041;
                precise float _2521 = _2471 - _2039;
                precise float _2522 = _2493 - _2040;
                precise float _2523 = _2486 * _2512;
                bool _2524 = _2486 == 0.0f;
                precise float _2528 = _2487 - _2040;
                precise float _2529 = _2454 - _2041;
                precise float _2530 = (-0.0f) - (((_2491 == 0.0f) || (_2499 == 0.0f)) ? 0.0f : _2513);
                float _2531 = mad(_2483, _2512, _2530);
                precise float _2532 = _2451 - _2040;
                precise float _2533 = _2475 - _2039;
                precise float _2534 = _2518 * _2506;
                bool _2535 = _2518 == 0.0f;
                bool _2536 = _2506 == 0.0f;
                precise float _2539 = _2518 * _2486;
                precise float _2542 = _2508 - _2041;
                precise float _2543 = _2483 * _2506;
                precise float _2547 = _2477 - _2039;
                precise float _2548 = _2507 - _2041;
                precise float _2549 = _2446 - _2040;
                precise float _2550 = _2472 - _2041;
                precise float _2551 = _2528 * _2506;
                bool _2552 = _2528 == 0.0f;
                precise float _2555 = _2447 - _2039;
                precise float _2556 = (-0.0f) - ((_2524 || (_2512 == 0.0f)) ? 0.0f : _2523);
                float _2557 = mad(_2491, _2506, _2556);
                precise float _2558 = _2528 * _2486;
                precise float _2561 = _2531 * _2531;
                bool _2562 = _2531 == 0.0f;
                precise float _2564 = _2500 - _2041;
                precise float _2565 = _2501 - _2041;
                precise float _2566 = _2503 - _2041;
                precise float _2567 = _2532 * _2506;
                bool _2568 = _2532 == 0.0f;
                precise float _2571 = _2473 - _2039;
                precise float _2572 = _2519 * _2506;
                bool _2573 = _2519 == 0.0f;
                precise float _2576 = _2469 - _2040;
                precise float _2583 = _2478 - _2039;
                precise float _2584 = _2492 - _2040;
                precise float _2585 = (-0.0f) - (((_2483 == 0.0f) || _2536) ? 0.0f : _2543);
                float _2586 = mad(_2486, _2499, _2585);
                precise float _2588 = _2522 * _2506;
                bool _2589 = _2522 == 0.0f;
                precise float _2592 = _2445 - _2039;
                precise float _2593 = _2584 * _2506;
                bool _2594 = _2584 == 0.0f;
                precise float _2597 = _2467 - _2039;
                precise float _2598 = _2576 * _2506;
                bool _2599 = _2576 == 0.0f;
                precise float _2602 = _2549 * _2506;
                bool _2603 = _2549 == 0.0f;
                float _2606 = mad(_2520, _2512, mad(_2533, _2499, (_2535 || _2536) ? 0.0f : _2534));
                uint _2607 = asuint(_2606);
                float _2608 = mad(_2548, _2512, mad(_2547, _2499, (_2552 || _2536) ? 0.0f : _2551));
                uint _2609 = asuint(_2608);
                float _2610 = mad(_2520, _2491, mad(_2533, _2483, (_2535 || _2524) ? 0.0f : _2539));
                uint _2611 = asuint(_2610);
                float _2612 = mad(_2548, _2491, mad(_2547, _2483, (_2552 || _2524) ? 0.0f : _2558));
                uint _2613 = asuint(_2612);
                float _2614 = mad(_2529, _2512, mad(_2555, _2499, (_2568 || _2536) ? 0.0f : _2567));
                uint _2615 = asuint(_2614);
                float _2616 = mad(_2566, _2512, mad(_2571, _2499, (_2573 || _2536) ? 0.0f : _2572));
                uint _2617 = asuint(_2616);
                uint _2624 = _2607 | _2609;
                bool _2626 = (_2624 & 2147483647u) == 0u;
                float _2628 = _2626 ? asfloat(_2624) : min(_2606, _2608);
                float _2633 = _2626 ? asfloat(_2607 & _2609) : max(_2606, _2608);
                uint _2634 = asuint(_2633);
                uint _2636 = _2611 | _2613;
                bool _2638 = (_2636 & 2147483647u) == 0u;
                float _2640 = _2638 ? asfloat(_2636) : min(_2610, _2612);
                float _2645 = _2638 ? asfloat(_2611 & _2613) : max(_2610, _2612);
                uint _2646 = asuint(_2645);
                uint _2648 = _2615 | _2617;
                bool _2650 = (_2648 & 2147483647u) == 0u;
                float _2652 = _2650 ? asfloat(_2648) : min(_2614, _2616);
                float _2657 = _2650 ? asfloat(_2615 & _2617) : max(_2614, _2616);
                uint _2658 = asuint(_2657);
                float _2659 = rsqrt(mad(_2586, _2586, mad(_2557, _2557, _2562 ? 0.0f : _2561)));
                float _2660 = mad(_2542, _2512, mad(_2521, _2499, (_2589 || _2536) ? 0.0f : _2588));
                uint _2661 = asuint(_2660);
                float _2662 = mad(_2550, _2512, mad(_2592, _2499, (_2603 || _2536) ? 0.0f : _2602));
                uint _2663 = asuint(_2662);
                float _2664 = mad(_2564, _2512, mad(_2583, _2499, (_2594 || _2536) ? 0.0f : _2593));
                uint _2665 = asuint(_2664);
                float _2666 = mad(_2565, _2512, mad(_2597, _2499, (_2599 || _2536) ? 0.0f : _2598));
                uint _2667 = asuint(_2666);
                precise float _2668 = _2576 * _2486;
                precise float _2671 = _2532 * _2486;
                uint _2675 = _2661 | _2663;
                bool _2677 = (_2675 & 2147483647u) == 0u;
                float _2679 = _2677 ? asfloat(_2675) : min(_2660, _2662);
                uint _2682 = asuint(_2679) | asuint(_2652);
                float _2686 = ((_2682 & 2147483647u) == 0u) ? asfloat(_2682) : min(_2679, _2652);
                precise float _2688 = _2519 * _2486;
                uint _2692 = _2665 | _2667;
                bool _2694 = (_2692 & 2147483647u) == 0u;
                float _2696 = _2694 ? asfloat(_2692) : min(_2664, _2666);
                precise float _2698 = _2531 * _2659;
                bool _2699 = _2659 == 0.0f;
                float _2701 = (_2562 || _2699) ? 0.0f : _2698;
                precise float _2702 = _2557 * _2659;
                float _2705 = ((_2557 == 0.0f) || _2699) ? 0.0f : _2702;
                precise float _2706 = _2522 * _2486;
                precise float _2709 = _2584 * _2486;
                uint _2713 = asuint(_2628) | asuint(_2696);
                float _2717 = ((_2713 & 2147483647u) == 0u) ? asfloat(_2713) : min(_2628, _2696);
                uint _2720 = asuint(_2717) | asuint(_2686);
                precise float _2725 = _2518 * _2701;
                bool _2726 = _2701 == 0.0f;
                precise float _2729 = _2549 * _2486;
                precise float _2736 = _2576 * _2701;
                precise float _2739 = _2532 * _2701;
                precise float _2746 = _2549 * _2701;
                precise float _2749 = _2519 * _2701;
                precise float _2752 = _2586 * _2659;
                float _2755 = ((_2586 == 0.0f) || _2699) ? 0.0f : _2752;
                precise float _2756 = _2522 * _2701;
                float _2760 = mad(_2529, _2491, mad(_2555, _2483, (_2568 || _2524) ? 0.0f : _2671));
                uint _2761 = asuint(_2760);
                float _2763 = mad(_2566, _2491, mad(_2571, _2483, (_2573 || _2524) ? 0.0f : _2688));
                uint _2764 = asuint(_2763);
                float _2770 = _2677 ? asfloat(_2661 & _2663) : max(_2660, _2662);
                uint _2772 = asuint(_2770);
                float _2778 = (((_2772 | _2658) & 2147483647u) == 0u) ? asfloat(_2772 & _2658) : max(_2770, _2657);
                uint _2779 = asuint(_2778);
                float _2780 = mad(_2542, _2491, mad(_2521, _2483, (_2589 || _2524) ? 0.0f : _2706));
                uint _2781 = asuint(_2780);
                float _2782 = mad(_2564, _2491, mad(_2583, _2483, (_2594 || _2524) ? 0.0f : _2709));
                uint _2783 = asuint(_2782);
                float _2784 = mad(_2565, _2491, mad(_2597, _2483, (_2599 || _2524) ? 0.0f : _2668));
                uint _2785 = asuint(_2784);
                float _2786 = mad(_2550, _2491, mad(_2592, _2483, (_2603 || _2524) ? 0.0f : _2729));
                uint _2787 = asuint(_2786);
                uint _2789 = _2761 | _2764;
                bool _2791 = (_2789 & 2147483647u) == 0u;
                float _2793 = _2791 ? asfloat(_2789) : min(_2760, _2763);
                float _2798 = _2791 ? asfloat(_2761 & _2764) : max(_2760, _2763);
                uint _2799 = asuint(_2798);
                float _2800 = mad(_2529, _2755, mad(_2555, _2705, (_2568 || _2726) ? 0.0f : _2739));
                uint _2801 = asuint(_2800);
                float _2802 = mad(_2566, _2755, mad(_2571, _2705, (_2573 || _2726) ? 0.0f : _2749));
                uint _2803 = asuint(_2802);
                precise float _2804 = _2528 * _2701;
                precise float _2807 = _2584 * _2701;
                float _2810 = mad(_2565, _2755, mad(_2597, _2705, (_2599 || _2726) ? 0.0f : _2736));
                uint _2811 = asuint(_2810);
                float _2812 = mad(_2542, _2755, mad(_2521, _2705, (_2589 || _2726) ? 0.0f : _2756));
                uint _2813 = asuint(_2812);
                float _2814 = mad(_2550, _2755, mad(_2592, _2705, (_2603 || _2726) ? 0.0f : _2746));
                uint _2815 = asuint(_2814);
                uint _2817 = _2801 | _2803;
                bool _2819 = (_2817 & 2147483647u) == 0u;
                float _2821 = _2819 ? asfloat(_2817) : min(_2800, _2802);
                uint _2824 = _2781 | _2787;
                bool _2826 = (_2824 & 2147483647u) == 0u;
                float _2828 = _2826 ? asfloat(_2824) : min(_2780, _2786);
                uint _2831 = asuint(_2828) | asuint(_2793);
                float _2835 = ((_2831 & 2147483647u) == 0u) ? asfloat(_2831) : min(_2828, _2793);
                float _2840 = _2819 ? asfloat(_2801 & _2803) : max(_2800, _2802);
                uint _2841 = asuint(_2840);
                float _2845 = _2826 ? asfloat(_2781 & _2787) : max(_2780, _2786);
                uint _2847 = asuint(_2845);
                float _2853 = (((_2847 | _2799) & 2147483647u) == 0u) ? asfloat(_2847 & _2799) : max(_2845, _2798);
                uint _2854 = asuint(_2853);
                uint _2856 = _2783 | _2785;
                bool _2858 = (_2856 & 2147483647u) == 0u;
                float _2861 = _2858 ? asfloat(_2783 & _2785) : max(_2782, _2784);
                uint _2862 = asuint(_2861);
                uint _2866 = _2813 | _2815;
                bool _2868 = (_2866 & 2147483647u) == 0u;
                float _2870 = _2868 ? asfloat(_2866) : min(_2812, _2814);
                uint _2873 = asuint(_2870) | asuint(_2821);
                float _2877 = ((_2873 & 2147483647u) == 0u) ? asfloat(_2873) : min(_2870, _2821);
                float _2882 = _2868 ? asfloat(_2813 & _2815) : max(_2812, _2814);
                uint _2884 = asuint(_2882);
                float _2890 = (((_2884 | _2841) & 2147483647u) == 0u) ? asfloat(_2884 & _2841) : max(_2882, _2840);
                uint _2891 = asuint(_2890);
                float _2894 = _2858 ? asfloat(_2856) : min(_2782, _2784);
                float _2902 = (((_2646 | _2862) & 2147483647u) == 0u) ? asfloat(_2646 & _2862) : max(_2645, _2861);
                uint _2904 = asuint(_2902);
                uint _2911 = (8u + _1967) * 16u;
                float _2918 = asfloat(heap_bab(_170).Load<uint>((min((_169 + (_2911 & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _2926 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_2911 + 4u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _2934 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_2911 + 8u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _2942 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_2911 + 12u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                uint _2943 = (10u + _1967) * 16u;
                float _2950 = asfloat(heap_bab(_170).Load<uint>((min((_169 + (_2943 & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _2958 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_2943 + 4u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _2966 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_2943 + 8u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _2975 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_2943 + 12u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _2979 = _2694 ? asfloat(_2665 & _2667) : max(_2664, _2666);
                uint _2980 = asuint(_2979);
                uint _2981 = (7u + _1967) * 16u;
                float _2988 = asfloat(heap_bab(_170).Load<uint>((min((_169 + (_2981 & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _2996 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_2981 + 4u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _3004 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_2981 + 8u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _3012 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_2981 + 12u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                uint _3013 = (9u + _1967) * 16u;
                float _3020 = asfloat(heap_bab(_170).Load<uint>((min((_169 + (_3013 & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _3028 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_3013 + 4u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _3036 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_3013 + 8u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _3044 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_3013 + 12u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                uint _3045 = (2u + _1967) * 16u;
                float _3052 = asfloat(heap_bab(_170).Load<uint>((min((_169 + (_3045 & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _3060 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_3045 + 4u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _3068 = asfloat(heap_bab(_170).Load<uint>((min((_169 + ((_3045 + 8u) & 4294967292u)), 2147483584u) >> 2u) * 4 + 0));
                float _3069 = mad(_2548, _2755, mad(_2547, _2705, (_2552 || _2726) ? 0.0f : _2804));
                uint _3070 = asuint(_3069);
                float _3071 = mad(_2520, _2755, mad(_2533, _2705, (_2535 || _2726) ? 0.0f : _2725));
                uint _3072 = asuint(_3071);
                float _3073 = mad(_2564, _2755, mad(_2583, _2705, (_2594 || _2726) ? 0.0f : _2807));
                uint _3074 = asuint(_3073);
                uint _3076 = asuint(_2640) | asuint(_2894);
                float _3080 = ((_3076 & 2147483647u) == 0u) ? asfloat(_3076) : min(_2640, _2894);
                uint _3083 = asuint(_3080) | asuint(_2835);
                precise float _3088 = 0.03125f * _1977;
                float _3090 = (_1977 == 0.0f) ? 0.0f : _3088;
                precise float _3091 = _2305 + _2303;
                uint _3093 = _3072 | _3070;
                bool _3095 = (_3093 & 2147483647u) == 0u;
                float _3097 = _3095 ? asfloat(_3093) : min(_3071, _3069);
                uint _3100 = _3074 | _2811;
                bool _3102 = (_3100 & 2147483647u) == 0u;
                float _3104 = _3102 ? asfloat(_3100) : min(_3073, _2810);
                float _3109 = _3102 ? asfloat(_3074 & _2811) : max(_3073, _2810);
                uint _3110 = asuint(_3109);
                float _3114 = _3095 ? asfloat(_3072 & _3070) : max(_3071, _3069);
                uint _3115 = asuint(_3114);
                float _3122 = (((_2634 | _2980) & 2147483647u) == 0u) ? asfloat(_2634 & _2980) : max(_2633, _2979);
                uint _3124 = asuint(_3122);
                precise float _3131 = _2304 + _2301;
                uint _3133 = asuint(_3097) | asuint(_3104);
                float _3137 = ((_3133 & 2147483647u) == 0u) ? asfloat(_3133) : min(_3097, _3104);
                uint _3140 = asuint(_3137) | asuint(_2877);
                precise float _3145 = ((((_2904 | _2854) & 2147483647u) == 0u) ? asfloat(_2904 & _2854) : max(_2902, _2853)) - (((_3083 & 2147483647u) == 0u) ? asfloat(_3083) : min(_3080, _2835));
                precise float _3146 = _3145 * 0.5f;
                float _3153 = (((_3115 | _3110) & 2147483647u) == 0u) ? asfloat(_3115 & _3110) : max(_3114, _3109);
                uint _3155 = asuint(_3153);
                precise float _3162 = ((((_3124 | _2779) & 2147483647u) == 0u) ? asfloat(_3124 & _2779) : max(_3122, _2778)) - (((_2720 & 2147483647u) == 0u) ? asfloat(_2720) : min(_2717, _2686));
                precise float _3163 = _3162 * 0.5f;
                precise float _3164 = _2306 + _2302;
                uint _3166 = 1u << (_2268 & 31u);
                precise float _3167 = ((((_3155 | _2891) & 2147483647u) == 0u) ? asfloat(_3155 & _2891) : max(_3153, _2890)) - (((_3140 & 2147483647u) == 0u) ? asfloat(_3140) : min(_3137, _2877));
                precise float _3168 = _3167 * 0.5f;
                precise float _3169 = 1.0f / _2942;
                bool _3170 = 0.0f == _2966;
                bool _3171 = 0.0f == _2950;
                bool _3172 = 0.0f == _2958;
                bool _3173 = 0.0f == _2975;
                precise float _3174 = 1.0f / _3012;
                precise float _3176 = 1.0f / _3044;
                float _3177 = asfloat(_3170 ? 953267991u : asuint(_2966));
                precise float _3178 = _3177 + _3177;
                precise float _3179 = _3169 * _3146;
                float _3183 = ((_3169 == 0.0f) || (_3146 == 0.0f)) ? 0.0f : _3179;
                precise float _3184 = _3174 * _3163;
                float _3188 = ((_3174 == 0.0f) || (_3163 == 0.0f)) ? 0.0f : _3184;
                precise float _3189 = 1.0f / _3178;
                precise float _3190 = _3176 * _3168;
                float _3194 = ((_3176 == 0.0f) || (_3168 == 0.0f)) ? 0.0f : _3190;
                uint _3195 = _2021;
                uint _3196;
                uint _3271;
                float _3308;
                uint _3309;
                float _3314;
                uint _3315;
                float _3334;
                uint _3335;
                float _3343;
                uint _3344;
                for (;;)
                {
                    _3196 = 1u + _3195;
                    float _3199 = mad(_3090, float(_3195), _235);
                    float _3200 = mad(_3090, float(_3196), _235);
                    precise float _3201 = _3199 * _2301;
                    bool _3202 = _3199 == 0.0f;
                    bool _3203 = _2301 == 0.0f;
                    precise float _3206 = _3199 * _2302;
                    bool _3207 = _2302 == 0.0f;
                    precise float _3210 = _3199 * _2303;
                    bool _3211 = _2303 == 0.0f;
                    precise float _3214 = _3199 * _2304;
                    bool _3215 = _2304 == 0.0f;
                    precise float _3218 = _3199 * _2306;
                    bool _3219 = _2306 == 0.0f;
                    precise float _3222 = _3199 * _2305;
                    bool _3223 = _2305 == 0.0f;
                    precise float _3226 = _3200 + _3199;
                    precise float _3227 = _3200 * _2302;
                    bool _3228 = _3200 == 0.0f;
                    precise float _3231 = _3200 * _2301;
                    precise float _3234 = _3200 * _2304;
                    precise float _3237 = _3200 * _2306;
                    precise float _3240 = _3226 * _3164;
                    bool _3241 = _3226 == 0.0f;
                    float _3244 = (_3241 || (_3164 == 0.0f)) ? 0.0f : _3240;
                    precise float _3245 = _3226 * _3131;
                    float _3248 = (_3241 || (_3131 == 0.0f)) ? 0.0f : _3245;
                    precise float _3249 = _3226 * _3091;
                    float _3252 = (_3241 || (_3091 == 0.0f)) ? 0.0f : _3249;
                    precise float _3253 = _3200 * _2303;
                    precise float _3256 = _3200 * _2305;
                    precise float _3259 = (-0.0f) - ((_3202 || _3219) ? 0.0f : _3218);
                    float _3260 = mad(0.25f, _3244, _3259);
                    precise float _3261 = (-0.0f) - ((_3228 || _3207) ? 0.0f : _3227);
                    float _3262 = mad(0.25f, _3244, _3261);
                    precise float _3263 = (-0.0f) - ((_3202 || _3207) ? 0.0f : _3206);
                    float _3264 = mad(0.25f, _3244, _3263);
                    precise float _3265 = (-0.0f) - ((_3228 || _3215) ? 0.0f : _3234);
                    float _3266 = mad(0.25f, _3248, _3265);
                    precise float _3267 = (-0.0f) - ((_3228 || _3219) ? 0.0f : _3237);
                    float _3268 = mad(0.25f, _3244, _3267);
                    precise float _3269 = (-0.0f) - ((_3202 || _3215) ? 0.0f : _3214);
                    float _3270 = mad(0.25f, _3248, _3269);
                    _3271 = asuint(_3270);
                    precise float _3272 = _3260 * _3260;
                    precise float _3275 = (-0.0f) - ((_3228 || _3203) ? 0.0f : _3231);
                    float _3276 = mad(0.25f, _3248, _3275);
                    precise float _3277 = _3262 * _3262;
                    precise float _3280 = (-0.0f) - ((_3202 || _3203) ? 0.0f : _3201);
                    float _3281 = mad(0.25f, _3248, _3280);
                    precise float _3282 = _3264 * _3264;
                    precise float _3285 = _3268 * _3268;
                    precise float _3288 = (-0.0f) - ((_3202 || _3223) ? 0.0f : _3222);
                    float _3289 = mad(0.25f, _3252, _3288);
                    precise float _3291 = (-0.0f) - ((_3228 || _3211) ? 0.0f : _3253);
                    float _3292 = mad(0.25f, _3252, _3291);
                    precise float _3295 = (-0.0f) - ((_3202 || _3211) ? 0.0f : _3210);
                    float _3296 = mad(0.25f, _3252, _3295);
                    precise float _3297 = (-0.0f) - ((_3228 || _3223) ? 0.0f : _3256);
                    float _3298 = mad(0.25f, _3252, _3297);
                    float _3300 = mad(_3289, _3289, mad(_3270, _3270, (_3260 == 0.0f) ? 0.0f : _3272));
                    uint _3301 = asuint(_3300);
                    float _3302 = mad(_3292, _3292, mad(_3276, _3276, (_3262 == 0.0f) ? 0.0f : _3277));
                    uint _3303 = asuint(_3302);
                    float _3304 = mad(_3296, _3296, mad(_3281, _3281, (_3264 == 0.0f) ? 0.0f : _3282));
                    uint _3305 = asuint(_3304);
                    precise float _3306 = 0.25f * _3244;
                    _3308 = (_3244 == 0.0f) ? 0.0f : _3306;
                    _3309 = asuint(_3308);
                    float _3310 = mad(_3298, _3298, mad(_3266, _3266, (_3268 == 0.0f) ? 0.0f : _3285));
                    uint _3311 = asuint(_3310);
                    precise float _3312 = 0.25f * _3252;
                    _3314 = (_3252 == 0.0f) ? 0.0f : _3312;
                    _3315 = asuint(_3314);
                    float _3322 = (((_3305 | _3303) & 2147483647u) == 0u) ? asfloat(_3305 & _3303) : max(_3304, _3302);
                    uint _3324 = asuint(_3322);
                    float _3330 = (((_3324 | _3301) & 2147483647u) == 0u) ? asfloat(_3324 & _3301) : max(_3322, _3300);
                    uint _3331 = asuint(_3330);
                    precise float _3332 = 0.25f * _3248;
                    _3334 = (_3248 == 0.0f) ? 0.0f : _3332;
                    _3335 = asuint(_3334);
                    _3343 = sqrt((((_3331 | _3311) & 2147483647u) == 0u) ? asfloat(_3331 & _3311) : max(_3330, _3310));
                    _3344 = asuint(_3343);
                    uint _3459;
                    uint _3460;
                    uint _3461;
                    uint _3462;
                    uint _3463;
                    if (_2258)
                    {
                        precise float _3345 = _3060 - _3308;
                        precise float _3346 = _3052 - _3334;
                        precise float _3347 = _3068 - _3314;
                        precise float _3348 = _3345 * _3345;
                        bool _3349 = _3345 == 0.0f;
                        float _3352 = mad(_3347, _3347, mad(_3346, _3346, _3349 ? 0.0f : _3348));
                        float _3353 = rsqrt(_3352);
                        float _3354 = sqrt(_3352);
                        precise float _3356 = _3353 * _3346;
                        bool _3357 = _3353 == 0.0f;
                        precise float _3361 = _3353 * _3345;
                        uint _3365 = asuint(_3354) | _3344;
                        float _3369 = ((_3365 & 2147483647u) == 0u) ? asfloat(_3365) : min(_3354, _3343);
                        precise float _3371 = _3353 * _3347;
                        precise float _3376 = mad((_3357 || (_3346 == 0.0f)) ? 0.0f : _3356, _3369, _3334) - _3052;
                        precise float _3378 = mad((_3357 || _3349) ? 0.0f : _3361, _3369, _3308) - _3060;
                        precise float _3379 = _3376 * _3004;
                        bool _3380 = _3376 == 0.0f;
                        precise float _3384 = _3376 * _2996;
                        precise float _3388 = mad((_3357 || (_3347 == 0.0f)) ? 0.0f : _3371, _3369, _3314) - _3068;
                        precise float _3389 = _3376 * _2988;
                        float _3396 = mad(_3388, _3036, mad(_3378, _2934, (_3380 || (_3004 == 0.0f)) ? 0.0f : _3379));
                        float _3397 = mad(_3388, _3028, mad(_3378, _2926, (_3380 || (_2996 == 0.0f)) ? 0.0f : _3384));
                        float _3398 = mad(_3388, _3020, mad(_3378, _2918, (_3380 || (_2988 == 0.0f)) ? 0.0f : _3389));
                        precise float _3401 = (-0.0f) - _2966;
                        float _3402 = mad(_3401, _3397, mad(_2958, _3396, 1.0f));
                        precise float _3403 = 4.0f * _3397;
                        precise float _3406 = _3402 * _3402;
                        precise float _3411 = sqrt(mad((_3397 == 0.0f) ? 0.0f : _3403, _3177, (_3402 == 0.0f) ? 0.0f : _3406)) - _3402;
                        precise float _3412 = _3411 * _3189;
                        float _3416 = ((_3411 == 0.0f) || (_3189 == 0.0f)) ? 0.0f : _3412;
                        precise float _3419 = _3416 * _3416;
                        precise float _3422 = 1.0f / mad(_3416, _2966, 1.0f);
                        precise float _3423 = _3396 * _3422;
                        float _3427 = ((_3396 == 0.0f) || (_3422 == 0.0f)) ? 0.0f : _3423;
                        precise float _3430 = 1.0f / mad(_3427, _2950, mad(_3416, _2975, 1.0f));
                        precise float _3431 = _3398 * _3430;
                        float _3435 = ((_3398 == 0.0f) || (_3430 == 0.0f)) ? 0.0f : _3431;
                        precise float _3438 = (-0.0f) - sqrt(mad(_3435, _3435, mad(_3427, _3427, (_3416 == 0.0f) ? 0.0f : _3419)));
                        float _3440 = saturate(mad(_3012, _3438, _3012));
                        float _3442 = saturate(mad(_2942, _3438, _2942));
                        float _3444 = saturate(mad(_3044, _3438, _3044));
                        precise float _3445 = _3442 * _3440;
                        float _3449 = ((_3442 == 0.0f) || (_3440 == 0.0f)) ? 0.0f : _3445;
                        precise float _3451 = _3449 * _3444;
                        float _3455 = ((_3449 == 0.0f) || (_3444 == 0.0f)) ? 0.0f : _3451;
                        _3459 = asuint(_3455);
                        _3460 = asuint(_3449);
                        _3461 = uint(0.0f < _3455);
                        _3462 = asuint(_3398);
                        _3463 = 0u;
                    }
                    else
                    {
                        _3459 = _3344;
                        _3460 = _3315;
                        _3461 = _3309;
                        _3462 = _3335;
                        _3463 = _3271;
                    }
                    uint _3564;
                    uint _3565;
                    if (_2258)
                    {
                        _3564 = _3461;
                        _3565 = _3463;
                    }
                    else
                    {
                        precise float _3465 = asfloat(_3461) - _3060;
                        precise float _3467 = asfloat(_3462) - _3052;
                        precise float _3469 = asfloat(_3460) - _3068;
                        float _3470 = asfloat(_3459);
                        precise float _3471 = _3470 + _3163;
                        precise float _3472 = _3465 * _2506;
                        bool _3473 = _3465 == 0.0f;
                        precise float _3476 = _3465 * _2486;
                        precise float _3479 = _3465 * _2701;
                        float _3485 = mad(_3469, _2512, mad(_3467, _2499, (_3473 || _2536) ? 0.0f : _3472));
                        uint _3486 = asuint(_3485);
                        bool _3491 = abs(_3485) <= _3471;
                        precise float _3492 = _3470 + _3146;
                        precise float _3495 = _3470 + _3168;
                        float _3498 = abs(mad(_3469, _2491, mad(_3467, _2483, (_3473 || _2524) ? 0.0f : _3476)));
                        float _3501 = abs(mad(_3469, _2755, mad(_3467, _2705, (_3473 || _2726) ? 0.0f : _3479)));
                        uint _3509 = uint(4294967295u == (_3491 ? ((_3491 && ((_3498 <= asfloat(_3491 ? asuint(_3492) : 0u)) && (_3501 <= asfloat(_3491 ? asuint(_3495) : _3486)))) ? 4294967295u : 0u) : 0u));
                        uint _3653;
                        uint _3654;
                        if (_2260 ? (_3170 ? (_3171 ? (_3172 ? (!_3173) : true) : true) : true) : true)
                        {
                            _3653 = _3509;
                            _3654 = 0u;
                        }
                        else
                        {
                            precise float _3515 = _3163 - _3470;
                            precise float _3516 = _3515 - _3188;
                            uint _3556;
                            if (asfloat(2147483647u & _3486) <= max_zero(_3516))
                            {
                                precise float _3524 = _3146 - _3470;
                                precise float _3525 = _3524 - _3183;
                                bool _3531 = _3498 <= max_zero(_3525);
                                precise float _3532 = _3168 - _3470;
                                precise float _3536 = asfloat(_3531 ? asuint(_3532) : _3459) - _3194;
                                uint _3538 = _3531 ? asuint(_3536) : _3459;
                                _3556 = _3531 ? ((_2260 && (_3170 && (_3171 && (_3172 && (_3173 && (_3531 && (_3501 <= asfloat(_3531 ? asuint(max_zero(asfloat(_3538))) : _3459)))))))) ? 4294967295u : 0u) : 0u;
                            }
                            else
                            {
                                _3556 = 0u;
                            }
                            _3653 = _3509;
                            _3654 = uint(_2260 && (_3170 && (_3171 && (_3172 && (_3173 && (4294967295u == _3556))))));
                        }
                        _3564 = _3653;
                        _3565 = _3654;
                    }
                    if (0u != _3564)
                    {
                        uint _3569 = (_3195 << 2u) + (_3195 << 1u);
                        uint _3571 = 1u << (_3195 & 31u);
                        uint _3583 = slot_b60;
                        uint _3586 = min(_58, 2147483584u);
                        or_tex3d(_3583, uint3(_3586, _57, _3569 + _2268), _2270);
                        or_tex3d(_3583, uint3(_3586, _57, 5u + _3569), _3166);
                        or_tex2d(slot_b80, uint2(_3586, _57), _3571);
                        if (0u != _3565)
                        {
                            or_tex2d(slot_b40, uint2(_3586, _57), _3571);
                        }
                    }
                    if (_3196 > _2020)
                    {
                        break;
                    }
                    else
                    {
                        _3195 = _3196;
                        continue;
                    }
                }
            }
        }
    }
}

void main(SPIRV_Cross_Input stage_input)
{
    gl_FragCoord = stage_input.gl_FragCoord;
    gl_FragCoord.w = 1.0 / gl_FragCoord.w;
    TEXCOORD_3 = stage_input.TEXCOORD_3;
    frag_main();
}
