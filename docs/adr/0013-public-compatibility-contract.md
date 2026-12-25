# ADR-0013: The public compatibility contract from the first release

- Status: accepted
- Date: 2026-12-25

## Context
Bastion's first public release is 1.4.0, together with the rest of the Ferrum suite. The changelog
promises Semantic Versioning, but nothing said over which interface, and three texts contradicted a
1.x version number:
- ADR-0003 lets `v1alpha1` change incompatibly before `v1`, with only a migration note. The stack file
  is the interface users write, so that would make every 1.x release a possible breaking change;
- the JSON documents and the lockfile carry the same `apiVersion`, so the same freedom seemed to
  apply to them;
- `SECURITY.md` defined support only for versions before 1.0.0.

## Decision
- [`docs/support-policy.md`](../support-policy.md) is the contract. It follows Ferrum Edge's policy:
  only the newest release is supported, fixes come from `main` without backports, and a deprecation
  lasts at least one further minor release and 90 days, with removal in a major release.
- Within a major version these stay compatible: commands and flags, exit codes, the JSON documents'
  `kind` and documented fields, and the `v1alpha1` stack schema, which changes only by addition.
- The lockfile is a derived file. The commands that render or deploy use only a lock equal to the one
  the release computes (`bastionVersion` apart) and refuse any other with exit 3; `lock` and
  `--update-lock` replace it whole. Read-only commands and `destroy` do not enforce it. It is not
  promised that a lock survives an update of the CLI, because it pins the bundles embedded in the CLI.
- `apiVersion` keeps the name `v1alpha1`. Renaming it now would break every existing stack file and
  recorded result without changing a promise.
- Everything ADR-0009 calls `experimental`, all three clouds included, is outside the contract.
- The command line and the schema are recorded in `cli/tests/contract/`. A test compares them with the
  code, so a change to the public interface always appears in a diff.

This amends ADR-0003: its last rule ("`v1alpha1` may change incompatibly before `v1`") no longer
applies from 1.4.0 on.

## Consequences
- Adding a flag or a stack field means recording it (`BASTION_UPDATE_CONTRACT=1`), and a mistake in a
  released name stays until a major version.
- Qualification does not follow from stability: a stable interface can drive a target that is only
  `partial` or `experimental`, and `docs/STATUS.md` remains the one place that says which.
