# Adopting new upstream releases: making a suite release

For Bastion maintainers. A new upstream release of a Ferrum product reaches customers only through
a new suite release in `catalog/releases/`, added by a reviewed pull request after the e2e suites
pass on it (ADR-0004). `scripts/suite-release.py` does the mechanical part (ADR-0012). It resolves
every pinned value from the published releases, writes the catalog entries, and moves every pin
outside `catalog/` to the new suite. The maintainer reviews what it cannot decide.

The commands use `<new>` for the new suite id (`YYYY.MM.N`, newer than every existing suite) and
`<tag>` for an upstream release tag.

## Requirements

- Python with `scripts/ci/requirements.txt`, first on `PATH` as `python3` (a virtual environment
  will do); `make PYTHON=<python>` for the make targets.
- `docker buildx` (for `imagetools inspect`; it reads registries and pulls nothing).
  Docker Hub limits anonymous reads: one full `new` plus `make catalog-online` can reach the limit
  (`429 Too Many Requests`). Run `docker login` first, or wait and repeat; a refused run wrote nothing.
- Network access to GitHub, Docker Hub and GHCR.
- `gh`, signed in, avoids GitHub's anonymous rate limit; without it the tool uses anonymous HTTPS.
- The tool never pushes, tags, publishes or authenticates anywhere.

## 1. See what is new

```bash
make suite-status
```

Lists each product's pinned version and newest published release; prereleases are ignored. The
scheduled catalog-drift workflow runs the same check every week and fails while a newer release
exists.

## 2. Vendor changed Helm charts

If Edge's `charts/ferrum-gateway` or `charts/ferrum-mesh` changed since the pinned tag, the next step
stops and prints the vendoring command:

```bash
scripts/vendor-upstream-charts.sh --source <ferrum-edge checkout at <tag>> --tag <tag> \
  --commit <commit> --chart ferrum-gateway --dest kubernetes/helm/vendor/ferrum-gateway-<tag>
```

- **Where the copy goes.** The new chart sits beside the old one, which the older suite keeps
  using.
- **What the script checks.** That the checkout is at the tag's commit (`--commit`, resolved from
  GitHub, must match) and that every file equals the commit's blob.
- **What the next step checks.** The directory's git tree must equal the upstream tree at the tag,
  and its `UPSTREAM.md` must name the tag and commit. A copy of any other release is refused.
- **Checkout.** Use a fresh clone, for example
  `git clone https://github.com/ferrum-edge/ferrum-edge && git -C ferrum-edge checkout <tag>`.
- **Charts whose upstream tree did not change** keep their vendored path.

## 3. Write the candidate suite

```bash
python3 scripts/suite-release.py new <new> --latest --migration-edge <version>
```

`--migration-edge` is the Edge version a new Migration release was verified against. Migration states
it only in prose ([upstream proposal 17](../upstream-proposals.md)): read the release's `README.md` and
`docs/compatibility.md` and pass what they say. The tool stops without it, and refuses a value that
the README's "verified against Ferrum Edge" sentence contradicts. Leave it out when Migration does
not move.

What the tool does:
- **Adds catalog entries.** Each missing product version is added to
  `catalog/products/<product>.yaml`, newest first, with everything resolved from upstream:
  - the tag's commit and release date;
  - image digests, checked across both registry mirrors and every platform;
  - binary, CLI archive and wheel checksums from the release's own checksum files;
  - chart versions;
  - Edge's `buildIdentity`, from the ConfigSync protocol revision in its source;
  - the user of each published image, and the Nexus runtime base image, from its Dockerfile;
  - the product's machine-readable compatibility declarations, noted in `declaredIn`:
    - Foundry and Alloy: `docs/compatibility.json`;
    - Nexus: `release/compatibility.env`;
    - the contracts `PIN` files;
    - the contracts tag name.
- **Writes the suite.** `catalog/releases/<new>.yaml` gets `channel: candidate`,
  `upgradeFrom: []` (no upgrade path; see section 7), and the evidence for each pairing.
- **Regenerates the generated docs** (`scripts/gen-docs.py`): the compatibility matrix lists
  candidates, so `make catalog` passes with the candidate in place. The command fails if the
  generator fails.

**Nothing is written unless everything resolves and forms one compatible set.** A refused run leaves
the catalog as it was. An entry already in the catalog (from `add-version`, or a hand edit) is
resolved again and must agree with upstream.

The tool refuses when:
- a value cannot be resolved (nothing is guessed);
- registry mirrors disagree;
- a checksum is missing;
- the products do not declare one compatible set.

For example, if Foundry's new release still pins the old Edge, wait for the lagging product's
release, or pin a matching version with `--set <product>=<version>`.
`python3 scripts/suite-release.py derive <product> <version>` prints one entry without writing anything.

A candidate is not the current suite: CI stays green, pins stay where they are, and `init` does
not offer it. A test stack can name it explicitly.

