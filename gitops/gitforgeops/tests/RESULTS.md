# bootstrap.sh tests: results

Real run of [`run.sh`](run.sh). Nothing here creates a repository or changes GitHub settings: the suite runs
dry runs, and T8 runs `--execute` only with `PATH` holding stubs instead of `gh git docker python3 tar`, so
`--execute` has never been run against GitHub.

## Suite 2027.01.0, 2027-01-01

Started 2027-01-01T01:48:59Z at Bastion commit `3234346`, macOS on Apple silicon, Docker 29.5.2 linux/arm64.
GitForgeOps: checkout at v1.7.0 = `93240bf4239da0b1ea4fc7a404f34948dd6af1d1`, image
`docker.io/ferrumedge/ferrum-edge-git-forge-ops@sha256:cefa22add2cf10b8cb77ca8245c3ec8de2f648872ab1dd4ebe2cd6f216a56584`.

Result: **exit 0, 82 PASS, `failures: 0`**, 6 s. The cases are those of suite 2026.12.3; T3 compares with the template
tree of GitForgeOps v1.7.0, the release this suite pins.

## Suite 2026.12.3, 2026-12-30

Started 2026-12-30T13:46:33Z at Bastion commit `4ef97bf`, macOS on Apple silicon, Docker 29.5.2 linux/arm64.
GitForgeOps: checkout at v1.6.0 = `a102deedb8070a875ca370fce08aa7913da7e2fe`, image
`docker.io/ferrumedge/ferrum-edge-git-forge-ops@sha256:c51a91d27a6a1198c2300fd178c6e88ec80871d0661cee61de28492699e24f83`.

Result: **exit 0, 82 PASS, `failures: 0`**, 5 s. The cases are those of the table below, with the differences of suite
2026.12.2 and these:

- T3 compares with the template tree of GitForgeOps v1.6.0, the release this suite pins.
- T6g, T6h and T6i are new (5 checks): with `--stack` the namespace is the stack's, a contradicting `--namespace` is
  refused with exit 2, and a fleet whose namespace variable is a number has that number as its namespace.
- Two more fixture stacks are checked against the schema (2 checks).

## Suite 2026.12.2, 2026-12-29

Started 2026-12-29T14:36:36Z at Bastion commit `cac0e48`, macOS on Apple silicon, Docker 29.5.2 linux/arm64.
GitForgeOps: checkout at v1.5.0 = `ba2233bb1cd99e78f045eb97510354894c8c8257`, image
`docker.io/ferrumedge/ferrum-edge-git-forge-ops@sha256:213546cc1280539a9132c2318e1f20e1a390cb0ad3743fed12f4cf9d371e9428`.

Result: **exit 0, 75 PASS, `failures: 0`**, 5 s. The cases are those of the table below, with these differences:

- T3 compares with the template tree of GitForgeOps v1.5.0, the release this suite pins, not with v1.4.0's.
- T6f is new (3 checks): `--stack` refuses a stack whose suite pins another GitForgeOps release with exit 3, names both
  releases, and writes nothing.

An earlier run on the same day, at `da42ad4` and without T6f, passed its 72 checks.

## Suite 2026.12.1, 2026-12-26

Started 2026-12-26T03:44:41Z at Bastion commit `0a7ff9e`, macOS on Apple silicon, Docker 29.5.2 linux/arm64.
GitForgeOps: checkout at v1.4.0 = `0b3d0eb1b77e74097b4bf9b7e378f3c762c479bd`, image
`docker.io/ferrumedge/ferrum-edge-git-forge-ops@sha256:a40290dce4a78b0cc2134f33aaff72ff18acf0932e03a256102d2411cfac5b13`.

Result: **exit 0, 72 PASS, `failures: 0`**, 6 s. The cases are those of the table below.

## Suite 2026.12.0

| | |
|---|---|
| Date | 2026-12-06 (local), run 2026-12-07T00:28Z |
| Host | macOS on Apple silicon; Docker 29.5.2, linux/arm64 |
| GitForgeOps | checkout at v1.0.1 = `a8e5757b1092228a3aa8e8e170c020801f76e476`; image `docker.io/ferrumedge/ferrum-edge-git-forge-ops@sha256:3342387dbd1357fc6cd0d033814b403b5622be1053c523c536e8401abc6d5dd6` (`gitforgeops 1.0.1`) |

```bash
PYTHON_YAML=<python with PyYAML> PYTHON_JSONSCHEMA=<python with jsonschema + PyYAML> \
  gitops/gitforgeops/tests/run.sh --gfo-checkout <ferrum-edge-git-forge-ops checkout at v1.0.1>
```

