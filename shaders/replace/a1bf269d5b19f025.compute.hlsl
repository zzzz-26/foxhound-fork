// a1bf269d5b19f025, compute: CS_SortRayTiles, the scattering chain's sort of the classified ray-tile lists
// (pass_scattering_classify_sort_ray_tiles 0x143274DC0 dispatches it, (32, 1, 1)). Group g sorts list g:
// its count at byte g * 32 of table 1 +0x0's buffer (0x60), its words from element c0 * g * c1 (table 0
// +0xca0's constants at 0x970 and 0x974, 0x80-0x90) of table 1 +0x40's buffer B, with table 1 +0x20's
// buffer A for the pass between. Two passes of a radix sort, each a histogram of 256 bins in LDS bytes 0 to
// 1023, an exclusive scan of it into bytes 1280 to 2303, and a scatter by an LDS add that returns each
// word's place: B by byte 2 of the inverted word into A (0xb8-0x308), then A by byte 3 of the inverted word
// back into B (0x330-0x534). The scatter writes the word as the x of the element at its place, keeping that
// element's y, z and w (buffer_load_format_xyzw then buffer_store_format_xyzw, 0x2dc-0x2f4, 0x50c-0x524).
// Words with the same byte take their places in the order of their LDS adds (0x2cc, 0x4fc).
//
// Threads. Thread t = (g << 8) + its index in the group (0x24) takes the words [c t, min(n, c t + c)) of the
// list, c = (n + 255) >> 8 (0x98-0xb4). The index is across the dispatch: in groups 1 to 31 it is at least
// 256, so the range is empty while c t stays below 2^32 for every t of those groups (c up to 524,352, n up
// to 134,234,112); then no thread of those groups loads, adds or stores a word (every access to A and B
// and every LDS add is in the four loops, under that range: 0xb8, 0x27c, 0x330, 0x4b8; the count's load
// and the constants' are made by every group). The scan is the console's:
// thread t reads bin t, at LDS byte 4 t (0x12c), its console wave (64 threads, slot t >> 6) makes the
// exclusive prefix (DPP, 0x138-0x1a8), lane 63 writes the wave's total at byte 1028 + 4 (t >> 6) (0x1d4),
// thread 0 adds them up at bytes 1024 to 1036 (0x1f8-0x240), and thread t writes its bin's start at byte
// 1280 + 4 t (0x268). Those addresses are made from t too, so in groups 1 and up they lie higher: in group
// 1 the bins read are bytes 1024 to 2044 (over the totals and the bins' starts) and the starts written run
// from 2304 past the program's LDS (2560 bytes, COMPUTE_PGM_RSRC2 0x2808c bits 15-23: 5 granules of 512);
// group 2's bins run past it from 2048; from group 3 on both are wholly past it, where the console reads 0
// and drops the write; the totals' bytes, 1024 and 1028 + 4 (t >> 6), stay inside it in every group. Here
// every access whose address is made from t goes through `lds_ld` / `lds_st` at the
// console's byte address, which give 0 and drop the write past dword 640; the bins (0x10c, 0x37c: a byte
// times 4), their starts (0x2cc, 0x4fc: 1280 + a byte times 4) and thread 0's bytes 1024 to 1036 lie inside
// it and are plain.
//
// Lanes. No wave operation: the console wave's prefix (the DPP scan, 0x138-0x1a8) is each thread's sum of
// the bins its wave's lower lanes read (bytes 4 (t & ~63) to 4 t - 4), the console lane is t & 63 and its
// wave the 64 threads t >> 6 (the slot the program writes and reads, 0x1d0, 0x248). A group barrier of
// ours stands between those reads and lane 63's write: on the console a wave's reads come before its own
// lane 63's write (0x12c, 0x1d4), and in group 1 that write's byte is a bin some lane reads (dwords 261 to
// 264: its own wave's for the first, and for the other three a bin of the group's first wave, which the
// console does not order against the write; every value there is 0 while the ranges are empty). So what makes a
// host wave does not matter, and the translation's count of host waves and its meetings are not here. The
// count's first-lane read (0x94) is the thread's own value: the load's address is the group's (0x60, `off`
// and s7). Each console skip of a wave with no lane in it (0xbc, 0x1f4, 0x280, 0x334, 0x43c, 0x4bc) is each
// thread's own branch: what they skip does nothing in a wave with no lane in it and leaves no scalar that
// is read behind it (the loops' LDS adds are each lane's own, under its range; the v_readfirstlane at
// 0x210 and 0x458 runs under the one lane of thread 0, and reads its own value).
//
// Loops: no guard of the translation's. Each list loop counts i from c t up by one and ends at i == the
// range's end (0x114, 0x2fc, 0x384, 0x52c), which it starts below; thread 0's loops end after their third
// pass (0x224, 0x46c). Barriers: the console's ten, each a group barrier, but 0x32c, which also orders
// memory: the console waits for pass 1's stores there (0x328 s_waitcnt_vscnt) and pass 2 reads A after it.
// Each slot is read from its list once, where the console loads its descriptor (0x2c, 0x44, 0x4c, 0x74).
//
// Bounds: the read of a table's list, none; a slot from a list, min 999999; the
// shift's index into t253, min 2097151 alone (the second, 2147483584, is redundant after it); the count's
// offset, g * 32 from the group's id, which the listing does not bound: the wrap test and min 2147483584;
// the constant view's offset, min 2147483584 alone, as the translation has it; the elements of A and B,
// c0 * g * c1 plus a word's index or place, which the listing does not bound: min 134217727.
//
// The interface is the translation's: user data b0 space0, 8 dwords (4: table 0, root parameter 0; 5: table
// 1, root parameter 1; 6: the first group, Other(260)); t252, t253 space1; views from the heap at the slots
// the lists give, typed as the translation's handles (table 1 +0x0 a raw UAV, +0x20 and +0x40
// RWBuffer<float4>, table 0 +0xca0 a constant view read as raw bytes, README "Descriptors"). Written by
// hand from the console code (its disassembly; offsets are the console
// program's), with the translation the cross-check.
//
// Not established:
// - what reads the sorted lists' order. Words with the same byte go in the order of their LDS adds: on the
//   console that of its four waves of 64, which nothing in the program fixes, and within one add of a
//   wave, of its lanes; on the host that of its own waves. A pass is not stable, so the order of words
//   with the same byte 3 is not that of byte 2 either; the host gives one such order, not the console's;
// - what the console does at an LDS address past its allocation: here a read gives 0 and a write or an add
//   is dropped (the RDNA rule), and an address that passes 2^32 wraps. It matters only to groups past 0,
//   whose LDS reaches no store while n is at most 134,234,112; past that, their threads' ranges wrap, and on
//   the console those groups would read LDS no thread wrote;
// - that the console's waves are the group's threads in runs of 64 by index (the hardware's), which the
//   program's slot t >> 6 rests on;
// - A and B are read and written as the translation types them, RWBuffer<float4>, the word as the bits of
//   x: the y, z and w a scatter keeps are what the host's view gives, and a word's bits pass a float
//   format unchanged only if the view's format keeps them; the console's buffer_*_format use the
//   descriptor's format, which the listing does not show.
//
// Names are from what the console code does with each value; what the title calls them is not known.

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);

