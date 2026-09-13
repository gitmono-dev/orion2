# PT02-02 Mega source baseline

Date: 2026-09-13
Owner: orion2 repository maintainer
Card: PT02-02

Mega checkout has no Git metadata. The following paths were hashed on
2026-09-13 as the read-only schema/queue baseline. They are not path
dependencies.

Command: `sha256sum` and `wc -c` on each path. Hashes match
`docs/plan/plan-20260913.md` fact baseline.

| 路徑 | SHA-256 | Bytes |
|---|---|---:|
| `/run/media/genedna/data/mega/jupiter-migrate/src/migration/m20260130_065535_refactor_orion_module.rs` | `e097c959c8bf867b277780fd1a1479f3a6b0cf5cdaed7de88ff13f3ec2a4bac6` | 6125 |
| `/run/media/genedna/data/mega/jupiter-migrate/src/migration/m20260224_142019_create_target_build_status.rs` | `c3ad43cd58d970dde277ee267633ed59ddb974fdc4f4293fc42d9b5e05a2fdfb` | 5315 |
| `/run/media/genedna/data/mega/jupiter-migrate/src/migration/m20260909_120000_create_orion_vm_image.rs` | `6ec19621d54c673926e5e13ac59e046d9d22cb1562d279654365223d484cc5f3` | 2286 |
| `/run/media/genedna/data/mega/jupiter-migrate/src/migration/m20250904_074945_modify_tasks_and_builds.rs` | `cbd0af32dd972eb52f2662732b9649011b390f150c0d7efe5e800067ee1d65d8` | 4104 |
| `/run/media/genedna/data/mega/orion-server/src/repository/orion_tasks_repo.rs` | `81fe6f5f15f69f2233b121916441f79eb372eaebe4272675d9e4a4718c4510cb` | 2292 |
| `/run/media/genedna/data/mega/orion-server/src/repository/build_events_repo.rs` | `074ab0f94d24a8551e1518792c1207a9c127dc4f173fd99f1329c72a40276075` | 5720 |
| `/run/media/genedna/data/mega/orion-server/src/scheduler.rs` | `6fadfa13b51adf256374b5bed15b7ce5b0003cb1b7762b8491e3167a49781501` | 47889 |
| `/run/media/genedna/data/mega/orion-server/src/model/internal.rs` | `309d3e34da8efe71df4b6aa71f4858b9cf59f9de70f7482c20d7aabcc438edc2` | 2547 |

Gaps used as negative constraints for v1 SQL (not copied): in-memory
`VecDeque` queue, `build_events.log_output_file`, Mega table names
`orion_tasks` / `build_events` / `orion_vm_image`, missing `environment_id`,
no dispatch lease, no attempt generation.
