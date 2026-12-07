// b8f3f7979d6bbc50, compute: CS_WriteRasterClassificationResults_71bbdf9d_Wrapped. Sorts the screen's 16 x 16
// tiles into the lists of their classes: one thread a tile, 1024 a group (16 console waves of 64).
//
// The tile: gid = (s6 << 10) + v0 (0x24; s6 the group, plus the first group of this part, Other(260)); its
// x = gid % s10 and y = gid / s10 (0x50-0xc4, the console's division by the reciprocal; s8, s9, s10 = dwords
// 0-2 of table 1 +0x60's constants, 0x2c-0x44). A thread with 16 x < f17 and 16 y < f18 (floats at bytes 68,
// 72 of table 1 +0x0, 0xa4, 0xdc-0xf4) and gid < s9 (0x10c) reads its word, element 2 s9 + gid of table 0
// +0x780's typed buffer (0x114, 0x124), and is live: the others leave EXEC for good (0x12c, 0x130), and a
// console wave with no live lane ends (0x134).
//
// Its classes (0x138-0x280), none unless bit 0 of the word is set: with A = !bit9 && (bit4 || bit 8 of s8),
//   bit1 == 0: bit11 ? (bit10 ? 15 : A ? 12 : 10) : (bit10 ? 6 : A ? 3 : 1)
//   bit1 == 1: bit11 ? (A ? (bit10 ? 14 : 11) : (bit10 ? 13 : 9)) : (A ? (bit10 ? 5 : 2) : (bit10 ? 4 : 0))
// and a second one, 18 + bit6 + (bit13 ? 2 : 0), when bit2 or bit13 is set; a mask of 25 bits (classes 0-24).
//
// The lists (0x28c-0x110c): thread 0, if live, clears group-shared dwords 0-799 (0x28c-0xf2c); a barrier
// (0xf34); per class c the console wave's count of its live lanes in c goes to dword c * 32 + w (w = v0 >> 6;
// the first live lane writes it, 0xf80-0xf9c) and each lane keeps the count of those below it (mbcnt, 0xf6c,
// 0xf7c); a barrier (0xfbc); thread 0, if live, makes the counts of each class exclusive sums over the 16
// waves (0xfe8-0x1024) and puts the group's first element of class c, the dword at element s6, byte 4 c of
// table 1 +0x40, into dword 800 + c (0x1028-0x1048); a barrier (0x105c); then each live thread, per class c
// of its mask, stores (y << 8) | x | (word << 16) in the four components of table 0 +0x780's typed buffer at
// element (dword c of table 1 +0x20) + dword 800 + c + dword c * 32 + w + its count below (0x1060-0x110c).
// The program writes memory there alone.
//
// The interface is the translation's: user data b0 space0, 8 dwords (4: table 0, root parameter 0; 5: table 1,
// root parameter 1; 6: Other(260)); t252, t253 space1; views from the heap typed as the translation's handles
// (table 0 +0x780 RWBuffer<float4>, read .x and written whole; table 1 +0x0 a raw SRV; +0x20 and +0x40 raw
// UAVs, read only, their strides 8 and 100 the translation's, from the container's resource entries; +0x60 a
// constant view read as raw bytes, README "Descriptors"). [numthreads(1024, 1, 1)] and
// [WaveSize(32)] as the translation: the code takes host waves of 32.
//
// Written from the console program's listing (its disassembly; addresses
// are the console program's), with the translation
// as its reference.
//
// The threads are numbered as the translation numbers them: dword 928 counts the host waves as they come, a
// barrier, and each host wave's lanes are console threads first..first + 31. The console's counts are over
// its wave of 64: here each host wave counts its own 32 lanes (WaveActiveCountBits, and WavePrefixCountBits
// for the lanes below), and the two host waves of a console wave add theirs through xch: each writes its 25
// counts and whether it has a live lane before the barrier 0xf34, and after it reads the other's. The upper
// host wave's lanes add the lower one's count to their own below; the console wave's first live lane, in the
// lower host wave if it has one, writes the sum.
//
// What the translation had and this file does not:
// - its meetings: the barriers around each of thread 0's clears (0x2ac-0xf24) and each pass of its sums
//   (0xfe8-0x1024), and the exchanges of the two host waves of a console wave in each pass of the counts
//   (0xf3c-0xfb4). The clears and the sums are thread 0's alone, at dwords no other lane reads or writes until
//   the barrier after them (0xf34, 0x105c), which stays. The counts' exchange needs one meeting for all
//   classes, the barrier 0xf34 (above).
// - its whole-group tests (WaveActiveAnyTrue and the exchange of the host waves' flags) for the console's
//   skips: each lane's own branch. 0xfc (the load) and 0x1090 (a class's store): no operation across lanes
//   between the branch and its target. 0x28c and 0xfc4: thread 0 alone runs the code they skip. 0x134 (a
//   console wave with no live lane ends; in the translation both its host waves return): here its threads go
//   on to the barriers but are not live, and every operation of the code after 0x134 that crosses lanes takes
//   `live` among its operands (the ballot, the counts, the writer), so a thread that is not live adds nothing,
//   as a lane out of EXEC adds nothing on the console; everything else after it runs under `live`, or under
//   thread 0's test.
// - the first-lane read of the reciprocal (0x68): the lane's own value, made from s10 alone (0x44-0x64). The
//   first-lane read and the read of the first live lane in the sums (0x1014): the lane's own value; thread 0
//   alone runs there.
// - the guard of 4,096 passes on each loop. The loops' own stops: the counts at 25 classes (0xfb0
//   s_cmp_eq_u32 s5, 25), the sums at 16 waves (0xffc s_cmp_gt_u32 s10, 15) and 25 classes (0x1034), the
//   stores at 25 classes (0x1108); the loops over classes are unrolled.
// - each slot read from its list at every use: read once, where the console loads the descriptor (table 1
//   +0x60 0x2c, table 0 +0x780 0x38, table 1 +0x0 0x80, table 1 +0x40 0xfc8, table 1 +0x20 0x1060), and the
//   shifts with them; table 0 +0x780 is one handle for the load (0x124) and the stores (0x10f4), as the
//   console's one descriptor s[12:15].
// - thread 0's clears and sums done by thread 0: by thread t the clear of dword t (t < 800) and the sums of
//   class t (t < 25), each under thread 0's test, which every thread makes for itself (gid = s6 << 10 through
//   the same division, compares and count). Each class's sums touch only its own dwords (c * 32 + w for w up
//   to 15, 800 + c); the dwords and their values are the console's.
// - the barriers' order of all memory (AllMemoryBarrierWithGroupSync): each orders group-shared memory alone.
//   Every buffer read before a barrier has its value used before it (the word in the mask and the counts'
//   exchange, the first elements in dwords 800-824), and every buffer write follows the last barrier.
// - bounds: the read of a table's list, none; the shift's index into t253, min 2097151
//   alone; table 1 +0x0's offsets, none: the console's are the literal 0x44 and 0x48 (0xa4); table 1 +0x20's,
//   none: 8 c with c up to 24 (0x1108) and the shift at most 12.
// Bounds kept: a slot from a list, min 999999; the constant view's offset, min 2147483584; table 1 +0x40's
// offset, 100 s6 + 4 c (s6 not bounded in the listing), the wrap test and min 2147483584; the typed buffer's
// elements, 2 s9 + gid and the sum at 0x10ec (s9 and the dwords of table 1 +0x20 and +0x40 not bounded in the
// listing), min 134217727.
// - the legacy multiply's test for a zero operand in the division (0x5c): the plain product. Its operands are
//   the literal 0x4f7ffffe and 1 / float(s10), which is never zero (float(s10) is finite), so the test never
//   gave its +0.
//
// Kept from the translation, as it has them: its numbering of the threads (above); the division as the console
// makes it (0x50-0xc4); `precise` on the float operations.
//
// Not established:
// - The numbering of the threads: the conversion rules let it go for a group of one console wave; this group is 16, and
//   whether the host's lanes of a wave are always 32 consecutive threads of the group is not shown here.
// - Thread 0: the console clears and sums only when thread 0 is live; when it is not, the counts of the live
//   waves stay raw and dwords 800-824 hold what group-shared memory held, here as on the console (whose
//   contents are not the host's). Thread 0 can be not live while another is only through the x test (x of
//   s6 << 10 past f17 while a later thread's row wraps to x = 0), which depends on s10 and f17, not read.
// - The console's v_rcp_iflag_f32 (0x58) is an approximation; here, as in the translation, a division. The
//   corrections (0x98-0xc4) make the quotient exact for s10 != 0; for s10 == 0 the result is the host's
//   conversion of +inf.
// - The typed buffer is read and written as the translation types it, RWBuffer<float4>, the word as the bits
//   of x: that the bits reach the texel unchanged rests on the format of the host's view.
// - The strides of table 1 +0x40 and +0x20 (100, 8) are the translation's, not read in the listing (they are
//   the console descriptors').
// - The bounds kept above, for want of a bound in the listing.

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };   // ud[1].x table 0 (dword 4), .y table 1 (dword 5), .z Other(260)

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);

