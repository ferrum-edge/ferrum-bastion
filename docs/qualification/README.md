# Qualification records and real-cloud runs

This directory holds the dated qualification records required by ADR-0009
([architecture/qualification.md](../architecture/qualification.md)). The current status of every
target, provider and profile is in [STATUS.md](../STATUS.md).

## Records

| Record | Scope |
|---|---|
| [2026-12-07-local.md](2026-12-07-local.md) | Commit `0b5f466`, suite 2026.12.0, one arm64 workstation: the CLI on kind and on Docker Compose, the Compose and Kubernetes bundles, migration onboarding and the Ansible role in a systemd container. Supports the `partial` statuses of the Compose, Kubernetes and Linux VM targets and the `local`, `gateway`, `api-management` and `migration-evaluation` profiles. No cloud. |
| [2026-12-07-local-2.md](2026-12-07-local-2.md) | Commit `a5aae83` (after the first review's fixes), same scope, environment and suites as the record above; all runs pass. |
| [2026-12-07-local-3.md](2026-12-07-local-3.md) | Commit `6bfc463` (after the second review's fixes), same scope, environment and suites; all runs pass. |
| [2026-12-07-local-4.md](2026-12-07-local-4.md) | Commit `a0652bd` (after the third review's fixes; the CLI kind suite again at `fce2caa` with new record assertions), same scope, environment and suites; all runs pass. |
| [2026-12-07-local-5.md](2026-12-07-local-5.md) | Commit `0b9c50f` (after the fourth review's fixes), same scope, environment and suites, with the Ansible two-step data removal added; all runs pass. |
| [2026-12-07-local-6.md](2026-12-07-local-6.md) | Commit `38cbfe1` (after the fifth review's fixes), same scope, environment and suites, with the Ansible interrupted kept-data marker step added; all runs pass. |
| [2026-12-07-local-7.md](2026-12-07-local-7.md) | Commit `5a525a3` (after the sixth review's fixes), CLI kind, CLI Compose and migration suites plus clean-export static/security checks (unchanged Compose/kind bundles and Ansible from record 6); all runs pass. |
| [2026-12-07-local-8.md](2026-12-07-local-8.md) | Commit `6aaf581` (after the seventh review's fixes), CLI kind, CLI Compose, migration and Ansible suites (30/30 including zero-host guard) plus clean-export static/security checks (unchanged Compose/kind bundles from record 6); all runs pass. |
| [2026-12-07-local-9.md](2026-12-07-local-9.md) | Commit `b3bb06b` (after the eighth review's fixes), CLI kind, CLI Compose, migration and Ansible suites (30/30 with `BASTION_PLAYBOOK_COMPLETE` markers) plus clean-export static/security checks (unchanged Compose/kind bundles from record 6); all runs pass. |
| [2026-12-07-local-10.md](2026-12-07-local-10.md) | Commit `3f94852` (after the ninth review's fixes), CLI kind, CLI Compose, migration and Ansible suites (30/30 with 12 controller removal checks) plus Terraform AWS/Azure/GCP `tofu test`/Checkov/Trivy and clean-clone static/security checks (unchanged Compose/kind bundles from record 6); all runs pass. |
| [2026-12-07-local-11.md](2026-12-07-local-11.md) | Commit `5468053` (after the tenth review's fixes), CLI kind (with live `managed-keys` annotation), CLI Compose, migration and Ansible suites (30/30 with `host_id` markers) plus Terraform AWS/Azure `tofu test`/Checkov/Trivy and clean-clone static/security checks (unchanged Compose/kind bundles from record 6); all runs pass. |
| [2026-12-07-local-12.md](2026-12-07-local-12.md) | Commit `e0c0697` (after the eleventh review's fixes), CLI kind, CLI Compose, migration and Ansible suites (30/30 including `identify.yml` syntax check and pre-mutation `site.yml`/`remove.yml` guards) plus clean-clone static/security checks (unchanged Compose/kind bundles from record 6 and Terraform suites from records 10/11); all runs pass. |
| [2026-12-07-local-13.md](2026-12-07-local-13.md) | Commit `11f3b72` (after the twelfth review's fixes), CLI kind (live-verifying `ferrum-nexus-credentials` kept on data-keeping `destroy` and deleted on `--delete-data`), CLI Compose and migration suites plus clean-clone static/security checks (unchanged Ansible from record 12, Terraform suites from records 10/11, Compose/kind bundles from record 6); all runs pass. |
| [2026-12-07-local-14.md](2026-12-07-local-14.md) | Commit `1142c82` (after the thirteenth review's fixes), CLI kind (live-verifying both `ferrum-nexus-credentials` and `ferrum-postgres-credentials` preserved on data-keeping `destroy` and removed with the namespace on `--delete-data`), CLI Compose and migration suites plus clean-clone static/security checks (unchanged Ansible from record 12, Terraform suites from records 10/11, Compose/kind bundles from record 6); all runs pass. |
| [2026-12-07-local-15.md](2026-12-07-local-15.md) | Commit `f77cc8f` (after the fourteenth review's fixes), CLI kind (directly asserting `ferrum-nexus-key-marker` ConfigMap after deploy and after data-keeping `destroy`, plus `ferrum-nexus-credentials` and `ferrum-postgres-credentials` kept on data-keeping `destroy` and removed with the namespace on `--delete-data`), CLI Compose and migration suites plus clean-clone static/security checks (unchanged Ansible from record 12, Terraform suites from records 10/11, Compose/kind bundles from record 6); all runs pass. |
| [2026-12-07-local-16.md](2026-12-07-local-16.md) | Commit `4983594` (after the fifteenth review's fixes), CLI kind (verifying `ferrum-nexus-key-marker` `ownership=managed` + `sha256:` fingerprint after deploy, `ownership=managed` kept after data-keeping `destroy`, explicit `--delete-data` deletion of marker, credentials Secrets, and PVCs inside a surviving `Active` namespace under `createNamespace: false`, and full namespace removal under `createNamespace: true`), CLI Compose and migration suites plus clean-clone static/security checks (unchanged Ansible from record 12, Terraform suites from records 10/11, Compose/kind bundles from record 6); all runs pass. |
| [2026-12-07-local-17.md](2026-12-07-local-17.md) | Commit `90f4f8c` (after the sixteenth review's fixes), CLI kind (6/6 including `createNamespace: false` explicit deletion and `createNamespace: true` namespace deletion), CLI Compose and migration suites plus clean-clone static/security checks (300 Rust tests; unchanged Ansible from record 12, Terraform suites from records 10/11, Compose/kind bundles from record 6); all runs pass. |
| [2026-12-07-local-18.md](2026-12-07-local-18.md) | Commit `f47c2b9` (after the seventeenth review's fixes), CLI kind (6/6), CLI Compose (6/6), and migration (41/41) suites plus clean-clone static/security checks (306 Rust tests; unchanged Ansible from record 12, Terraform suites from records 10/11, Compose/kind bundles from record 6); all runs pass. |
| [2026-12-07-local-19.md](2026-12-07-local-19.md) | Commit `ebb714f` (after the eighteenth review's fixes), CLI kind (6/6), CLI Compose (6/6), and migration (41/41) suites plus clean-clone static/security and pipeline validation checks (311 Rust tests; unchanged Ansible from record 12, Terraform suites from records 10/11, Compose/kind bundles from record 6); all runs pass. |
| [2026-12-07-local-20.md](2026-12-07-local-20.md) | Commit `d3c64fc` (after the nineteenth review's fixes), CLI kind (6/6), CLI Compose (6/6), migration (41/41), and standalone Kubernetes bundle (run 14, 34/34 covering updated `bastion-postgres` `lifecycle.postStart`) suites plus clean-clone static/security checks (317 Rust tests; unchanged Ansible from record 12, Terraform suites from records 10/11, Compose bundle from record 6); all runs pass. |
| [2026-12-07-local-21.md](2026-12-07-local-21.md) | Commit `7f3c2b8` (after the twentieth review's fixes), standalone Kubernetes bundle (run 15, 36/36 including live `postgres-add-database` reconciling a newly added database on an existing PVC via `startupProbe`), CLI kind (6/6), CLI Compose (6/6), and migration (41/41) suites plus clean-clone static/security checks (321 Rust tests; unchanged Ansible from record 12, Terraform suites from records 10/11, Compose bundle from record 6); all runs pass. |
| [2026-12-07-local-22.md](2026-12-07-local-22.md) | Commit `f647199` (after the twenty-first review's fixes), CLI kind (6/6), CLI Compose (6/6), and migration (41/41) suites plus clean-clone static/security checks (325 Rust tests; unchanged standalone Kubernetes bundle run 15 from record 21, Ansible from record 12, Terraform suites from records 10/11, Compose bundle from record 6); all runs pass. |
| [2026-12-07-local-23.md](2026-12-07-local-23.md) | Commit `9c6fdd2` (after the twenty-second review's fixes), CLI kind (6/6), CLI Compose (6/6), and migration (41/41) suites plus clean-clone static/security checks (329 Rust tests; unchanged standalone Kubernetes bundle run 15 from record 21, Ansible from record 12, Terraform suites from records 10/11, Compose bundle from record 6); all runs pass. |
| [2026-12-07-local-24.md](2026-12-07-local-24.md) | Commit `f24eee2` (after the twenty-third review's fixes), AWS Terraform offline suite (13 common + 37 AWS `tofu test` cases, Checkov, Trivy, `cfn-lint`), CLI kind (6/6), CLI Compose (6/6), and migration (41/41) suites plus clean-clone static/security checks (332 Rust tests; unchanged standalone Kubernetes bundle run 15 from record 21, Ansible from record 12, Azure/GCP Terraform suites from records 10/11, Compose bundle from record 6); all runs pass. |
| [2026-12-07-local-25.md](2026-12-07-local-25.md) | Commit `f277c57` (after the twenty-fourth review's fixes), CLI kind (6/6), CLI Compose (6/6), and migration (41/41) suites plus clean-clone static/security checks (338 Rust tests; unchanged AWS Terraform suite from record 24, standalone Kubernetes bundle run 15 from record 21, Ansible from record 12, Azure/GCP Terraform suites from records 10/11, Compose bundle from record 6); all runs pass. |
| [2026-12-07-local-26.md](2026-12-07-local-26.md) | Commit `04ec3eb` (after the twenty-fifth review's fixes), CLI kind (6/6 including live managed PostgreSQL password-rotation guard against `bastion-postgres`), CLI Compose (6/6), and migration (41/41) suites plus clean-clone static/security checks (340 Rust tests; unchanged AWS Terraform suite from record 24, standalone Kubernetes bundle run 15 from record 21, Ansible from record 12, Azure/GCP Terraform suites from records 10/11, Compose bundle from record 6); all runs pass. |
| [2026-12-07-local-27.md](2026-12-07-local-27.md) | Commit `713f078` (after the twenty-sixth review's fixes), CLI kind (6/6 including live managed PostgreSQL password-rotation guard against `bastion-postgres`), CLI Compose (6/6), and migration (41/41) suites plus clean-clone static/security checks (342 Rust tests; unchanged AWS Terraform suite from record 24, standalone Kubernetes bundle run 15 from record 21, Ansible from record 12, Azure/GCP Terraform suites from records 10/11, Compose bundle from record 6); all runs pass. |
| [2026-12-07-local-28.md](2026-12-07-local-28.md) | Commit `2121e59` (after the twenty-seventh review's fixes), CLI kind (6/6 including live managed PostgreSQL password-rotation guard against `bastion-postgres`), CLI Compose (6/6), migration (41/41), and Ansible (30/30 including updated `ferrum_nexus` role syntax/lint checks) suites plus clean-clone static/security checks (345 Rust tests; unchanged AWS Terraform suite from record 24, standalone Kubernetes bundle run 15 from record 21, Azure/GCP Terraform suites from records 10/11, Compose bundle from record 6); all runs pass. |
| [2026-12-07-local-29.md](2026-12-07-local-29.md) | Commit `a7e0042` (after the twenty-eighth review's fixes), CLI kind (6/6 including live managed PostgreSQL password-rotation guard against `bastion-postgres`), CLI Compose (6/6), migration (41/41), and Ansible (30/30 including updated `ferrum_nexus` role syntax/lint checks) suites plus clean-clone static/security checks (349 Rust tests; unchanged AWS Terraform suite from record 24, standalone Kubernetes bundle run 15 from record 21, Azure/GCP Terraform suites from records 10/11, Compose bundle from record 6); all runs pass. |
| [2026-12-07-local-30.md](2026-12-07-local-30.md) | Commit `2223a99` (after the twenty-ninth review's fixes), CLI kind (6/6 including live managed PostgreSQL password-rotation guard against `bastion-postgres`), CLI Compose (6/6), migration (41/41), and Ansible (30/30 including updated `identify.yml` and `ferrum_nexus/tasks/remove.yml` syntax/lint checks) suites plus clean-clone static/security checks (351 Rust tests; unchanged AWS Terraform suite from record 24, standalone Kubernetes bundle run 15 from record 21, Azure/GCP Terraform suites from records 10/11, Compose bundle from record 6); all runs pass. |
| [2026-12-07-local-31.md](2026-12-07-local-31.md) | Commit `25d2a7f` (after the thirtieth review's fixes), CLI kind (6/6 including live managed PostgreSQL password-rotation guard against `bastion-postgres`), CLI Compose (6/6), migration (41/41), and Ansible (30/30 including updated `identify.yml` syntax/lint checks) suites plus clean-clone static/security checks (353 Rust tests; unchanged AWS Terraform suite from record 24, standalone Kubernetes bundle run 15 from record 21, Azure/GCP Terraform suites from records 10/11, Compose bundle from record 6); all runs pass. |
| [2026-12-07-local-32.md](2026-12-07-local-32.md) | Commit `f7f6d87` (after the thirty-first review's fixes), CLI kind (6/6 including live managed PostgreSQL password-rotation guard against `bastion-postgres`), CLI Compose (6/6), migration (41/41), and Ansible (30/30 including updated `identify.yml` and `ferrum_nexus/tasks/remove.yml` syntax/lint checks) suites plus clean-clone static/security checks (356 Rust tests; unchanged AWS Terraform suite from record 24, standalone Kubernetes bundle run 15 from record 21, Azure/GCP Terraform suites from records 10/11, Compose bundle from record 6); all runs pass. |
| [2026-12-07-local-33.md](2026-12-07-local-33.md) | Commit `426d7ae` (after the thirty-second review's fixes), CLI kind (6/6 including live managed PostgreSQL password-rotation guard against `bastion-postgres`), CLI Compose (6/6), migration (41/41), and Ansible (30/30 including updated `identify.yml` and `ferrum_nexus/tasks/remove.yml` syntax/lint checks) suites plus clean-clone static/security checks (359 Rust tests; unchanged AWS Terraform suite from record 24, standalone Kubernetes bundle run 15 from record 21, Azure/GCP Terraform suites from records 10/11, Compose bundle from record 6); all runs pass. |
| [2026-12-07-local-34.md](2026-12-07-local-34.md) | Commit `a4857aa` (after the thirty-third review's fixes), CLI kind (6/6 including live managed PostgreSQL password-rotation guard against `bastion-postgres`), CLI Compose (6/6), and migration (41/41) suites plus clean-clone static/security checks (362 Rust tests; unchanged Ansible from record 33, AWS Terraform suite from record 24, standalone Kubernetes bundle run 15 from record 21, Azure/GCP Terraform suites from records 10/11, Compose bundle from record 6); all runs pass. |
| [2026-12-08-local-35.md](2026-12-08-local-35.md) | Commit `b0ebb7b` (after the thirty-fourth review's fixes), CLI kind (6/6 including live managed PostgreSQL password-rotation guard against `bastion-postgres`), CLI Compose (6/6), standalone Compose bundle (6/6), and migration (41/41) suites plus clean-clone static/security checks (365 Rust tests; unchanged Ansible from record 33, AWS Terraform suite from record 24, standalone Kubernetes bundle run 15 from record 21, Azure/GCP Terraform suites from records 10/11); all runs pass. |
| [2026-12-08-local-36.md](2026-12-08-local-36.md) | Commit `d654afa` (after the thirty-fifth review's fixes), CLI kind (6/6 smoke coverage of the updated binary including live managed PostgreSQL password-rotation guard against `bastion-postgres`), CLI Compose (6/6 smoke coverage), and migration (41/41) suites plus clean-clone static/security checks (368 Rust tests; unchanged standalone Compose bundle from record 35, Ansible from record 33, AWS Terraform suite from record 24, standalone Kubernetes bundle run 15 from record 21, Azure/GCP Terraform suites from records 10/11); all runs pass. |
| [2026-12-08-local-37.md](2026-12-08-local-37.md) | Commit `9007f01` (after the thirty-sixth review's fixes), CLI kind (6/6 including live `ferrum-bastion-target` deploy/retain/delete assertions and managed PostgreSQL password-rotation guard against `bastion-postgres`), CLI Compose (6/6 including live `com.ferrumedge.bastion.target` and `composeDaemonId` assertions), and migration (41/41) suites plus clean-clone static/security checks (371 Rust tests; unchanged standalone Compose bundle from record 35, Ansible from record 33, AWS Terraform suite from record 24, standalone Kubernetes bundle run 15 from record 21, Azure/GCP Terraform suites from records 10/11); all runs pass. |
| [2026-12-08-local-38.md](2026-12-08-local-38.md) | Commit `70212e7` (after the thirty-seventh review's fixes; CLI kind, CLI Compose, and migration at `d746231`, Ansible integration and clean-clone static/security/unit/lint at `70212e7`), CLI kind (6/6), CLI Compose (6/6), migration (41/41), and Ansible (31/31 including controller and live systemd container `bastion_target` binding checks) suites plus clean-clone static/security checks (374 Rust tests; unchanged standalone Compose bundle from record 35, AWS Terraform suite from record 24, standalone Kubernetes bundle run 15 from record 21, Azure/GCP Terraform suites from records 10/11); all runs pass. |
| [2026-12-08-local-39.md](2026-12-08-local-39.md) | Commit `076f7ab` (after the thirty-eighth review's fixes), CLI kind (6/6), CLI Compose (6/6), migration (41/41), and Ansible (31/31 including 19 controller existing-install and 19 controller removal scenarios covering per-host `bastion_adopt_legacy_target_hosts`) suites plus clean-clone static/security checks (378 Rust tests; unchanged standalone Compose bundle from record 35, AWS Terraform suite from record 24, standalone Kubernetes bundle run 15 from record 21, Azure/GCP Terraform suites from records 10/11); all runs pass. |
| [2026-12-08-local-40.md](2026-12-08-local-40.md) | Commit `e9f1390` (after the thirty-ninth review's fixes), CLI kind (6/6), CLI Compose (6/6), and migration (41/41) suites plus clean-clone static/security checks (382 Rust tests; unchanged Ansible 31/31 from record 39, standalone Compose bundle from record 35, AWS Terraform suite from record 24, standalone Kubernetes bundle run 15 from record 21, Azure/GCP Terraform suites from records 10/11); all runs pass. |
| [2026-12-08-local-41.md](2026-12-08-local-41.md) | Commit `1d67ae0` (after the fortieth review's fixes), CLI kind (6/6), CLI Compose (6/6), and migration (41/41) suites plus clean-clone static/security checks (386 Rust tests; unchanged Ansible 31/31 from record 39, standalone Compose bundle from record 35, AWS Terraform suite from record 24, standalone Kubernetes bundle run 15 from record 21, Azure/GCP Terraform suites from records 10/11); all runs pass. |
| [2026-12-08-local-42.md](2026-12-08-local-42.md) | Commit `4121abd` (after the forty-first review's fixes), CLI kind (6/6), CLI Compose (6/6), and migration (41/41) suites plus clean-clone static/security checks (389 Rust tests; unchanged Ansible 31/31 from record 39, standalone Compose bundle from record 35, AWS Terraform suite from record 24, standalone Kubernetes bundle run 15 from record 21, Azure/GCP Terraform suites from records 10/11); all runs pass. |
| [2026-12-08-local-43.md](2026-12-08-local-43.md) | Commit `3d049b9` (after the forty-second review's fixes), CLI kind (6/6), CLI Compose (6/6), migration (44/44 including Case K foreign container protection), and Ansible (31/31 covering updated `site.yml` product-group assertions and completion markers) suites plus clean-clone static/security checks (392 Rust tests; unchanged standalone Compose bundle from record 35, AWS Terraform suite from record 24, standalone Kubernetes bundle run 15 from record 21, Azure/GCP Terraform suites from records 10/11); all runs pass. |
| [2026-12-08-local-44.md](2026-12-08-local-44.md) | Commit `213e3f4` (after the forty-third review's fixes), CLI kind (6/6), CLI Compose (6/6), migration (50/50 including Case K ID-only cleanup and Case L mismatched `--replace` refusal), and Ansible (32/32 including real `--limit` required-product-group controller test before `ferrum_host`) suites plus clean-clone static/security checks (394 Rust tests; unchanged standalone Compose bundle from record 35, AWS Terraform suite from record 24, standalone Kubernetes bundle run 15 from record 21, Azure/GCP Terraform suites from records 10/11); all runs pass. |
| [2026-12-08-local-45.md](2026-12-08-local-45.md) | Commit `fe0c1df` (after the forty-fourth review's fixes), CLI kind (6/6), CLI Compose (6/6), standalone Kubernetes bundle (36/36 covering updated `ferrum-nexus` chart), and migration (50/50 Cases A–L) suites plus clean-clone static/security checks (397 Rust tests; unchanged Ansible 32/32 from record 44, standalone Compose bundle from record 35, AWS Terraform suite from record 24, Azure/GCP Terraform suites from records 10/11); all runs pass. |
| [2026-12-08-local-46.md](2026-12-08-local-46.md) | Commit `9d6fd90` (after the forty-fifth review's fixes), CLI kind (6/6), CLI Compose (6/6), and migration (55/55 Cases A–M including Case M legacy bridge persistence and retry removal) suites plus clean-clone static/security checks (400 Rust tests; unchanged standalone Kubernetes bundle 36/36 from record 45, Ansible 32/32 from record 44, standalone Compose bundle from record 35, AWS Terraform suite from record 24, Azure/GCP Terraform suites from records 10/11); all runs pass. |
| [2026-12-08-local-47.md](2026-12-08-local-47.md) | Commit `dd6b721` (after the forty-sixth review's fixes), CLI kind (6/6), CLI Compose (6/6), and migration (55/55 Cases A–M) suites plus clean-clone static/security checks (401 Rust tests, including `kubeconform` + Argo CD destination checks on updated `gitops/argocd/applicationset-ferrum-suite.yaml`; unchanged standalone Kubernetes bundle 36/36 from record 45, Ansible 32/32 from record 44, standalone Compose bundle from record 35, AWS Terraform suite from record 24, Azure/GCP Terraform suites from records 10/11); all runs pass. |
| [2026-12-08-local-48.md](2026-12-08-local-48.md) | Commit `8329edf` (after the forty-seventh review's fixes), CLI kind (6/6), CLI Compose (6/6), and migration (55/55 Cases A–M) suites plus clean-clone static/security checks (402 Rust tests, including `yamllint` + `kubeconform` + Argo CD destination checks on updated Argo CD and Flux GitOps manifests and offline `prepare.json` unit tests; unchanged standalone Kubernetes bundle 36/36 from record 45, Ansible 32/32 from record 44, standalone Compose bundle from record 35, AWS Terraform suite from record 24, Azure/GCP Terraform suites from records 10/11); all runs pass. |
| [2026-12-08-local-49.md](2026-12-08-local-49.md) | Commit `611136f` (after the forty-eighth review's fixes), CLI kind (6/6), CLI Compose (6/6), and migration (55/55 Cases A–M including Case M retry teardown with typed `docker container inspect`) suites plus clean-clone static/security checks (403 Rust tests including `cloud_qualification_script_cli_invocations_parse`, 11 `qualification_helpers.sh` checks, `kubeconform` on all 11 GitOps resources including `ferrum-postgres-staging`, and Checkov 371/371 GitHub Actions; unchanged standalone Kubernetes bundle 36/36 from record 45, Ansible 32/32 from record 44, standalone Compose bundle from record 35, AWS Terraform suite from record 24, Azure/GCP Terraform suites from records 10/11); all runs pass. |
| [2026-12-08-local-50.md](2026-12-08-local-50.md) | Commit `22dcf3d` (after the forty-ninth review's fixes; only cloud-qualification workflow/script, release workflow, and qualification docs/tests changed), clean-clone static/security/catalog/unit/lint checks (Checkov 375/375 GitHub Actions, 16 `qualification_helpers.sh` checks covering live OS `flock`, `SIGKILL` teardown recovery, mandatory `QUAL_EXPECTED_PREPARE_JSON`, and pre-destroy read-only state lookup, plus 142/142 CLI lib tests including `cloud_qualification_script_cli_invocations_parse`; unchanged live CLI kind 6/6, CLI Compose 6/6, and migration 55/55 from record 49, standalone Kubernetes bundle 36/36 from record 45, Ansible 32/32 from record 44, standalone Compose bundle from record 35, AWS Terraform suite from record 24, Azure/GCP Terraform suites from records 10/11); all checks pass. |
| [2026-12-08-local-51.md](2026-12-08-local-51.md) | Commit `9fefe93` (after the fiftieth review's fixes; only `tests/qualification/cloud/run.sh`, `tests/unit/qualification_helpers.sh`, and `docs/qualification/README.md` changed), clean-clone static/security/catalog/unit/lint checks (21 `qualification_helpers.sh` checks covering inherited OS `flock` + orphaned-child interruption, strict `QUAL_MODE` validation, pre-provision backend lookup auth, and pre-state `UNVERIFIED` teardown reporting, plus 142/142 CLI lib tests including `cloud_qualification_script_cli_invocations_parse`; unchanged live CLI kind 6/6, CLI Compose 6/6, and migration 55/55 from record 49, standalone Kubernetes bundle 36/36 from record 45, Ansible 32/32 from record 44, standalone Compose bundle from record 35, AWS Terraform suite from record 24, Azure/GCP Terraform suites from records 10/11); all checks pass. |
| [2026-12-08-local-52.md](2026-12-08-local-52.md) | Commit `e5b1bf6` (after the fifty-first review's fixes; GCP edge-mig-fleet firewall tag scoping plus cloud-qualification locking, credential precedence, and `TF_*` sanitization), GCP Terraform offline suite (`tests/terraform/gcp/run.sh`: 24/24 `tofu test`, Checkov 0 failed, Trivy 0 misconfigs) and clean-clone static/security/catalog/unit/lint checks (26 `qualification_helpers.sh` checks plus 142/142 CLI lib tests including `cloud_qualification_script_cli_invocations_parse`; unchanged live CLI kind 6/6, CLI Compose 6/6, and migration 55/55 from record 49, standalone Kubernetes bundle 36/36 from record 45, Ansible 32/32 from record 44, standalone Compose bundle from record 35, AWS Terraform suite from record 24, Azure Terraform suite from record 11); all checks pass. |
| [2026-12-08-local-53.md](2026-12-08-local-53.md) | Commit `eeced78` (after the fifty-second review's fixes; Ansible per-product `dataDirs` provenance in `bastion.json`, GCP firewall doc alignment, and cloud-qualification orphan/grace/GCS-precedence/relative-`QUAL_WORK`/Bash-3.2 hardening), live Ansible systemd-container integration (33/33 steps including 25 removal scenarios and live changed-`dataDirs` refusal), full Rust CLI tests (403/403), and clean-clone static/security/catalog/unit/lint checks (34 `qualification_helpers.sh` checks; unchanged GCP Terraform offline suite 24/24 from record 52, CLI kind 6/6, CLI Compose 6/6, and migration 55/55 from record 49, standalone Kubernetes bundle 36/36 from record 45, standalone Compose bundle 6/6 from record 35, AWS Terraform suite from record 24, Azure Terraform suite from record 11); all checks pass. |
| [2026-12-08-local-54.md](2026-12-08-local-54.md) | Commit `8a1cb51` (after the fifty-third review's fixes; Ansible `realpath` + `(dev, ino)` `dataDirBindings` verification, legacy `dataDirs` persistence before unit removal, binary Edge custom state-dir refusal, Argo CD `Prune=false` on Nexus SQLite PVC, 70s cloud teardown escalation grace, and OpenTofu 1.13.11 GCS impersonation alignment), live Ansible systemd-container integration (34/34 steps including 28 removal scenarios, live binary custom-dir refusal, and live interrupted legacy removal retry), CLI unit/CLI/golden tests, and clean-clone static/security/catalog/unit/lint checks (75/75 Kubernetes static checks + 37/37 `qualification_helpers.sh`; unchanged GCP Terraform offline suite 24/24 from record 52, CLI kind 6/6, CLI Compose 6/6, and migration 55/55 from record 49, standalone Kubernetes bundle 36/36 from record 45, standalone Compose bundle 6/6 from record 35, AWS Terraform suite from record 24, Azure Terraform suite from record 11); all checks pass. |
| [2026-12-08-local-55.md](2026-12-08-local-55.md) | Commit `f1c48a0` (after the fifty-fourth review's fixes; `.bastion-id` directory bindings replacing cross-run `st_dev`, `dir_fd` + `O_NOFOLLOW` kept-marker safety, `upgrade.yml` data-dir preflight, legacy symlinked-unit refusal and explicit `absent` persistence, Foundry-only kept-marker preservation, Nexus PVC single-map Argo CD annotation merge, cross-process teardown signal coordination, and GCS `impersonate_service_account_delegates` schema/CLI/prepare support), live Ansible systemd-container integration (36/36 steps including 31 removal scenarios, live `upgrade.yml` mismatch refusal, live symlinked marker refusal, and live Foundry-only marker preservation), full Rust CLI tests (404/404), and clean-clone static/security/catalog/unit/lint checks (76/76 Kubernetes static + 39/39 `qualification_helpers.sh`; unchanged GCP Terraform offline suite 24/24 from record 52, CLI kind 6/6, CLI Compose 6/6, and migration 55/55 from record 49, standalone Kubernetes bundle 36/36 from record 45, standalone Compose bundle 6/6 from record 35, AWS Terraform suite from record 24, Azure Terraform suite from record 11); all checks pass. |
| [2026-12-08-local-56.md](2026-12-08-local-56.md) | Commit `2404e7d` (after the fifty-fifth review's fixes; pending/absent binding non-promotion, `O_NOFOLLOW` kept-marker reading and full `realpath`+`id` requirement for symlinked legacy units, Era-3 path-only provenance enforcement, verified Era-2 `{dev, ino}` migration, mount-safe `dir_fd` VM data deletion refusing nested bind mounts, `upgrade.yml` preflight for newly added products, post-bind `.bastion-kept.json` consumption, unified monotonic cloud-teardown signal ledger, and private temp-dir isolation + explicit allowlist for cloud-qualification evidence), live Ansible systemd-container integration (40/40 steps including 37 removal scenarios and live bind-mount/Era-2/pending-id/new-product-upgrade/legacy-kept-marker checks), Rust CLI tests, and clean-clone static/security/catalog/unit/lint checks (76/76 Kubernetes static + 41/41 `qualification_helpers.sh`; unchanged full 404/404 Rust CLI tests from record 55, GCP Terraform offline suite 24/24 from record 52, CLI kind 6/6, CLI Compose 6/6, and migration 55/55 from record 49, standalone Kubernetes bundle 36/36 from record 45, standalone Compose bundle 6/6 from record 35, AWS Terraform suite from record 24, Azure Terraform suite from record 11); all checks pass. |
| [2026-12-08-local-57.md](2026-12-08-local-57.md) | Commit `03b6973` (after the fifty-sixth review's fixes; Era-3/Era-4 legacy preservation across `site.yml`, established Era-1 missing/empty refusal across repeated runs, legacy-only unit migration, strict `(dev, ino)` Era-2 verification, descriptor-verified `O_NOFOLLOW` recordless markers and product-group coverage, preflight-verified legacy persistence, Linux per-fd `mnt_id` bind-mount detection and direct-mountpoint root refusal, crash-safe 4-step `binding` -> `.bastion-id` -> `bound` take-back, canonical non-root upgrade/remove path checks, `exec` outer-PID cloud-qualification cancellation, and signal-trapped raw-state temp-dir cleanup), live Ansible systemd-container integration (44/44 steps including 43 removal scenarios and live Era-3/Era-1-empty-absent/unmanaged-unit/root-path/resumed-binding/direct-mount checks), Rust CLI tests, and clean-clone static/security/catalog/unit/lint checks (76/76 Kubernetes static + 42/42 `qualification_helpers.sh`; unchanged full 404/404 Rust CLI tests from record 55, GCP Terraform offline suite 24/24 from record 52, CLI kind 6/6, CLI Compose 6/6, and migration 55/55 from record 49, standalone Kubernetes bundle 36/36 from record 45, standalone Compose bundle 6/6 from record 35, AWS Terraform suite from record 24, Azure Terraform suite from record 11); all checks pass. |
| [2026-12-08-local-58.md](2026-12-08-local-58.md) | Commit `6101a14` (after the fifty-seventh review's fixes; `(dev, ino, via)` + `fsync` on transient `status: "binding"` records enabling pre-token Era-2/Era-3 resume while refusing empty replacements, marker `dev`/`ino` and symlinked-path enforcement in `verify_remove.yml`, per-product removal authorization + binding-level group coverage + group persistence on upgrade binds, two-phase per-product atomic legacy persistence, root proof-file retention during wipe, fail-closed absent `bound` removal with verified `status: "deleted"` journaling, and interruptible inter-wave rollout pauses via `poll_sleep`), live Ansible systemd-container integration (45/45 steps including 48 removal scenarios and live pre-token Era-3 resume / empty-replacement refusal / proof-retention checks), full Rust CLI tests (405/405), and clean-clone static/security/catalog/unit/lint checks (76/76 Kubernetes static + 42/42 `qualification_helpers.sh`; unchanged GCP Terraform offline suite 24/24 from record 52, CLI kind 6/6, CLI Compose 6/6, and migration 55/55 from record 49, standalone Kubernetes bundle 36/36 from record 45, standalone Compose bundle 6/6 from record 35, AWS Terraform suite from record 24, Azure Terraform suite from record 11); all checks pass. |
| [2026-12-08-local-59.md](2026-12-08-local-59.md) | Commit `bc5c545` (after the fifty-eighth review's fixes; `via == "empty"` emptiness revalidation + deterministic `stage_file` journaling/resume, `require_strong_marker` enforcement for symlinked configured paths with canonical units, unmanaged Foundry refusal + deferred atomic `ferrum_foundry` group recording + `'groups' in record` guard, atomic all-product initial journaling in `persist_legacy_data_dirs.yml`, durable `status: "deleting"` / `.bastion-deleting-<product>.json` receipts + parent-dir `fsync` before/after `os.rmdir`, offline Era-2 refusal, and fail-closed `stop_and_disable_unit.yml`), live Ansible systemd-container integration (49/49 steps including 63 removal scenarios and live F1/F3/F5/F7/F8 checks), full Rust CLI tests (405/405), and clean-clone static/security/catalog/unit/lint checks (76/76 Kubernetes static + 42/42 `qualification_helpers.sh`; unchanged GCP Terraform offline suite 24/24 from record 52, CLI kind 6/6, CLI Compose 6/6, and migration 55/55 from record 49, standalone Kubernetes bundle 36/36 from record 45, standalone Compose bundle 6/6 from record 35, AWS Terraform suite from record 24, Azure Terraform suite from record 11); all checks pass. |
| [2026-12-08-local-60.md](2026-12-08-local-60.md) | Commit `18a83d6` (after the fifty-ninth review's fixes; live Ansible at `c235190` with identical `ansible/` and `tests/integration/ansible/`: fail-closed Docker/Podman unmanaged container checks in `check_unmanaged_product.yml`, container runtime stop verification + `containers` persistence in `stop_and_disable_unit.yml`, deferred Edge/Foundry/Nexus group & binding ownership until role preconditions pass, `BST-3076` single active Nexus writer guard across static targets, external VM inventories, and live deployed siblings sharing a `referenced` database, safe `.bastion-deleting-<product>.json.tmp` retry recovery beside verified kept proof, and backing `parent_dev`/`parent_ino` verification before finalizing absent `deleting` states), live Ansible systemd-container integration (51/51 steps including 70 removal scenarios and live F1/F2/F3/F5/F6 checks), full Rust CLI tests (406/406), and clean-clone static/security/catalog/unit/lint checks (76/76 Kubernetes static + 42/42 `qualification_helpers.sh`; unchanged GCP Terraform offline suite 24/24 from record 52, CLI kind 6/6, CLI Compose 6/6, and migration 55/55 from record 49, standalone Kubernetes bundle 36/36 from record 45, standalone Compose bundle 6/6 from record 35, AWS Terraform suite from record 24, Azure Terraform suite from record 11); all checks pass. |
| [2026-12-12-local-61.md](2026-12-12-local-61.md) | Commit `cce65a3` (after the sixtieth review's fixes: container-runtime client context env/drop-in refusal and sanitized probes in `check_unmanaged_product.yml`, effective unit/drop-in/EnvironmentFile runtime context capture and persistence across retries in `stop_and_disable_unit.yml`, legacy `groups`+`pending` ambiguity refusal and non-auth exclusion, owned runtime/container-name switch collision re-probing, `BST-3076` pending-sibling tracking via `nexus_attempted`, data-plane VM `ferrum_nexus` refusal, `bastion_allowed_nexus_hosts` pinning through `deploy_vm` and `site.yml`, SQLite exclusion, and `destroy` exemption), live Ansible systemd-container integration (51/51 steps including 72 removal scenarios and live F1/F2/F3/F5/F6 checks), full Rust CLI tests (407/407), and clean-clone static/security/catalog/unit/lint checks (76/76 Kubernetes static + 42/42 `qualification_helpers.sh`; unchanged GCP Terraform offline suite 24/24 from record 52, CLI kind 6/6, CLI Compose 6/6, and migration 55/55 from record 49, standalone Kubernetes bundle 36/36 from record 45, standalone Compose bundle 6/6 from record 35, AWS Terraform suite from record 24, Azure Terraform suite from record 11); all checks pass. |
| [2026-12-26-local.md](2026-12-26-local.md) | Commit `0a7ff9e`, **suite 2026.12.1**, one arm64 workstation: the CLI and the bundles on Docker Compose and kind, the shipped Kubernetes example, the Ansible role in a systemd container, and the GitForgeOps, Migration, Alloy and Anvil integrations. All pass; one start of the CLI Compose suite failed on a port collision and was repeated. No cloud. The current evidence for the statuses above. |
| [2026-12-26-suite-upgrade.md](2026-12-26-suite-upgrade.md) | Commit `fa00283` with `upgradeFrom` edited locally: the upgrade from suite 2026.12.0 to 2026.12.1 and the recovery from the backup, also after a killed upgrade, on Docker Compose and on one-node kind. No pending migrations, no VMs, no cloud. |

No real-cloud run has been recorded. AWS, Azure and Google Cloud stay **experimental** until one is.

A record states the Bastion commit, suite release and lock digest; the environment and tool
versions; the exact commands and exit codes; the verification results; timings; the teardown result
including a check that no managed resource remains; and the limitations observed. A record
summarizes results files written by the tests themselves (`tests/**/RESULTS*.md`); it never
replaces them with hand-written numbers.

## Real-cloud qualification

Real-cloud runs create **billable** resources in an account you own. They never run on push, pull
request or schedule. The only way to start one is the manually dispatched
[`cloud-qualification`](../../.github/workflows/cloud-qualification.yml) workflow, which drives
[`tests/qualification/cloud/run.sh`](../../tests/qualification/cloud/run.sh).

### What a run does

1. `authorize`: a job with no cloud access checks the inputs, the branch (default branch only) and
   the authorization phrase, which must read exactly
   `I authorize billable <provider> resources in <region> for <ttl> minutes`.
2. The `qualify` job waits for the required reviewers of the protected `cloud-qualification`
   environment, then obtains short-lived OIDC credentials.
3. `prepare`: fills in a fixed stack (`tests/qualification/cloud/stacks/<provider>.yaml`) with a unique
   label `bq-<run id>`, the runner's public IPv4 address as the only allowed client (`/32`), and
   an expiry label. It then runs `ferrum-bastion validate` and `lock`, writes `prepare.json`
   (binding the authorized provider, region, TTL, label, stack/lock digests and exact remote state
   backend locator), and uploads `cloud-qualification-<label>-prepare` before provisioning starts.
4. `provision`: checks read-only state-backend lookup credentials first (matching OpenTofu's
   AWS/Azure OIDC/GCP ADC credentials so teardown cannot later fail on missing lookup auth), then
   runs `ferrum-bastion plan` and `provision --yes` (tofu init, plan, apply).
5. `probe`: an HTTP request through the load balancer must get a complete answer from Edge within 15
   minutes (giving cloud-init and load balancer health checks time to settle). A 404 is expected,
   because the qualification resources document has no routes.
6. `deploy`: `ferrum-bastion deploy` and `verify` against the ready fleet.
7. `teardown` (always, also after failure, timeout or cancellation):
   first performs a read-only provider check (`aws s3api head-object`, Azure Storage `HEAD` via
   `ARM_OIDC_TOKEN`/`ARM_OIDC_TOKEN_FILE_PATH`/`AZURE_FEDERATED_TOKEN_FILE`/GitHub OIDC or
   `az storage blob exists`, or GCS lookup following OpenTofu's `GOOGLE_OAUTH_ACCESS_TOKEN` ->
   `GOOGLE_BACKEND_CREDENTIALS` -> `GOOGLE_CREDENTIALS` -> ADC -> `gcloud` precedence, honoring
   `GOOGLE_BACKEND_IMPERSONATE_SERVICE_ACCOUNT` / `GOOGLE_IMPERSONATE_SERVICE_ACCOUNT`) to confirm the
   remote state object exists before invoking OpenTofu (failing closed as **unverified** if the
   state object is absent, so a misconfigured backend cannot initialize a fresh empty state and
   falsely report clean), then runs `ferrum-bastion destroy --env qual --confirm qual --delete-data`,
   a fresh render, and sanitized (`TF_WORKSPACE=default`, clearing `TF_DATA_DIR` and `TF_CLI_ARGS*`)
   `tofu init`, `tofu state pull`, and `tofu show -json` checks that the existing remote state holds
   no managed resource. When provisioning did
   not finish cleanly on the same runner (an interrupted/failed apply or a separate `mode: teardown`
   recovery runner), teardown destroys all tracked state and still exits non-zero as **unverified**
   for pre-state resources that a cloud provider may have created before OpenTofu recorded them in
   state (such as GCP regional external address `<prefix>-edge`, which is labeled in a second API
   call after reservation).
8. `record`: a Markdown record with the commit, versions, lock digest, per-step exit codes and
   timings, and the probe result. It is uploaded with the redacted CLI JSON output as a workflow
   artifact (30 days). Copy it into this directory as `<date>-<provider>.md` in the pull request
   that changes the provider's status.

### What a run proves and what it does not

It proves that the blueprint provisions a working Edge fleet from the pinned release binary through
`ferrum-bastion`, that the load balancer reaches it, and that `destroy` removes everything it
created. It does **not** cover database mode, frontend TLS, HTTP/3, multi-instance scaling,
upgrades or the database blueprints (`*-postgres*`). Those need their own stacks before the
provider can be called more than `partial`.

### Spending safeguards

- Sizes are fixed in the stack files, not workflow inputs:
  - AWS: one `t4g.small`, one NAT gateway, one internet-facing NLB.
  - Azure: one `Standard_B2s`, a NAT gateway, one public load balancer, a resource group created for the run.
  - Google Cloud: one `e2-small`, Cloud NAT, one passthrough network load balancer.
- The workflow enforces per-step time budgets (not cloud-provider auto-termination): the provision
  phase has a step timeout of `ttl_minutes`, and every other step of the job has its own timeout,
  setup included (checkout 5, toolchain 10, build 20, tools 5, credentials 5, prepare 10, prepare
  upload 5, probe 20, deploy/verify 20 minutes). The job timeout, `ttl_minutes + 175`, is the sum of all step timeouts
  (teardown credentials 5, teardown 45, record 5 and upload 5 included: `ttl_minutes + 160`) plus 15
  minutes of runner overhead, so teardown always gets its full 45-minute budget, however long the
  earlier steps took.
- Teardown runs with fresh credentials. On AWS it assumes the role again for a one-hour session
  right before teardown, so an expired deploy session cannot stop the cleanup. Google Cloud
  (workload identity federation) and Azure (`ARM_USE_OIDC`) obtain new tokens from the job's OIDC
  token when they need them.
- One run per provider at a time (workflow concurrency group). A running qualification is never
  cancelled automatically.
- Every resource that supports labels or tags carries `managed-by=ferrum-bastion`,
  `bastion-stack=<label>`, `bastion-qualification=<label>` and `bastion-expires=<UTC time>`.
  `bastion-expires` is an identification label for manual recovery (cloud providers do not delete
  resources automatically when it passes); these labels let you find leftovers by hand. On Google
  Cloud they are not enough: the network, subnetwork, Cloud Router, Cloud NAT, health checks,
  instance group manager, backend services, firewall rules and service account take no labels.
  Search there for the names `<prefix>-*` as well
  ([below](#recovering-from-a-run-that-did-not-tear-down)).
- The workflow cannot raise its own limits: changing a size or a limit is a reviewed change to
  this repository.
- Set a budget alarm on the qualification account, subscription or project. Bastion cannot do this
  for you.

When teardown succeeds within its budget, resources run for up to `ttl_minutes + 85` minutes
(provision, then up to 20 minutes of probing, 20 minutes of deploy/verify and 45 minutes of teardown),
and on AWS for up to `ttl_minutes + 90` minutes, with 5 minutes for the teardown credentials. **If teardown fails or times
out (for example due to a remote state lock, quota/API outage, or runner crash), billable resources
can remain after the workflow ends and charges continue until deletion succeeds.** Follow
[Recovering from a run that did not tear down](#recovering-from-a-run-that-did-not-tear-down)
immediately whenever teardown fails. This repository quotes no prices.

### One-time setup (repository administrators)

Use a dedicated sandbox account, subscription or project with nothing else in it.

1. Create the GitHub environment `cloud-qualification`:
   - add required reviewers;
   - set the deployment branch policy to the default branch only;
   - disallow self-review if your plan supports it.
2. Create the state backend the stack files use, with versioning and encryption:
   - AWS: an S3 bucket;
   - Azure: a storage account container, reached with Entra ID authentication;
   - Google Cloud: a GCS bucket.
   State belongs to you (ADR-0008); qualification runs write keys under
   `bastion-qualification/`.
3. Configure OIDC trust for GitHub Actions. Restrict it to this repository **and** the
   `cloud-qualification` environment (subject `repo:<org>/<repo>:environment:cloud-qualification`).
   - AWS: an IAM role trusted by the `token.actions.githubusercontent.com` OIDC provider. Set its
     maximum session duration to at least 185 minutes (for example 4 hours / 14,400 seconds) so the
     maximum 120-minute TTL is supported. The workflow asks for `ttl_minutes + 65` minutes for
     prepare, provision, probe and deploy/verify (or 1 hour in `mode: teardown`), then for a
     separate one-hour session for teardown.
   - Azure: an app registration or user-assigned identity with a federated credential. Give it
     rights on the sandbox subscription and `Storage Blob Data Contributor` on the state container.
   - Google Cloud: a workload identity pool and provider with an attribute condition on the repository
     and environment, and a service account it may impersonate.

   Grant only what the blueprint's resources need. Each blueprint's README under
   `terraform/blueprints/` lists it under "Operator permissions". The state bucket or container needs
   the [state backend permissions](../../terraform/README.md#state-backend-permissions) as well. Those
   lists have not been tried on a real account yet, so a first run may show that something is missing.
4. Set these environment **variables** (identifiers, not secrets) on `cloud-qualification`:

   | Provider | Variables |
   |---|---|
   | AWS | `BASTION_QUAL_AWS_ROLE_ARN`, `BASTION_QUAL_AWS_ACCOUNT_ID`, `BASTION_QUAL_AWS_STATE_BUCKET`, `BASTION_QUAL_AWS_STATE_REGION` |
   | Azure | `BASTION_QUAL_AZURE_CLIENT_ID`, `BASTION_QUAL_AZURE_TENANT_ID`, `BASTION_QUAL_AZURE_SUBSCRIPTION_ID`, `BASTION_QUAL_AZURE_STATE_RESOURCE_GROUP`, `BASTION_QUAL_AZURE_STATE_ACCOUNT`, `BASTION_QUAL_AZURE_STATE_CONTAINER` |
   | Google Cloud | `BASTION_QUAL_GCP_WORKLOAD_IDENTITY_PROVIDER`, `BASTION_QUAL_GCP_SERVICE_ACCOUNT`, `BASTION_QUAL_GCP_PROJECT_ID`, `BASTION_QUAL_GCP_STATE_BUCKET` |

   No long-lived cloud secret is stored. Azure uses the azurerm provider's and backend's own
   GitHub OIDC support (`ARM_USE_OIDC`); Bastion passes the job's OIDC request variables to
   those `tofu` commands only. AWS uses `aws-actions/configure-aws-credentials`, and Google
   Cloud uses `google-github-actions/auth`, both pinned by commit.

### Running it

Actions → Cloud qualification → Run workflow on the default branch: pick the provider, region and
TTL, and type the authorization phrase. A reviewer approves the `qualify` job.

### Recovering from a run that did not tear down

If teardown fails, times out, or the runner dies before teardown completes, **billable resources
may still exist and charges continue until they are deleted.** Dispatch the workflow again with
`mode: teardown`, `run_label: bq-<run id>`, and `source_run_id: <run id>` (the workflow run ID of
the original `qualify` run), using the same provider, region, backend variables and a matching
authorization phrase. The workflow downloads the original run's
`cloud-qualification-<label>-prepare` artifact (`prepare.json`) and passes it via
`QUAL_EXPECTED_PREPARE_JSON` so teardown refuses to proceed if the configured remote state backend
does not match the original run (outside GitHub Actions, pass
`QUAL_EXPECTED_PREPARE_JSON=/path/to/prepare.json` explicitly when running `QUAL_MODE=teardown`).
Before running `ferrum-bastion destroy` or `tofu init`, teardown verifies via a read-only provider
object lookup that the exact remote state object exists; if it is absent, teardown exits non-zero as
**unverified** rather than initializing an empty state and reporting clean. After destroying all
tracked state on a recovery runner (or after an interrupted/failed provision), teardown also exits
non-zero as **unverified** for pre-state resources until you confirm in the provider's console that
nothing remains under label `bastion-qualification=bq-<run id>` and nothing under the deterministic
names (GCP regional external address `<prefix>-edge` and `<prefix>-*` where `<prefix>` is
`<run_label>-qual` truncated to 24 characters without trailing `-`, Azure resource group
`<run_label>`, and AWS `<run_label>-qual`, `<run_label>-qual-*` and, when `<run_label>-qual` is
longer than 18 characters, `<short>-*`, where `<short>` is the first 11 characters of
`<run_label>-qual`, `-` and the first 6 of its SHA-1). The messages of the script give the names of
the run. Check both: on Google Cloud, Cloud NAT and other resources have no labels and are found
only by name. Standalone `run.sh teardown` defaults to recovery mode (`QUAL_EXPECTED_PREPARE_JSON`
required; set `QUAL_MODE=qualify` only for in-run teardown). Destroy runs from the new runner's
empty state directory because the blueprint's state is remote: the owner check of the destroy plan
(BST-5204, BST-5205) confirms that state belongs to the run's stack and environment before anything
is destroyed.

### Running it outside GitHub Actions

`tests/qualification/cloud/run.sh` takes the same inputs as environment variables (see its header).
It uses whatever cloud credentials the shell has, and it needs the same authorization phrase.
`QUAL_CLIENT_CIDR` overrides the automatic `/32`.
