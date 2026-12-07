# Stage 61: canonical typed byte-offset SRVs

Base: Stage 60 ownership audit patch on 607baf0. No gameplay measurements yet.

The Stage 60 log ends with `incompatible exact typed view at 0x20334c00+0x270`.
Its canonical owner starts at 0x1eb60000. The view's offset is 0x17d4c00,
16-byte aligned but 4 modulo 12; 624 bytes is 52 12-byte elements. This
is consistent with a misaligned R32G32B32 typed SRV, not proof of its format.

Larp's shadow.rs describes exactly this class (entity boxes) and places
multiple buffers over the same physical heap at shifted element grids. Its
comments explicitly note missing aliasing barriers. Do not copy this risk.
Instead use the same byte-view API as Larp's byteviews.rs, with the actual
byte offset rather than an already element-aligned one. The v1.620.2 SDK
IDL confirms the Device15 IID and method ordering. The Microsoft revised
create-views specification permits channel-aligned offsets for 12-byte
formats. The existing SDK fetch script already defaults to 1.620.2.

The opt-in VICTORY_STAGE61_BYTE_VIEWS path admits only contained,
16-byte-aligned, off-grid typed SRVs in formats 6..8, preserving raw twins
without a descriptor rewrite. Other shapes still fail with additional
format/stride/offset logs; UAV handling and Stage 60 auditing stay intact.
The path returns the same Shadow to descriptor creation and refresh lookup.
No new memory allocation, copies, shader cache invalidation, or driver
profile changes are required by the patch. SDK/runtime installation may
be necessary; verify OPTIONS22 and the Device15 interface on target.

Sources: Larp byteviews.rs, shadow.rs, descriptor/host.rs (GPL-3.0-or-later);
https://github.com/microsoft/DirectX-Headers/blob/v1.620.2/include/directx/d3d12.idl ;
https://microsoft.github.io/DirectX-Specs/d3d/D3D12RevisedCreateViews.html .

Validation: test stage61_typed_span (Windows); log capability and first
successful typed SRV. Keep audit on until the complement check succeeds;
compare normal rendering to feed-disabled baseline before performance tests.
Do not declare a passing audit to be proof of all producer events.
