# PT01-04B commits

Compatible baseline (pre-card HEAD): `bd8c7b676ef0d06a27d72ab339fbfaf7c31f62d8`

| SHA | kind | depends on | notes |
|---|---|---|---|
| `47065ef819aac3e6d4a62b4041103f2ed31459f5` | implementation | PT01-04V evidence commit | fixture binary, blackbox tests, run-blackbox.sh |
| `c78e635aaa32f9076996609f26d236dc616a2d84` | fix | previous | per-case socket bounds; wrapper process-tree reap/residual assert |
| `de54c3ed31c76a496a134f18369d956b2ba63029` | fix | previous | inspect fixture ExitStatus; wrapper fails unless exactly 6 passed |
| `42c83152c38b8114f350f7828d843fe5192e3595` | fix | previous | HTTP/WS/SSE/error require clean fixture exit; hang still SIGTERM/KILL |