### Third-party images

A suite pins PostgreSQL, oauth2-proxy and nginx itself, under `spec.dependencies.images`. `new` copies
the pins of the suite it starts from. To move one, name its new tag; the tool resolves the digest:

```bash
python3 scripts/suite-release.py new <new> --image postgres=docker.io/library/postgres:<tag>
```

`--image` can be repeated and combined with `--latest` and `--set`. Alone, it makes a suite with the same
products and a new image. Never change a pin in a published suite or in `catalog/dependencies.yaml` (the
images of 2026.12.0 and 2026.12.1): that makes the lock of every stack on it stale. `make catalog-online`
fails when upstream has rebuilt a tag the current suite pins; the answer is a new suite too. Once a
candidate pins the new digest, the check asks of the old one only that it still exists.

## 4. Verify by hand

`new` ends with a checklist of every product that moved, whichever run or command added its entry.
Work through it in the same pull request, with the release notes and the upstream files open, and
correct the entry where it is wrong:

- **Carried fields.** They have no machine-readable source upstream, so the tool copies them from the
  previous version: migration lists, and the `base` of the Edge images.
- **Resolved fields that need a look:** Edge's `buildIdentity` (compare a control plane's log line),
  image users and the Nexus runtime base when they changed.
- **Migration's Edge pairing**, as you passed it with `--migration-edge`.
- **Anvil's Alloy pairing.** Anvil declares none ([upstream proposal 18](../upstream-proposals.md)).
  Its Alloy fixture `PIN` names the Alloy that produced a stored example report: provenance, not a
  requirement, so the tool does not turn it into `requires.alloy` and lists it here. Import a
  diagnostic report from the suite's Alloy into the suite's Anvil before promoting; record the
  result in the pull request.
- **Re-resolve independently:**

  ```bash
  make catalog-online
  ```

  It also compares every vendored chart's git tree with the upstream tree at its version's tag.

- **Re-verify citations.** Bastion's docs, bundles and bridge charts cite upstream files at a tag
  (`ferrum-nexus@v1.0.0 src/index.ts`). For each product that moved (the checklist prints the exact
  commands):

  ```bash
  python3 scripts/suite-release.py review <product> <old-tag> <new-tag>
  ```

  It compares the complete file trees of the two tags and lists every Bastion line citing a file that
  changed. If GitHub does not return a complete tree, it says "incomplete review" and exits 2: that is
  not a review, so run it again. Re-check each claim
  (environment variables, ports, defaults, endpoints) against the new tag. Update the line, and
  the bundle it describes, when the fact changed.
- **Bridge charts.** `kubernetes/helm/charts/ferrum-foundry` and `ferrum-nexus` encode upstream
  environment variables and ports. `review` points at their citations; confirm nothing else changed
  in the release notes.
- **Upgrade notes.** Read whether every product supports an in-place upgrade from the previous suite's
  versions, and correct [upgrading](upgrading.md) where the products' procedures changed. Leave
  `upgradeFrom` empty.
- **Third-party images** that moved: their release notes, and whether the new version reads the data of
  the old one (a new PostgreSQL major version does not).
- **Requirements.** Check minimum tool and runtime versions against `catalog/dependencies.yaml`.

## 5. Promote

```bash
python3 scripts/suite-release.py promote <new>
```

`promote` makes the suite `stable`, so it is current, and runs `sync`. `sync` does three things:
- rewrites every pin listed in `scripts/pin-sites.yaml`, vendored chart paths included;
- moves every old image digest, checksum and asset name in tracked files outside the historical
  paths;
- regenerates `docs/`.

