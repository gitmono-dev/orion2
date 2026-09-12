# PT01-05 commits

Compatible baseline (pre-card HEAD): `9f4491d7289ce990c67bc70488a5ca30f91c56d1`

| SHA | kind | depends on | notes |
|---|---|---|---|
| `0ad9f9b3b9fc5977a36d3ed2795d7d01c670347a` | implementation | PT01-04B evidence commit | CI workflow, run-integration/collect/check/validate, ci.md |
| `451bc172bec1a9e52f7b4ecf286ce98da19ac45f` | fix | previous | preserve original non-zero status in run-integration |
| `d0adfa7bd61ec0edee38f2536884c6b13994f89f` | fix | previous | upload artifact only after check-evidence secret scan |
| `567c4f40514efe4b21dde4aaba76c90012b092c3` | fix | previous | pull pinned mc digest from quay.io (Docker Hub tag 404) |
