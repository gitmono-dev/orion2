# PT01-02 Mega source baseline

Date: 2026-09-12  
Checkout: `/run/media/genedna/data/mega`  
Git metadata: **absent**. Content is pinned by SHA-256 of the files actually read.
orion2 does not depend on these paths.

These files were used as incoming protocol *reference* only. The frozen
`orion.v1` inventory is a new protocol and does not claim Mega `/v2` compatibility.

| Path | SHA-256 | Bytes |
|---|---|---:|
| `/run/media/genedna/data/mega/api-model/src/buck2/ws.rs` | `3298c099e1be143331f9e7fa8853454a1d64f4055c4fc59dce6972968b4d322f` | 2539 |
| `/run/media/genedna/data/mega/api-model/src/buck2/api.rs` | `ba10f9e84c5e70d44d94b5d3605a5e16e119f5bee1a3eb1c061e76002a274761` | 2399 |
| `/run/media/genedna/data/mega/orion-scheduler/README.md` | `ce8ed6e900617f0806baf4ad6497996cc6f8ceb25ec537b394ad4bf50e6f9436` | 26914 |
| `/run/media/genedna/data/mega/orion-scheduler/src/handlers.rs` | `1f2ac20de9d0579b00d5798e5f69f24195af1735dc1575adb2cb92964556ca7b` | 47992 |
| `/run/media/genedna/data/mega/orion-server/src/service/api_v2_service.rs` | `bec5ac5dbb6e962926769c10582ab33adbec3c106c50fa1d5aa917bb492ffab9` | 38048 |

Referenced behaviours: Mega `WSMessage` tagged JSON, `TaskBuildRequest` HTTP body, scheduler SSE log stream. None of those types are imported.
