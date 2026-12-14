# Adopting new upstream releases: making a suite release

For Bastion maintainers. A new upstream release of a Ferrum product reaches customers only through
a new suite release in `catalog/releases/`, added by a reviewed pull request after the e2e suites
pass on it (ADR-0004). `scripts/suite-release.py` does the mechanical part (ADR-0012). It resolves
every pinned value from the published releases, writes the catalog entries, and moves every pin
outside `catalog/` to the new suite. The maintainer reviews what it cannot decide.

The commands use `<new>` for the new suite id (`YYYY.MM.N`, newer than every existing suite) and
`<tag>` for an upstream release tag.

## Requirements

- Python with `scripts/ci/requirements.txt`.
- `docker buildx` (for `imagetools inspect`; it reads registries and pulls nothing).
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
scripts/suite-release.py new <new> --latest
```

What the tool does:
- **Adds catalog entries.** Each missing product version is added to
  `catalog/products/<product>.yaml`, newest first, with everything resolved from upstream:
  - the tag's commit and release date;
  - image digests, checked across both registry mirrors and every platform;
  - binary, CLI archive and wheel checksums from the release's own checksum files;
  - chart versions;
  - the product's machine-readable compatibility declarations, noted in `declaredIn`:
    - Foundry and Alloy: `docs/compatibility.json`;
    - Nexus: `release/compatibility.env`;
    - the contracts `PIN` files;
    - the contracts tag name.
- **Writes the suite.** `catalog/releases/<new>.yaml` gets `channel: candidate`,
  `upgradeFrom: [<current suite>]`, and the evidence for each pairing.
- **Regenerates the generated docs** (`scripts/gen-docs.py`): the compatibility matrix lists
  candidates, so `make catalog` passes with the candidate in place. The command fails if the
  generator fails.

The tool refuses when:
- a value cannot be resolved (nothing is guessed);
- registry mirrors disagree;
- a checksum is missing;
- the products do not declare one compatible set.

For example, if Foundry's new release still pins the old Edge, wait for the lagging product's
release, or pin a matching version with `--set <product>=<version>`. `scripts/suite-release.py derive
<product> <version>` prints one entry without writing anything.

A candidate is not the current suite: CI stays green, pins stay where they are, and `init` does
not offer it. A test stack can name it explicitly.

## 4. Verify by hand

`new` ends with a checklist. Work through it in the same pull request:

- **Carried fields.** Some fields have no machine-readable source upstream, so the tool copies them
  from the previous version and lists them. Today:
  - Edge's `buildIdentity`;
  - the Nexus build base image digest;
  - migration lists;
  - Migration's Edge pairing, which Migration states only in prose
    ([upstream proposal 17](../upstream-proposals.md)).
- **Anvil's Alloy pairing.** Anvil declares none ([upstream proposal 18](../upstream-proposals.md)).
  Its Alloy fixture `PIN` names the Alloy that produced a stored example report: provenance, not a
  requirement, so the tool does not turn it into `requires.alloy` and lists it here. Import a
  diagnostic report from the suite's Alloy into the suite's Anvil before promoting; record the
  result in the pull request.

  Read the release notes and the upstream files, and correct the entry.
- **Re-resolve independently:**

  ```bash
  make catalog-online
  ```

  It also compares every vendored chart's git tree with the upstream tree at its version's tag.

- **Re-verify citations.** Bastion's docs, bundles and bridge charts cite upstream files at a tag
  (`ferrum-nexus@v1.0.0 src/index.ts`). For each product that moved:

  ```bash
  scripts/suite-release.py review <product> <old-tag> <new-tag>
  ```

  It lists every Bastion line citing a file that changed between the two tags. Re-check each claim
  (environment variables, ports, defaults, endpoints) against the new tag. Update the line, and
  the bundle it describes, when the fact changed.
- **Bridge charts.** `kubernetes/helm/charts/ferrum-foundry` and `ferrum-nexus` encode upstream
  environment variables and ports. `review` points at their citations; confirm nothing else changed
  in the release notes.
- **Upgrade paths.** Keep `upgradeFrom` only if every product supports an in-place upgrade from the
  previous suite's versions. Add older suites only when the release notes say so.
- **Requirements.** Check minimum tool and runtime versions against `catalog/dependencies.yaml`.

## 5. Promote

```bash
scripts/suite-release.py promote <new>
```

`promote` makes the suite `stable`, so it is current, and runs `sync`. `sync` does three things:
- rewrites every pin listed in `scripts/pin-sites.yaml`, vendored chart paths included;
- moves every old image digest, checksum and asset name in tracked files outside the historical
  paths;
- regenerates `docs/`.

A chart path inside a rendered tree (the GitOps examples' `rendered/<stack>/<env>/...`) is where
render writes the chart, so it does not move.

Then regenerate the two derived files:

```bash
kubernetes/kustomize/regenerate-base.sh
(cd integrations/alloy/reference-service && cargo update -p ferrum-alloy)
make check
```

`make catalog` runs `scripts/suite-release.py sync --check`, so a pin left on the old suite fails CI.
- **A rule that matches nothing** also fails. When a pin site moves, update its rule in
  `scripts/pin-sites.yaml`.
- **A new pin site** (a file that writes a version, tag, commit or suite id) needs a rule in the
  same change.

What `sync` never touches:
- the historical paths: records of what was tested, fixtures pinned to a named suite, ADRs, the
  changelog, vendored upstream bytes;
- citations.

## 6. Test the new suite and record it

Run every local suite on the promoted tree. Each results file records the suite and lock digest:

```bash
make e2e-compose e2e-kind e2e-cli-compose e2e-cli-kind test-ansible
tests/integration/migration/run.sh
```

Then, in the same pull request:

- **Qualification.** Add a dated record under `docs/qualification/`. Statuses for the new suite rest
  only on that record (ADR-0009).
- **Upgrade evidence.** Run the [upgrade procedure](upgrading.md) once from the previous suite: a
  stack deployed on `<from>`, re-locked to `<new>`, deployed and verified. Record it; this is the
  upgrade evidence ADR-0011 waits for.
- **Status.** Update the product rows and header of `docs/STATUS.md`, and `docs/benchmarks.md` if
  the measurements were rerun.
- **Changelog.** Add a `CHANGELOG.md` entry naming the suite and its product versions.

The CLI goldens and fixtures under `cli/tests/` stay on the suite they name, which stays in the
catalog. Add fixtures for the new suite when its rendered output differs in a way worth pinning.

## 7. Older suites

Older suites stay in the catalog while stacks may run them. When a suite leaves support:
- set its `supportStatus` to `deprecated` (`validate` then warns, BST-2003) and fill `endOfSupport`;
- remove it only when no supported upgrade path still starts from it.

Removing a suite also removes the vendored charts only it used: a chart directory may go only when
no remaining Edge version names it.
