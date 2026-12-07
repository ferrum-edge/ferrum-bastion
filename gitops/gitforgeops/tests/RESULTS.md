# bootstrap.sh tests: results

Real run of [`run.sh`](run.sh). The suite runs **dry runs only**: by instruction nothing here creates a
repository or changes GitHub settings, so `--execute` has never been run.

| | |
|---|---|
| Date | 2026-12-06 (local), run 2026-12-07T00:28Z |
| Host | macOS on Apple silicon; Docker 29.5.2, linux/arm64 |
| GitForgeOps | checkout at v1.0.1 = `a8e5757b1092228a3aa8e8e170c020801f76e476`; image `docker.io/ferrumedge/ferrum-edge-git-forge-ops@sha256:3342387dbd1357fc6cd0d033814b403b5622be1053c523c536e8401abc6d5dd6` (`gitforgeops 1.0.1`) |

```bash
PYTHON_YAML=<python with PyYAML> PYTHON_JSONSCHEMA=<python with jsonschema + PyYAML> \
  gitops/gitforgeops/tests/run.sh --gfo-checkout <ferrum-edge-git-forge-ops checkout at v1.0.1>
```

Result: **exit 0, 60 PASS, `failures: 0`**, about 3.4 s. Validation containers ran with `--rm`; none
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

The configuration was validated by GitForgeOps' own parser (`src/config/repo_config.rs`, strict) through the
pinned image, and by the upstream bootstrap script's line reader. **No upstream JSON schema exists for
`.gitforgeops/config.yaml`.** The only schema in v1.0.1 is
`contracts/ferrum-contracts/schemas/gitforgeops-resource/v1.schema.json`, which covers resource files. A
deliberately bad key (`bogus: 1`) is rejected by the image with `unknown field `bogus`, expected one of overlay,
live_review, namespace_filter, apply_strategy, ownership, monitoring, promotion` (checked by hand during
development).

## Not tested

- `--execute` with `--i-understand-this-modifies-github`. The whole GitHub-modifying path is unexercised:
  repository creation, `bootstrap_repo_settings.py --apply`, `gh secret set FERRUM_GATEWAY_URL`, and the
  configuration pull request.
- `--execute` without the acknowledgement flag. It is refused before any other check (exit 3, first
  statements after argument parsing), but it was not run, because the instruction was never to run the
  script with `--execute`.
