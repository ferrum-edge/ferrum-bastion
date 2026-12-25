# Making a Bastion release

For maintainers. A version tag builds, tests and signs a **draft** GitHub release; a person publishes
it. Users install it as [the installation guide](installation.md) describes, and the
[support policy](../support-policy.md) says what a version number promises.

| Workflow | Started by | What it can do |
|---|---|---|
| `release-build.yml` | the other two | everything without privilege: CI, the four programs, the bundles archive, tests of the packaged files, `SHA256SUMS`. Read-only token, no signing identity |
| `release-rehearsal.yml` | a person, on any branch | runs `release-build.yml` and keeps the unsigned files as workflow artifacts. It has no job that signs or writes |
| `release.yml` | pushing a tag `vX.Y.Z` | runs `release-build.yml`, then signs, attests, and creates or completes the draft |

As of 2026-12-25 none of these workflows has run. Until a rehearsal has passed, treat every step below
as untested.

## 1. Prepare

1. Set `version` in `cli/Cargo.toml` (and `Cargo.lock`), and move the changelog's `[Unreleased]` entries
   into a `## [X.Y.Z] - date` section. The tag is refused without both.
2. Read `git diff <last tag> -- cli/tests/contract/`. A removed or changed line breaks the
   [support policy](../support-policy.md) unless this is a major release.
3. Check that `docs/STATUS.md` describes this commit, and merge to `main`.

## 2. Rehearse

In **Actions > Release rehearsal > Run workflow**, choose the branch. The run performs the same build
that the tag will:

- each Linux program is linked against glibc 2.28, its libraries and symbol versions are inspected, and
  it runs on AlmaLinux 8 without a network, on x86_64 and on Arm;
- each macOS program runs on macOS 15 on its own architecture;
- the extracted archives go from `init` to `render` in an empty directory, and through the examples;
- the packaged Linux program deploys, verifies and destroys real stacks on Docker Compose and on kind.

The artifact `release-unsigned` holds the files a release would have, except the signature. The summary
of the run shows the release notes.

## 3. Tag

```bash
git switch main && git pull --ff-only
git tag -a v1.4.0 -m "Ferrum Bastion 1.4.0"      # the version from step 1
git push origin v1.4.0
```

The last job, **Draft GitHub release**, creates the draft with eleven files (five archives, four SBOMs,
`SHA256SUMS` and its signature bundle), downloads them again, and checks every digest, the signature and
the provenance of every archive.

## 4. If the run fails

Use **Re-run failed jobs** (or **Re-run all jobs**) on the same run. The last job completes an existing
draft instead of making another: it keeps the files whose digest matches, replaces half-uploaded and
different ones, and verifies the result. It stops, and changes nothing, when

- the release of this tag is already published;
- the draft was made from another commit, or two releases use the tag;
- the draft holds a file that the release does not have;
- the tag no longer points at the commit that was built.

Look at the draft yourself in these cases, and delete it only when you know where it came from.

If the code has to change, do not move the tag once anyone could have fetched it: fix `main` and release
the next patch version.

## 5. Publish by hand

Nothing publishes the draft automatically. Before you do:

1. The run is green, **Draft GitHub release** included.
2. On a machine that did not build it, download the draft's files with
   `gh release download v1.4.0 -R ferrum-edge/ferrum-bastion` (drafts are visible only to maintainers)
   and run the "Verify" and "Install" blocks of the [installation guide](installation.md).
3. Follow the [Compose quick start](getting-started-compose.md) with that program and those bundles.
4. Read the release notes.

Then publish the draft on GitHub. Do not replace a file of a published release: release a new patch
version instead. Afterwards update the website ([website-integration.md](../website-integration.md)).
