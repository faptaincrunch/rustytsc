# Patches to FreeRDP

`build.rs` applies these, in the order of their names, to a copy of `vendor/FreeRDP`. The
submodule itself stays at FreeRDP's release. They touch the RemoteFX Progressive decoder only,
and every picture comes out the same to the bit.

| Patch | What it does |
|---|---|
| `0001` | The extrapolated wavelet transform with SSE2; FreeRDP has it for x86 in plain C only |
| `0002` | Hands out the tiles in batches, instead of a work item for each |
| `0003` | Keeps finished pixels for the tiles of a frame, not for every tile of the desktop |

After raising `vendor/FreeRDP`, the build stops at a patch that no longer applies. Adapt it, or
delete it if FreeRDP now does the same; `0003` needs `0002` before it. A build against a system
FreeRDP has none of them.
