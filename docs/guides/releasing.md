# Making a Bastion release

For maintainers. A version tag builds, tests and signs a **draft** GitHub release; a person publishes
it. Users install it as [the installation guide](installation.md) describes, and the
[support policy](../support-policy.md) says what a version number promises.

| Workflow | Started by | What it can do |
|---|---|---|
| `release-build.yml` | the other two | everything without privilege: CI, the four programs, the bundles archive, tests of the packaged files, `SHA256SUMS`. Read-only token, no signing identity |
| `release-rehearsal.yml` | a person, on any branch | runs `release-build.yml` and keeps the unsigned files as workflow artifacts. It has no job that signs or writes |
| `release.yml` | pushing a tag `vX.Y.Z` | runs `release-build.yml`, then signs, attests, and creates or completes the draft |

How 1.4.0, the first release, went on 2026-12-26:

- The rehearsal of the release branch passed
  ([run 51896938244](https://github.com/ferrum-edge/ferrum-bastion/actions/runs/51896938244)).
- `release.yml` built, tested, signed and attested the files
  ([run 51905685405](https://github.com/ferrum-edge/ferrum-bastion/actions/runs/51905685405)). Its last job,
  **Draft GitHub release**, failed: `release.py` asked GitHub for the tag under an address that GitHub
  answers with HTTP 422. The run therefore shows as failed.
- The tag was not moved. A maintainer downloaded the run's artifact `release-assets`, created the draft from it
  with the corrected `release.py`, and then did step 5, also with the corrected script. The script at the
  commit of `v1.4.0` still has the mistake.

1.5.0 followed on 2026-12-29. The rehearsal
([run 52554272528](https://github.com/ferrum-edge/ferrum-bastion/actions/runs/52554272528)) and the whole release
workflow ([run 52572762894](https://github.com/ferrum-edge/ferrum-bastion/actions/runs/52572762894)) passed, the
corrected last job included. The draft was verified, installed from and published as in step 5.

1.6.0 followed on 2026-12-30 in the same way: the rehearsal
([run 52772470730](https://github.com/ferrum-edge/ferrum-bastion/actions/runs/52772470730)) and the release workflow
([run 52804890863](https://github.com/ferrum-edge/ferrum-bastion/actions/runs/52804890863)) passed, and the draft was verified,
installed from and published as in step 5.

1.7.0 followed on 2027-01-01 in the same way: the rehearsal
([run 53076954292](https://github.com/ferrum-edge/ferrum-bastion/actions/runs/53076954292)) ran before the last text corrections of the
pull request, and the release workflow
([run 53086049457](https://github.com/ferrum-edge/ferrum-bastion/actions/runs/53086049457)) passed on the tag.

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
- the packaged Linux program deploys, verifies and destroys real stacks on Docker Compose and on kind, one of
  them the shipped `examples/kubernetes-evaluation`.

The artifact `release-unsigned` holds the files a release would have, except the signature. The summary
of the run shows the release notes.

## 3. Tag

```bash
git switch main && git pull --ff-only
git tag -a v1.7.0 -m "Ferrum Bastion 1.7.0"      # the version from step 1
git push origin v1.7.0
```

The last job, **Draft GitHub release**, creates the draft with eleven files (five archives, four SBOMs,
`SHA256SUMS` and its signature bundle), downloads them again, and checks every digest, the signature and
the provenance of every archive.

## 4. If the run fails

Use **Re-run failed jobs** (or **Re-run all jobs**) on the same run. The last job completes an existing
draft instead of making another: it keeps the files whose digest matches, replaces half-uploaded and
different ones, and verifies the result. It stops when

- the release of this tag is already published;
- the draft was made from another commit, or two releases use the tag;
- the draft holds a file that the release does not have;
- the tag no longer points at the commit that was built.

It checks all of this before it changes the draft, and again, with every file's digest, before it reports
success. Directly before every deletion and upload it checks less: that the release with the draft's id
still belongs to this tag, is an unpublished draft made from this commit, and that the tag has not moved.
So a second draft of the tag, or a foreign file, that appears during the uploads stops the run only at the
end, after the remaining changes to the original draft. GitHub cannot make a check and a change one step, so a moment remains
between the two: a draft published in exactly that moment could still receive that one change. **Do not
publish while the workflow runs.** If you did, treat the release as unverified: check the published
files against the run's `SHA256SUMS`, and release a new patch version if they differ.

Look at the draft yourself in these cases, and delete it only when you know where it came from.

If the code has to change, do not move the tag once anyone could have fetched it: fix `main` and release
the next patch version.

## 5. Publish by hand

Nothing publishes the draft automatically. Before you do:

1. The run is green, **Draft GitHub release** included.
2. On another machine, verify the whole draft and install from the verified files (below).
3. Follow the [Compose quick start](getting-started-compose.md) with that program and those bundles.
4. Read the release notes.
5. If any time has passed since step 2, run the `verify` command again (with another `--keep` directory,
   or none).

For step 2 the machine needs Git, Python 3.10 or later, `cosign` 3 or later and `gh`, signed in as someone who may
write to the repository, because GitHub shows drafts to nobody else. Set `VERSION` to the version from
step 1 of [Prepare](#1-prepare), without the `v`, and `COMMIT` to the full commit you meant to release, from
the machine where you made the tag (`git rev-parse "vX.Y.Z^{commit}"`), not from the draft:

```bash
VERSION=
COMMIT=
(
  set -eu
  : "${VERSION:?set VERSION, for example 1.5.1}" "${COMMIT:?set COMMIT to the full commit}"
  git clone --quiet https://github.com/ferrum-edge/ferrum-bastion.git release-tools
  git -C release-tools checkout --quiet "$COMMIT"
  python3 release-tools/scripts/release/release.py verify "$VERSION" --commit "$COMMIT" --keep verified
)
```

It changes nothing on GitHub. It checks that the release is an unpublished draft of that commit, that
the tag points there, that the draft holds exactly the eleven files, their checksums, the signature, and
the provenance of all five archives. Only when it ends with `11 assets of commit ... verified`, install
from its files (`PLATFORM` is `linux-x86_64`, `linux-aarch64`, `macos-aarch64` or `macos-x86_64`):

```bash
PLATFORM=linux-x86_64
(
  set -eu
  cd verified
  tar -xzf "ferrum-bastion-$PLATFORM-$VERSION.tar.gz"
  tar -xzf "ferrum-bastion-bundles-$VERSION.tar.gz"
  mkdir -p "$HOME/.local/bin"
  install -m 0755 "ferrum-bastion-$PLATFORM-$VERSION/ferrum-bastion" "$HOME/.local/bin/ferrum-bastion"
  "$HOME/.local/bin/ferrum-bastion" --version
)
```

Then publish the draft on GitHub. Do not replace a file of a published release: release a new patch
version instead. Afterwards update the website ([website-integration.md](../website-integration.md)).
