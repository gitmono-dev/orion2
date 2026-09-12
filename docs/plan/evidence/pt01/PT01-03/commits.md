# PT01-03 commits

Compatible baseline (pre-card HEAD): `1a22254a40bb73a2f0443a75d343d355117e2f5a`

| SHA | kind | depends on | notes |
|---|---|---|---|
| `0deded43758701a216ce61ad25a53b9c03387b82` | implementation | PT01-02 evidence commit | Compose integration profile, test-infra scripts, `.env.test.example`, operations docs |
| `4400d19c7aca706a2ad607581930196c5c960c32` | implementation | previous row | loopback-only manifest, 120s shared deadline, DB name folds `.`/`-` |
| `661eea7601fb67c66d2541bd2f7f6814910b211f` | implementation | previous row | compose-project ownership before down; lowercase RUN_ID |
| `079b9096fb7b07aacaa9df96941701fde262c82a` | implementation | previous row | compose-project leftover and prefix assertions |
| `e21b9ab363ba10fbff141530017028a8ef1ce9f6` | implementation | previous row | verify ownership before compose up |
| `b30f8b40ab1ecf9cdbf74d8b033065c279cbf3ca` | implementation | previous row | reject dotted RUN_ID (Compose-safe names) |
| `ec1dbf067b9bea5a2142866c2b26079c420f33bd` | implementation | previous row | RUN_ID is hyphenated lowercase only (S3-safe buckets) |