A chart path inside a rendered tree (the GitOps examples' `rendered/<stack>/<env>/...`) is where
render writes the chart, so it does not move.

Then regenerate the derived files. The Alloy export needs the suite's CLI
(`cargo install --locked ferrum-alloy-cli --version =<version>`, or `ALLOY_CLI_PATH`); `make test-unit`
fails until it was run:

```bash
kubernetes/kustomize/regenerate-base.sh
(cd integrations/alloy/reference-service && cargo update -p ferrum-alloy)
integrations/alloy/edge/regenerate.sh
make check
```

`make check` runs what CI runs without containers: catalog, unit tests, the CLI's tests, release tooling,
linters, security scans and `test-terraform`. A tool that is not installed is skipped and listed at the
end; CI has them all (`STRICT=1 make check` makes a missing one an error). It does not run the suites of
section 6, `test-ansible`, `test-ansible-containers` (only CI can run it), `zizmor` or `make catalog-online`.

`make catalog` runs `suite-release.py sync --check`, so a pin left on the old suite fails CI.
- **A rule that matches nothing** also fails. When a pin site moves, update its rule in
  `scripts/pin-sites.yaml`.
- **A new pin site** (a file that writes a version, tag, commit or suite id) needs a rule in the
  same change.

What `sync` never touches:
- the historical paths: records of what was tested, fixtures pinned to a named suite, ADRs, the
  changelog, vendored upstream bytes;
- citations.

## 6. Test the new suite and record it

Run every local suite on the promoted tree. The tests read versions, commits, digests and checksums
of the current suite from the catalog (`tests/lib/suite-pins.sh`), so a candidate in the catalog does
not change what they test, and `promote` does. Each results file records the suite and lock digest:

```bash
make e2e-compose e2e-kind e2e-cli-compose e2e-cli-kind test-ansible
```

Two integration tests need more:

```bash
# Upstream checkouts at the suite's tags (`python3 scripts/suite-release.py status` prints each pinned tag).
git clone --branch <migration-tag> https://github.com/ferrum-edge/ferrum-migration <migration-checkout>
git clone --branch <gitforgeops-tag> https://github.com/ferrum-edge/ferrum-edge-git-forge-ops <gfo-checkout>

tests/integration/migration/run.sh --migration-checkout <migration-checkout>
gitops/gitforgeops/tests/run.sh --gfo-checkout <gfo-checkout>
```

- **Tools.** The Migration test runs the `ferrum-migrate` on `PATH` (or `FERRUM_MIGRATE`): install the
  suite's version (`docs/migration/README.md`). `ANVIL_BIN`, `BASTION_BIN` and `PYTHON_JSONSCHEMA` add
  its optional cases.
- **Checkouts.** The Migration test refuses a checkout at another commit or with changed fixtures.
- **kind.** Stop other kind clusters and systemd containers first, also those of the upgrade rehearsal. A Linux host or
  Docker VM with the usual limit of 128 inotify instances per user has no room for a second cluster: `kube-proxy` ends with
  "too many open files", and PostgreSQL never becomes ready.

Then, in the same pull request:

- **Qualification.** Add a dated record under `docs/qualification/`. Statuses for the new suite rest
  only on that record (ADR-0009).
- **Status.** Update the product rows and header of `docs/STATUS.md`, and `docs/benchmarks.md` if
  the measurements were rerun.
- **Changelog.** Add a `CHANGELOG.md` entry naming the suite and its product versions.

The CLI goldens and fixtures under `cli/tests/` stay on the suite they name, which stays in the
catalog. They do not record Bastion's own version, so a version bump leaves them alone. Add fixtures
for the new suite when its rendered output differs in a way worth pinning. The suite tool's own tests
rewind a copy of the repository to the first suite, so they do not depend on which suite is current.

## 7. Offer an upgrade path

A suite starts with `upgradeFrom: []`: `lock` refuses every existing stack that names it (BST-2004), and
new stacks can use it. That is a complete release. A path is added only after someone ran it:

1. Run the [upgrade procedure](upgrading.md) from `<from>` to `<new>` on a disposable deployment that
   holds data: a stack deployed on `<from>`, upgraded and verified. Then go back: restore the backup
   and redeploy `<from>`. Include Edge with a database, and Nexus. `lock` refuses the move until the
   path is listed, so rehearse with a Bastion built from a local, unmerged edit of `upgradeFrom`.
2. Record it in `docs/qualification/<YYYY-MM-DD>-<name>.md`, with this section for the move. Write
   `pass` only for what passed:

   ```markdown
   ## Suite upgrade <from> to <new>

   - Commit: `<40 hex digits: the Bastion commit that ran it>`
   - Target: kubernetes (<what it ran on>)
   - Lock before: `sha256:<64 hex digits>`
   - Lock after: `sha256:<64 hex digits>`
   - Upgrade: pass
   - Recovery: pass
   ```

   `Target` starts with `compose`, `kubernetes` or `vm`.
3. List the path:

   ```bash
   python3 scripts/suite-release.py allow-upgrade <new> <from> --evidence docs/qualification/<record>.md
   ```

   It checks the record and writes `upgradeFrom` and `upgradeEvidence` into the suite file. `promote`
   and `make catalog` make the same check, so a hand-written `upgradeFrom` without a record fails CI.
   The check reads the record; it cannot tell whether the record is true. That is the reviewer's job.
4. Update `docs/STATUS.md` and the last section of [upgrading](upgrading.md).

Never write in a suite's `notes` whether an upgrade is offered. The notes count towards the digest that every
lock of the suite records, so they cannot change after the release; `upgradeFrom` and
`upgradeEvidence` do not count. The note of 2026.12.1 that no upgrade is offered is such a leftover.

Adding a path later does not make the lock of a stack already on `<new>` stale.

## 8. Older suites

Older suites stay in the catalog while stacks may run them. When a suite leaves support:
- set its `supportStatus` to `deprecated` (`validate` then warns, BST-2003) and fill `endOfSupport`;
- remove it only when no supported upgrade path still starts from it.

Removing a suite also removes the vendored charts only it used: a chart directory may go only when
no remaining Edge version names it.
