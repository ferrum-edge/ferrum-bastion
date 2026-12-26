# ADR-0012: Several suite releases in one catalog, and a tool that adopts new upstream releases

- Status: accepted
- Date: 2026-12-07; amended 2026-12-26 (third-party images belong to a suite)

## Context
ADR-0004 makes the catalog the only place a product version, digest or checksum is decided. With
one suite release, moving to the next upstream release meant changing many things by hand:
- every catalog fact (tag commits, image digests, release checksums and asset names, chart
  versions and vendored chart trees) and the suite file;
- about forty pin sites outside the catalog: stack examples, Ansible defaults, tfvars examples,
  values profiles, the kustomize base, e2e scripts, the GitForgeOps bootstrap, the Alloy
  reference service's Cargo pins, the Anvil and Migration scripts.

The CLI also assumed a single suite:
- the gateway chart path was a constant;
- the lock's catalog digest covered the whole catalog, so adding a second suite would have made
  every existing lock stale;
- nothing said which suite new stacks start on, or from which suite a stack may move.

## Decision
- **Several suites coexist** in `catalog/releases/`.
  - The **current suite** is the newest one, by numeric `YYYY.MM.N`, whose `channel` is `stable`
    and whose `supportStatus` is `supported`.
  - `ferrum-bastion init`, `ferrum-bastion catalog`, the generated docs and every pin site
    outside the catalog follow it.
  - Older suites stay, so stacks that locked them keep rendering exactly what they locked.
  - A `candidate` suite is never current. A stack can still name it explicitly to test it in a
    non-production environment.
- **`upgradeFrom` defines the upgrade paths.** A suite's `upgradeFrom` lists the older suites a
  stack may move from in place; `verify-catalog.py` refuses a suite that is not older.
  - It is empty unless the upgrade was run. Each entry needs an `upgradeEvidence` entry naming a dated
    record in `docs/qualification/` whose section for that move states that the upgrade and the
    recovery from the backup both passed (`scripts/upgrade_evidence.py`). `allow-upgrade` adds the
    pair; `promote` and `verify-catalog.py` refuse an entry without it.
  - `ferrum-bastion lock` refuses any other change of `spec.suite` and leaves the lock untouched,
    with exit 3:
    - BST-2004: no supported path;
    - BST-2005: a downgrade.
  - Nexus publishes no image, so a stack names one built from the pinned commit. When the commit
    moves, the image digest must move too (BST-2006, exit 3). `lock`, `render`, `plan` and `deploy`
    compare the digest with the lock on disk, with recorded builds and with the renders deployed for
    the stack. A local Compose build has no such digest: `deploy` compares the image ID behind its tag
    with the build record. `destroy`, `status` and `verify` do not, so a wrong image never blocks a removal.
  - `lock` reports a newer current suite (`newerSuite` in `-o json`). It never changes
    `spec.suite` itself (ADR-0004: no automatic upgrades).
- **`suiteCatalogSha256` replaces `catalogSha256` in the lock.** It covers the selected suite
  file, the pinned version entry of each member product, `dependencies.yaml` (its image list only for a
  suite without its own, see below) and `providers.yaml`. It leaves out `upgradeFrom` and `upgradeEvidence`, which say who may move to the
  suite, not what it deploys. Adding suites or product versions no longer makes other suites' locks stale.
  A lock written before this change reports as stale; `ferrum-bastion lock` rewrites it.
- **Third-party images belong to a suite** (2026-12-26). PostgreSQL, oauth2-proxy and nginx were pinned
  once, in `dependencies.yaml`, so a release that only moved PostgreSQL would have made every lock stale.
  - A suite lists its images under `spec.dependencies.images`: id, purpose, reference by digest,
    license. The lock and its digest take them from there.
  - The suites 2026.12.0 and 2026.12.1 were published without a list. They keep using the one in
    `dependencies.yaml`, which is therefore closed: nothing in it may change. An own list in those two
    files would change their digest, so `verify-catalog.py` refuses it, and it requires one in every
    later suite. Locks written by 1.4.0 are kept in `cli/tests/fixtures/locks-1.4.0/` and compared
    in the unit tests.
  - A new pin is a new suite: `suite-release.py new <suite> --image <id>=<repository>:<tag>` copies the
    base suite's list and resolves the new digest. `promote` and `sync` then move the pins outside
    `catalog/`. A stack moves to it like to any other suite, along `upgradeFrom`.
  - The Compose bundle names the images of the current suite. `render` replaces them with the locked
    ones for a stack on another suite; the files of a stack on the same pins stay byte for byte.
    The bundle's README names no pin, because it is copied into every render.
  - The bridge charts are the same for all suites and their tree digests are in every lock, so `sync`
    leaves the default image of `bastion-postgres` alone. The CLI and the values profiles always set it.
  - `make catalog-online` expects the tag of a pin to still give the pinned digest for the current
    suite and candidates. For older suites it asks only whether the digest still exists; so it does for
    the current suite once a candidate pins the new digest of a rebuilt tag.
  - Tool minimums stay shared in `dependencies.yaml`: changing one still makes every lock stale. So does
    changing anything else in a published suite file except `upgradeFrom` and `upgradeEvidence`: `notes`,
    `supportStatus` and `endOfSupport` count.