static const uint MAX_BYTE = 2147483584u;
static const uint MAX_ELEMENT = 134217727u;

uint table_entry(uint table, uint b) { return table_lists.Load(((table + b) >> 5u) << 2u); }

// Table 1 +0x20 (A) and +0x40 (B): element i of the typed view at a slot.
float4 list_load(uint slot, uint i) { RWBuffer<float4> v = ResourceDescriptorHeap[slot]; return v[min(i, MAX_ELEMENT)]; }
void list_store(uint slot, uint i, float4 x) { RWBuffer<float4> v = ResourceDescriptorHeap[slot]; v[min(i, MAX_ELEMENT)] = x; }

// The console's LDS, 640 dwords, by byte address: past them a read gives 0 and a write or an add is dropped.
groupshared uint lds[640];
uint lds_ld(uint a) { uint i = a >> 2u; return i < 640u ? lds[i] : 0u; }
void lds_st(uint a, uint v) { uint i = a >> 2u; if (i < 640u) lds[i] = v; }

[numthreads(256, 1, 1)]
void main(uint3 group : SV_GroupID, uint index : SV_GroupIndex)
{
    uint g = group.x + ud[1].z;                 // s6
    uint t = (g << 8u) + index;                 // v7, 0x24
    uint t4 = t << 2u;                          // v5, 0x40

    lds_st(t4, 0u);                             // 0x54

    // 0x60: the count, the dword at byte g * 32 of table 1 +0x0's buffer.
    uint ce = table_entry(ud[1].y, 0u);
    uint shift = view_shifts.Load(min(ce, 2097151u) << 2u);
    RWByteAddressBuffer counts = ResourceDescriptorHeap[min(ce, NULL_SLOT)];
    uint off = g << 5u;
    uint at = off + shift;
    uint n = counts.Load((min(at < shift ? off : at, MAX_BYTE) >> 2u) << 2u);
    uint list_a = min(table_entry(ud[1].y, 0x20u), NULL_SLOT);   // 0x44
    uint list_b = min(table_entry(ud[1].y, 0x40u), NULL_SLOT);   // 0x4c
    GroupMemoryBarrierWithGroupSync();          // 0x6c

    // 0x74-0x90: the list's first element, c0 * g * c1.
    uint ke = table_entry(ud[1].x, 0xca0u);
    bool placed = (ke >> 31u) != 0u;
    ByteAddressBuffer consts = ResourceDescriptorHeap[min(placed ? HEAP_VIEW_SLOT : ke, NULL_SLOT)];
    uint2 c = consts.Load2((min((placed ? ke << 4u : 0u) + 0x970u, MAX_BYTE) >> 2u) << 2u);
    uint base = c.x * g * c.y;                  // s20

    // 0x98-0xb4: the thread's words.
    uint chunk = (n + 255u) >> 8u;
    uint first = chunk * t;
    uint end = min(n, first + chunk);
    bool mine = first < end;                    // vcc

    // Pass 1, histogram of byte 2 of the inverted word of B (0xb8-0x11c).
    if (mine)
    {
        for (uint i = first;;)
        {
            uint x = asuint(list_load(list_b, base + i).x);              // 0xf0
            InterlockedAdd(lds[(~(x >> 16u)) & 0xFFu], 1u);              // 0xfc-0x10c
            if (++i == end) break;                                        // 0x114
        }
    }
    GroupMemoryBarrierWithGroupSync();            // 0x128

    // The scan (0x12c-0x268).
    uint bin = lds_ld(t4);                      // 0x12c
    uint below = 0u;                            // 0x138-0x1a8
    for (uint j = t & ~63u; j != t; ++j) below += lds_ld(j << 2u);
    GroupMemoryBarrierWithGroupSync();
    if ((t & 63u) == 63u) lds_st(1028u + ((t >> 6u) << 2u), below + bin);   // 0x1c0-0x1d4
    GroupMemoryBarrierWithGroupSync();            // 0x1e4
    if (t == 0u)                                // 0x1e8-0x240
    {
        lds[256] = 0u;
        uint sum = 0u;
        for (uint k = 1u;;)
        {
            sum += lds[256u + k];
            lds[256u + k] = sum;
            if (++k > 3u) break;
        }
    }
    GroupMemoryBarrierWithGroupSync();            // 0x250
    lds_st(1280u + t4, lds_ld(1024u + ((t >> 6u) << 2u)) + below);       // 0x258-0x268
    GroupMemoryBarrierWithGroupSync();            // 0x274

    // Pass 1, scatter of B into A (0x27c-0x308).
    if (mine)
    {
        for (uint i = first;;)
        {
            uint x = asuint(list_load(list_b, base + i).x);              // 0x2b0
            uint o;
            InterlockedAdd(lds[320u + ((~(x >> 16u)) & 0xFFu)], 1u, o);  // 0x2bc-0x2cc
            uint p = base + o;                                            // 0x2d8
            float4 e = list_load(list_a, p);                             // 0x2dc
            list_store(list_a, p, float4(asfloat(x), e.y, e.z, e.w));   // 0x2f4
            if (++i == end) break;                                        // 0x2fc
        }
    }
    lds_st(t4, 0u);                             // 0x31c
    AllMemoryBarrierWithGroupSync();            // 0x328-0x32c

    // Pass 2, histogram of byte 3 of the inverted word of A (0x330-0x38c).
    if (mine)
    {
        for (uint i = first;;)
        {
            uint x = asuint(list_load(list_a, base + i).x);              // 0x360
            InterlockedAdd(lds[((~(x >> 22u)) & 0x3FCu) >> 2u], 1u);     // 0x36c-0x37c
            if (++i == end) break;                                        // 0x384
        }
    }
    GroupMemoryBarrierWithGroupSync();            // 0x398

    // The scan again (0x39c-0x4a8).
    bin = lds_ld(t4);                           // 0x39c
    below = 0u;                                 // 0x3a4-0x414
    for (uint j2 = t & ~63u; j2 != t; ++j2) below += lds_ld(j2 << 2u);
    GroupMemoryBarrierWithGroupSync();
    if ((t & 63u) == 63u) lds_st(1028u + ((t >> 6u) << 2u), below + bin);   // 0x41c-0x424
    GroupMemoryBarrierWithGroupSync();            // 0x434
    if (t == 0u)                                // 0x438-0x48c
    {
        lds[256] = 0u;
        uint sum = 0u;
        for (uint k = 1u;;)
        {
            sum += lds[256u + k];
            lds[256u + k] = sum;
            if (++k > 3u) break;
        }
    }
    GroupMemoryBarrierWithGroupSync();            // 0x494
    lds_st(1280u + t4, lds_ld(1024u + ((t >> 6u) << 2u)) + below);       // 0x498-0x4a8
    GroupMemoryBarrierWithGroupSync();            // 0x4b4

    // Pass 2, scatter of A into B (0x4b8-0x534).
    if (mine)
    {
        for (uint i = first;;)
        {
            uint x = asuint(list_load(list_a, base + i).x);              // 0x4e0
            uint o;
            InterlockedAdd(lds[320u + (((~(x >> 22u)) & 0x3FCu) >> 2u)], 1u, o);   // 0x4ec-0x4fc
            uint p = base + o;                                            // 0x508
            float4 e = list_load(list_b, p);                             // 0x50c
            list_store(list_b, p, float4(asfloat(x), e.y, e.z, e.w));   // 0x524
            if (++i == end) break;                                        // 0x52c
        }
    }
}
