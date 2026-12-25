# Support, versioning and deprecation policy

What a Ferrum Bastion version number promises, how long a release is supported, and what may still
change. It applies to 1.4.0, the first public release, and to every later release
([ADR-0013](adr/0013-public-compatibility-contract.md)). Nothing before 1.4.0 was published, and
nothing before it is supported.

This policy covers the `ferrum-bastion` CLI and the release bundles. The products it deploys follow
their own policies; Ferrum Edge's is
[docs/support_policy.md](https://github.com/ferrum-edge/ferrum-edge/blob/main/docs/support_policy.md).
Whether a capability has been exercised is a separate question, answered only by
[STATUS.md](STATUS.md): a stable flag on an `experimental` target is still an experimental target.

## Supported releases

| Release | Status | How it gets fixes |
|---|---|---|
| Newest release of the newest major version | supported | every fix, security fixes of every severity included, ships in the next patch or minor release, cut from `main` |
| Every earlier release | unsupported | no backports; install the newest release |
| Previous major version (1.x once 2.0.0 exists) | its support end is announced in the release notes of the new major version | see above |

There are no maintenance branches and no long-term-support release.

## What stays compatible

Releases follow [Semantic Versioning 2.0.0](https://semver.org/) over this interface. Within 1.x:

| Interface | Promise | Kept by |
|---|---|---|
| Commands, arguments and flags | A documented one is not removed or renamed, and keeps its meaning and its default | `cli/tests/contract/cli.txt` |
| Exit codes 0 to 6 and 130 | The meanings in the [CLI reference](../cli/README.md#exit-codes) do not change. A single interrupt exits with 1 (BST-6005), also when some targets had already succeeded; a run whose last step had already succeeded counts as succeeded and exits with 0 | `cli/tests/contract.rs`, `cli/tests/cli.rs`, `cli/tests/interrupt.rs`, `cli/tests/executor.rs` |
| `-o json` | Each command prints one JSON object with the same `apiVersion` and `kind`. The fields that the [CLI reference](../cli/README.md#json-output) names are not removed and do not change type | `cli/tests/contract.rs`, `cli/tests/executor.rs` |
| Stack file, `bastion.ferrumedge.com/v1alpha1` | A field is not removed, renamed, retyped or made required, and an accepted `enum` value stays accepted | `cli/tests/contract/stack-schema.v1alpha1.txt` |
| `ferrum-stack.lock` | `render`, `plan`, `provision`, `deploy` and `apply` run only with a lock that matches what this release would write itself, apart from `bastionVersion`. Otherwise they exit with 3 and leave the file unchanged, unless you ask for a new one ([details](#the-lockfile)) | `cli/tests/contract.rs` |

What a script must allow for in a minor release:

- new commands, flags, JSON fields, JSON `status` values, stack fields and diagnostics. Ignore JSON
  fields you do not know;
- a stale lock. The lock pins the bundles embedded in the CLI, so another release can report it stale
  although your stack did not change. Run `ferrum-bastion lock`, review the difference like code, and
  commit it. Pin one CLI version per repository, so that everyone computes the same lock;
- a different render. Rendered files, `renderDigest` and generated resource settings follow the CLI
  version. Review `ferrum-bastion diff` before the first deployment with a new release;
- a higher minimum version of an external tool, of glibc or of macOS, named in the release notes.

`v1alpha1` is the name of the schema, not a warning: within 1.x the promise above replaces the freedom
that an alpha version usually keeps. A `v1` schema can appear beside it in a minor release. Removing
`v1alpha1` needs a deprecation and a major version, and that release documents the conversion.

### The lockfile

- `lock --check`, `render`, `plan`, `provision`, `deploy` and `apply` compare every key of
  `ferrum-stack.lock`, unknown ones included, with the lock this release computes. Only
  `bastionVersion` may differ. Any other difference exits with 3.
- Only `lock`, and `--update-lock` on the commands that have it, write the file. They replace a lock of
  the same suite whole, also one in a format this release does not know: nothing of the old content is
  kept, and only two things are interpreted. Its `suite` decides whether the move to the stack's suite is
  allowed. Its Nexus commit and image digest decide whether a new Nexus commit still names the image of
  the old one, which is refused with BST-2006 (exit 3), also when the suite stays the same.
  `--update-lock` is refused in protected environments (exit 5).
- `status`, `verify`, `diff`, `drift` and `destroy` do not enforce the lock. With a stale or missing one
  they work from the lock this release computes, and write nothing to the file.
- A file that is not JSON is refused with exit 3 by all of these commands, `lock` included.

### Stricter validation

A CLI that accepts a setting it cannot honor gives a false sense of safety. A **minor** release may
therefore start to refuse a stack or an operation that an earlier release accepted when the earlier
release ignored the setting, did something other than its documentation says, or was unsafe with it. The
release notes mark each such change **Breaking**, and the CLI names the field and the fix. A setting that
worked as documented is refused only in a major release, after its deprecation. A security fix may break
this interface in any release when nothing else closes the hole; the advisory says so.

## What is not covered

- **Experimental parts.** They can change or disappear in any minor release, with a release note:
  - all three clouds: AWS, Azure and Google Cloud. That means the modules and blueprints under
    `terraform/`, their variables and outputs, what `spec.targets[].infrastructure.variables` may hold,
    and the templates under `cloud-native/`;
  - every profile that [profiles.md](profiles.md) marks `experimental`;
  - the Kustomize base and overlays, the Argo CD and Flux examples, and the CI templates.
- Human-readable output, wording of messages, and which `BST` code a situation reports.
- The content of `.bastion/`, apart from its place and what the
  [CLI reference](../cli/README.md#state-directory) says it holds. If a release cannot use the state of an
  earlier 1.x release, its notes say so and give the steps.
- Rendered files, Helm values, and the values and templates of the bundled charts.
- The catalog's file format, the scripts, and the `ferrum_bastion` Rust library.
- Upgrades between suite releases. Those follow the suite's `upgradeFrom` and
  [upgrading.md](guides/upgrading.md).

## Deprecation

1. The release that deprecates something is a minor or major release. Its notes and the documentation
   name the replacement, and the CLI warns on use where it can detect it.
2. The old form keeps working for at least one further minor release and 90 days, whichever is longer.
3. It is removed only in a major release, whose notes give the migration.

Experimental parts are exempt.

## Security fixes

Report a vulnerability as [SECURITY.md](../SECURITY.md) describes. A fix ships in the next release from
`main`, whatever its severity; installing the newest release is how you get it.

## Changes to this policy

A change that promises less is announced in the release notes of one minor release before it takes
effect. A change that promises more applies when it is published.