- **The gateway chart comes from the lock.** Its path is the Edge version's
  `charts[].vendoredPath`, which must lie under `kubernetes/helm/vendor/` (BST-4111).
  - A chart that changed upstream is vendored beside the old one as
    `kubernetes/helm/vendor/<chart>-<tag>`, with
    `scripts/vendor-upstream-charts.sh --chart --dest --commit`.
  - `suite-release.py` records a path only when the directory's git tree equals the upstream tree
    at the tag and its `UPSTREAM.md` names the release the copy came from. A copy of another
    release is refused.
  - `verify-catalog.py` ties each `UPSTREAM.md` to the catalog version that first recorded the
    path. Online, it compares the directory's tree with the upstream tree at every version's tag.
  - Each suite renders its own chart byte-for-byte (ADR-0007).
- **`scripts/suite-release.py` turns published releases into catalog entries.**
  - What it resolves:
    - tag commits;
    - image digests: both registry mirrors must agree, and every platform is checked;
    - release asset checksums, from the release's own checksum files;
    - chart versions and chart git trees;
    - each product's machine-readable compatibility declarations;
    - Edge's build identity, image users and the Nexus runtime base image, from upstream sources
      and images.
  - It fails closed: a value it cannot resolve stops it, with nothing guessed. Facts upstream
    publishes only in prose are carried from the previous version and listed under "verify by
    hand".
  - What it writes: only `catalog/` files and, on `promote` and `sync`, the pin sites.
  - What it never does: push, tag, publish, pull images or authenticate.
  - `new` writes a `candidate` suite with an empty `upgradeFrom` and the evidence of each pairing. It
    refuses a suite whose members do not declare each other, and writes nothing until every value is
    resolved. Migration's Edge version, stated only in prose, is given with `--migration-edge`. The
    checklist covers every product that moved, whichever run added its entry.
  - `promote` makes a candidate stable, which makes it the current suite.
- **Pins and records.** A pin is a value that must equal the current suite. `scripts/pin-sites.yaml`
  lists the pin sites with a rule each. Image digests, checksums and asset names are unique enough to
  move without a rule. Vendored chart paths have rules: the same path also names the chart inside a
  rendered tree, where render always writes it, and that path never moves.
  - `sync` rewrites the pins.
  - `sync --check` runs in `make catalog` (CI), so a pin left on an older suite fails the build.
  - A rule that matches nothing also fails, so a moved pin site cannot silently stop
    following the catalog.
  - Not pins, and listed as `historical`:
    - records of what was tested: results files, qualification records, `docs/STATUS.md`
      product rows, benchmarks, the changelog;
    - fixtures pinned to a named suite;
    - vendored upstream bytes.
  - Records change only when the tests run again.
- **Citations are re-verified, not rewritten.** `review` lists Bastion lines citing upstream
  files (`ferrum-edge@v1.0.1 docs/x.md`) whose files changed between the two tags. It compares the
  complete git trees and fails when GitHub returns an incomplete one.
- `make suite-status` and the scheduled catalog-drift workflow report newer upstream releases.
  Neither edits the catalog nor opens pull requests.

## Consequences
- Adopting a new upstream release is a reviewed pull request of tool output. The procedure is in
  [docs/guides/new-suite-release.md](../guides/new-suite-release.md). The maintainer still checks:
  - the "verify by hand" items;
  - the bridge charts (`kubernetes/helm/charts/`) against the new releases;
  - the Alloy `Cargo.lock` (`cargo update -p ferrum-alloy`);
  - the regenerated kustomize base.
  A new suite starts as `experimental` evidence-wise: the e2e suites run again on it before
  promotion, and their results files record it.
- Operators upgrade by changing `spec.suite` along `upgradeFrom` and re-locking
  ([docs/guides/upgrading.md](../guides/upgrading.md)). Rollback stays a restore (ADR-0011).
- Upstream products that declare compatibility only in prose (Migration today) or not at all
  (Anvil's Alloy pairing; its fixture `PIN` is test provenance, #35) need a manual check of every
  release. A machine-readable declaration upstream would remove that step; it is
  proposed separately ([docs/upstream-proposals.md](../upstream-proposals.md)).
- Supersedes the "one suite" assumptions of ADR-0004 and the lock fields listed in the render
  contract; ADR-0004's other decisions stand.