static const uint MAX_BYTE = 2147483584u;
static const uint MAX_ELEMENT = 134217727u;

// The console's group-shared dwords: 0..799 the counts, dword c * 32 + w for class c and console wave w
// (0xf90, 0x1000), then their exclusive sums over the waves (0x101c); 800..824 the group's first element per
// class (0x1048, offset 3200). 928: the translation's count of the group's host waves.
groupshared uint lds[929];
// Per host wave h (0..31): dwords h * 26 + c its count of lanes in class c, h * 26 + 25 whether it has a live
// lane; written before the barrier 0xf34, read after it by the other host wave of the console wave.
groupshared uint xch[32 * 26];

// The heap slot of the list entry for byte b of a table (its user-data dword's value).
uint list_word(uint table, uint b) { return table_lists.Load(((table + b) >> 5u) << 2u); }
// The bytes the raw view at slot e begins before the title's view.
uint view_shift(uint e) { return view_shifts.Load(min(e, 2097151u) << 2u); }

// n / d and n % d as the console divides (0x50-0xc4): the reciprocal of d scaled (0x50-0x64), one step
// (0x6c-0x74), the quotient (0x78) and two corrections (0x98-0xc4).
void divide(uint n, uint d, out uint q, out uint r)
{
    precise float rd = 1.0f / float(d);
    precise float rds = 4294966784.0f * rd;
    uint e = uint(rds);
    q = uint((uint64_t(n) * uint64_t(e + uint((uint64_t(e) * uint64_t((0u - d) * e)) >> 32ull))) >> 32ull);
    r = n - q * d;
    if (d <= r) { r -= d; q += 1u; }
    if (d <= r) { r -= d; q += 1u; }
}