Result: **exit 0, 60 PASS, `failures: 0`**, about 3.4 s. Re-run 2026-12-14 with T8 added (same
GitForgeOps checkout and image, Docker 29.5.2 linux/arm64): **exit 0, 72 PASS, `failures: 0`**. Validation containers ran with `--rm`; none
were left.

| Case | What | Result |
|---|---|---|
| T1 | Dry run with `PATH` restricted to coreutils plus logging stubs for `gh git docker curl wget python3 tar ssh` | exit 0; **no stub was called** (no network, no GitHub, no git) |
| T1 | Plan content | copy-at-SHA (`git archive a8e5757b… \| tar -x`, tag-to-SHA check), `gh repo create O/R --private --source . --push`, `bootstrap_repo_settings.py` plan and `--apply` with `--state-writer-app-id`, `--environment` ×2, `--reviewer`; all five per-environment secret names plus `SETTINGS_AUDIT_TOKEN` in `settings-audit`; gateway URL sent through stdin; no `gh secret set … --body` |
| T2 | `--out` + `--validate-config` | `gitforgeops envs --format json` → `["production","staging"]`; `gitforgeops --env E validate` passed for both environments; upstream `bootstrap_repo_settings.py` `environment_names_from_config` reads `staging,production`, and `unattended_environments_from_config` reads none |
| T3 | Generated config placed into the full v1.0.1 template tree (`git archive`) | `gitforgeops --env staging validate` and `--env production validate`: exit 0 |
| T4 | `--ownership-mode exclusive` with Nexus not stated | refused, exit 3, message cites ADR-0005 |
| T5 | `exclusive` + `--nexus-shares-namespace no` | exit 0; config has `namespaces: [ferrum]`; validates |
| T5b | `exclusive` + `--nexus-shares-namespace yes` | refused, exit 3 |
| T6 | `--stack` api-management fixture (Nexus enabled by profile defaults) | exit 0; owner, repo and environments taken from the stack; reason `Nexus enabled=true (profile:api-management)`; validates |
| T6b | Stack with Nexus + `ownershipMode: exclusive` | refused, exit 3 |
| T6c | Gateway profile with Nexus enabled only in one environment's `overrides` + `--ownership-mode exclusive` | refused, exit 3; reason names `environments.dev.overrides` |
| T6d | Gateway profile, no Nexus | exit 0, shared (GitForgeOps default), `Nexus enabled=false` |
| T6e | `--owner` contradicting the stack | refused, exit 2 |
| T6 | The 4 stack fixtures against `schemas/ferrum-stack.v1alpha1.schema.json` | all valid |
| T7 | Input validation (17 cases) | exit 2 for: `Release`, `settings-audit`, `staging-monitor`, `prod,PROD`, a name with a space, `http://`, a URL with credentials, query or fragment, an environment with no URL, a URL for an undeclared environment, an invalid owner, namespace `Bad`, a non-empty `--out`, `--validate-config` without `--out`, an unknown flag. Exit 3 for `--i-understand-this-modifies-github` without `--execute` |
| T8 | `--execute` with `PATH` restricted to coreutils plus stubs for `gh git docker python3 tar` that log their argv (2026-12-14: 12 checks, run on GNU Bash 5 and 3.2.57) | control run exits 0 and opens the configuration pull request; a failing `template_update.py detect-baseline` (not the last command of step 1), a `git diff --cached --quiet` error (exit 128, not "changes staged"), a failing settings plan (before `--apply`) and a failing configuration-branch push each exit 5, with no later `bootstrap_repo_settings.py`/`--apply`, `gh secret set` or `gh pr create` |

The configuration was validated by GitForgeOps' own parser (`src/config/repo_config.rs`, strict) through the
pinned image, and by the upstream bootstrap script's line reader. **No upstream JSON schema exists for
`.gitforgeops/config.yaml`.** The only schema in v1.0.1 is
`contracts/ferrum-contracts/schemas/gitforgeops-resource/v1.schema.json`, which covers resource files. A
deliberately bad key (`bogus: 1`) is rejected by the image with `unknown field `bogus`, expected one of overlay,
live_review, namespace_filter, apply_strategy, ownership, monitoring, promotion` (checked by hand during
development).

## Not tested

- `--execute` with `--i-understand-this-modifies-github` against GitHub. Only the stubbed T8 runs it; real
  repository creation, `bootstrap_repo_settings.py --apply`, `gh secret set FERRUM_GATEWAY_URL`, and the
  configuration pull request are unexercised.
- `--execute` without the acknowledgement flag. It is refused before any other check (exit 3, first
  statements after argument parsing), but it was not run, because the instruction was never to run the
  script with `--execute`.