[numthreads(1024, 1, 1)]
[WaveSize(32)]
void main(uint3 group_id : SV_GroupID)
{
    uint4 u = ud[1u];
    uint table0 = u.x;
    uint table1 = u.y;
    uint group = group_id.x + u.z;              // s6

    // The translation's numbering of the console's threads: host wave by host wave, in the order they come.
    lds[928u] = 0u;
    GroupMemoryBarrierWithGroupSync();
    uint first;
    InterlockedAdd(lds[928u], (WaveGetLaneIndex() == 0u) ? 32u : 0u, first);
    uint t = (WaveReadLaneFirst(first) + WaveGetLaneIndex()) % 1024u;   // v0
    uint lane = WaveGetLaneIndex();
    uint host_wave = t >> 5u;                   // 0..31
    uint w = t >> 6u;                           // the console wave, 0..15 (0xf38)
    bool upper = (host_wave & 1u) != 0u;        // the console wave's lanes 32..63

    uint gid = (group << 10u) + t;              // 0x24

    // 0x2c-0x44: table 1 +0x60, constants: s8 = .x, s9 = .y (the count), s10 = .z (tiles in a row).
    uint ce = list_word(table1, 96u);
    bool ce_heap = (ce >> 31u) != 0u;
    ByteAddressBuffer cv = ResourceDescriptorHeap[min(ce_heap ? HEAP_VIEW_SLOT : ce, NULL_SLOT)];
    uint4 k = cv.Load4(min(ce_heap ? (ce << 4u) : 0u, MAX_BYTE));
    uint count = k.y;
    uint width = k.z;
    // 0x38: table 0 +0x780, the typed buffer read at 0x124 and written at 0x10f4.
    RWBuffer<float4> words = ResourceDescriptorHeap[min(list_word(table0, 1920u), NULL_SLOT)];

    uint x, y;
    divide(gid, width, y, x);                   // v1 = x, v2 = y

    // 0x80, 0xa4, 0xdc-0xf8: table 1 +0x0, the floats at bytes 68 and 72.
    uint se = list_word(table1, 0u);
    uint ss = view_shift(se);
    ByteAddressBuffer sv = ResourceDescriptorHeap[min(se, NULL_SLOT)];
    float edge_x = asfloat(sv.Load(68u + ss));
    float edge_y = asfloat(sv.Load(72u + ss));
    bool in_x = edge_x > float(x << 4u);
    bool in_y = edge_y > float(y << 4u);

    // 0xfc-0x130: a thread inside both and below the count reads its word, element 2 s9 + gid of table 0
    // +0x780's typed buffer; it alone is live after 0x130 (the others are never in EXEC again).
    bool live = false;
    uint word = 0u;
    if (in_x && in_y && gid < count)
    {
        word = asuint(words[min((count << 1u) + gid, MAX_ELEMENT)].x);
        live = true;
    }

    // Thread 0's test (0xfc-0x130 for gid = s6 << 10), which every thread makes for itself: thread 0 alone
    // clears the counts (0x28c-0xf2c) and makes their sums (0xfc0-0x1050), and only when it is live.
    uint x0, y0;
    divide(group << 10u, width, y0, x0);
    bool live0 = edge_x > float(x0 << 4u) && edge_y > float(y0 << 4u) && (group << 10u) < count;

    // 0x138-0x280: its classes, at most two, as a mask.
    uint mask = 0u;
    if (live && (word & 1u) != 0u)
    {
        bool b10 = ((word >> 10u) & 1u) != 0u;
        bool b11 = ((word >> 11u) & 1u) != 0u;
        bool b13 = ((word >> 13u) & 1u) != 0u;
        bool a = (word & 0x200u) == 0u && ((word & 16u) | ((k.x >> 8u) & 1u)) != 0u;   // 0x154, 0x168, 0x1c4
        uint c0;
        if ((word & 2u) == 0u)                  // 0x1cc
        {
            if (b11) c0 = b10 ? 15u : (a ? 12u : 10u);                                    // 0x1d8, 0x1e0
            else c0 = b10 ? 6u : (a ? 3u : 1u);                                           // 0x1ec, 0x1f4
        }
        else
        {
            if (b11) c0 = a ? (b10 ? 14u : 11u) : (b10 ? 13u : 9u);                       // 0x208-0x21c
            else c0 = a ? (b10 ? 5u : 2u) : (b10 ? 4u : 0u);                              // 0x228, 0x230
        }
        mask = 1u << c0;                        // 0x25c, 0x270
        if ((word & 0x2004u) != 0u)             // 0x190, 0x1b0, 0x240
        {
            uint c1 = (((word >> 6u) & 1u) | 18u) + (b13 ? 2u : 0u);                      // 0x244-0x254
            mask |= 1u << c1;                   // 0x278, 0x280
        }
    }

    // 0xf3c-0xfb4, the counts: per class, each host wave's count of its live lanes in the class and, per
    // lane, of those below it; the console's are over its wave of 64, the two host waves of it together.
    uint below[25];
    uint live_lanes = WaveActiveBallot(live).x;
    [unroll]
    for (uint c = 0u; c < 25u; c += 1u)         // 0xfb0
    {
        bool in_c = live && (mask & (1u << c)) != 0u;
        below[c] = WavePrefixCountBits(in_c);
        uint n = WaveActiveCountBits(in_c);
        if (lane == 0u)
            xch[host_wave * 26u + c] = n;
    }
    if (lane == 0u)
        xch[host_wave * 26u + 25u] = (live_lanes != 0u) ? 1u : 0u;

    // 0x28c-0xf2c: the counts cleared, dwords 0 to 799, when thread 0 is live.
    if (live0 && t < 800u)
        lds[t] = 0u;
    GroupMemoryBarrierWithGroupSync();          // 0xf34

    // 0xf6c-0xf9c: the first live lane of the console wave writes its count per class.
    uint lower_wave = (host_wave & ~1u) * 26u;
    uint upper_wave = lower_wave + 26u;
    bool writer = live && lane == firstbitlow(live_lanes) && (!upper || xch[lower_wave + 25u] == 0u);
    if (writer)
    {
        [unroll]
        for (uint c = 0u; c < 25u; c += 1u)
            lds[(w + (c << 5u))] = xch[lower_wave + c] + xch[upper_wave + c];
    }
    GroupMemoryBarrierWithGroupSync();          // 0xfbc

    // 0xfc0-0x1050, when thread 0 is live, class c by thread c: the counts made exclusive sums over the 16
    // waves (0xffc), and the group's first element, the dword at element s6, byte 4 c of table 1 +0x40 (its
    // stride 100; descriptor 0xfc8, load 0x1038).
    if (live0 && t < 25u)
    {
        uint c = t;
        uint sum = 0u;
        [unroll]
        for (uint v = 0u; v < 16u; v += 1u)
        {
            uint at = v + (c << 5u);
            uint n = lds[at];
            lds[at] = sum;
            sum += n;
        }
        uint be = list_word(table1, 64u);
        uint bs = view_shift(be);
        RWByteAddressBuffer bv = ResourceDescriptorHeap[min(be, NULL_SLOT)];
        uint off = group * 100u + (c << 2u);
        uint off_s = off + bs;
        lds[800u + c] = bv.Load(min(off_s < bs ? off : off_s, MAX_BYTE));
    }
    GroupMemoryBarrierWithGroupSync();          // 0x105c

    // 0x1060-0x110c: per class of the thread, its element: the class's first, dword 2 c of table 1 +0x20
    // (stride 8; descriptor 0x1060, load 0x10b8), plus the group's, the wave's and the lane's; there the word
    // (y << 8) | x | (word << 16), in the four components of table 0 +0x780's typed buffer.
    if (live)
    {
        uint fe = list_word(table1, 32u);
        uint fs = view_shift(fe);
        RWByteAddressBuffer fv = ResourceDescriptorHeap[min(fe, NULL_SLOT)];
        uint value = (y << 8u) | x | (word << 16u);
        [unroll]
        for (uint c = 0u; c < 25u; c += 1u)     // 0x1108
        {
            if ((mask & (1u << c)) != 0u)
            {
                uint first_c = fv.Load((c << 3u) + fs);
                uint in_wave = below[c] + (upper ? xch[lower_wave + c] : 0u);
                uint at = first_c + lds[800u + c] + lds[w + (c << 5u)] + in_wave;
                words[min(at, MAX_ELEMENT)] = asfloat(uint4(value, value, value, value));
            }
        }
    }
}
