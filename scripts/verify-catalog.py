#!/usr/bin/env python3
"""Verify the Ferrum Bastion catalog.

Offline (default): structural and cross-reference checks over catalog/, profiles/ and
examples/ that need no network access:

  * every document parses and carries apiVersion bastion.ferrumedge.com/v1alpha1;
  * product ids match file names; commits are full 40-hex SHAs; image digests, binary
    and archive sha256 values are well formed;
  * every "requires" pin (edge version, edge image digest, alloy, contracts) of a product
    version agrees with the other products' catalog entries;
  * every suite release names existing product versions that satisfy each other's
    requirements, and upgrades only from earlier suites, each with a recorded upgrade and
    recovery (upgradeEvidence, scripts/upgrade_evidence.py);
  * every vendored chart a product version names is the copy UPSTREAM.md says was taken from
    a catalog version of that product: same repository, path, tag and commit, and a Chart.yaml
    with the catalog's chart version and appVersion;
  * third-party images are pinned by digest and carry a license; every suite after the ones that
    share catalog/dependencies.yaml pins its own (ADR-0012);
  * profiles reference known products and targets;
  * provider statuses use the qualification vocabulary;
  * example stack files validate against the FerrumStack schema (when jsonschema is
    installed).

Online (--online): re-resolve every catalog image digest from its registries with
`docker buildx imagetools inspect` (a third-party tag must still give the digest the current suite
and the candidates pin; of an older suite's image only the digest must still exist), every pinned release asset checksum from the
product's GitHub release (`<asset>.sha256` siblings or SHA256SUMS), and the git tree of every
vendored chart at its version's tag, which the vendored bytes must equal. Online mode reads
public registries and GitHub; it never authenticates and never writes anything.

Exit status: 0 when every check passes, 1 when any check fails, 2 on usage errors.
"""

from __future__ import annotations

import argparse
import json
import re
import shutil
import subprocess
import sys
import urllib.error
import urllib.request
from pathlib import Path

try:
    import yaml
except ImportError:  # pragma: no cover - exercised only on hosts without PyYAML
    print("verify-catalog: PyYAML is required (pip install pyyaml)", file=sys.stderr)
    sys.exit(2)

sys.path.insert(0, str(Path(__file__).resolve().parent))
import upgrade_evidence  # noqa: E402 - scripts/upgrade_evidence.py, beside this file
import vendored_tree  # noqa: E402 - scripts/vendored_tree.py, beside this file

API_VERSION = "bastion.ferrumedge.com/v1alpha1"
SHA40 = re.compile(r"^[0-9a-f]{40}$")
SHA256_HEX = re.compile(r"^[0-9a-f]{64}$")
DIGEST = re.compile(r"^sha256:[0-9a-f]{64}$")
PINNED_REF = re.compile(r"^[a-z0-9.\-/:]+@sha256:[0-9a-f]{64}$")
SUITE_ID = re.compile(r"^\d{4}\.\d{2}\.\d+$")
SEMVER = re.compile(r"(\d+)\.(\d+)\.(\d+)")
VENDORED_PATH = re.compile(r"^kubernetes/helm/vendor/[a-z0-9][a-z0-9.-]*$")
STATUSES = {"qualified", "partial", "experimental", "planned", "unsupported", "qualified-for-tests"}
PROFILE_STATUSES = {"qualified", "partial", "experimental", "planned", "unsupported"}

# Published before a suite pinned its own third-party images: they use catalog/dependencies.yaml, and
# an own list would make their locks stale. Never add a suite here.
SHARED_IMAGE_SUITES = {"2026.12.0", "2026.12.1"}

ROOT = Path(__file__).resolve().parent.parent


class Report:
    def __init__(self) -> None:
        self.errors: list[str] = []
        self.checks = 0

    def check(self, ok: bool, message: str) -> bool:
        self.checks += 1
        if not ok:
            self.errors.append(message)
        return ok


def load_yaml(path: Path, report: Report):
    try:
        with path.open(encoding="utf-8") as handle:
            return yaml.safe_load(handle)
    except (OSError, yaml.YAMLError) as exc:
        report.check(False, f"{rel(path)}: cannot parse: {exc}")
        return None


def rel(path: Path) -> str:
    try:
        return str(path.relative_to(ROOT))
    except ValueError:
        return str(path)


def check_header(doc, path: Path, kind: str, report: Report) -> bool:
    if not report.check(isinstance(doc, dict), f"{rel(path)}: not a mapping"):
        return False
    report.check(doc.get("apiVersion") == API_VERSION, f"{rel(path)}: apiVersion must be {API_VERSION}")
    return report.check(doc.get("kind") == kind, f"{rel(path)}: kind must be {kind}, found {doc.get('kind')!r}")


def iter_images(version: dict):
    for image in version.get("images") or []:
        yield image


def load_products(report: Report) -> dict[str, dict]:
    products: dict[str, dict] = {}
    for path in sorted((ROOT / "catalog" / "products").glob("*.yaml")):
        doc = load_yaml(path, report)
        if doc is None or not check_header(doc, path, "Product", report):
            continue
        meta = doc.get("metadata") or {}
        pid = meta.get("id")
        report.check(pid == path.stem, f"{rel(path)}: metadata.id {pid!r} must equal file name {path.stem!r}")
        report.check(
            str(meta.get("repository", "")).startswith("https://github.com/ferrum-edge/"),
            f"{rel(path)}: metadata.repository must be a ferrum-edge GitHub repository",
        )
        spec = doc.get("spec") or {}
        versions = spec.get("versions") or []
        report.check(bool(versions), f"{rel(path)}: spec.versions is empty")
        seen: set[str] = set()
        for version in versions:
            where = f"{rel(path)}: version {version.get('version')}"
            report.check(version.get("version") not in seen, f"{where}: duplicate version")
            seen.add(version.get("version"))
            report.check(bool(version.get("tag")), f"{where}: missing tag")
            report.check(bool(SHA40.match(str(version.get("commit", "")))), f"{where}: commit must be a 40-hex SHA")
            for image in iter_images(version):
                report.check(bool(DIGEST.match(str(image.get("digest", "")))), f"{where}: image {image.get('variant')} digest malformed")
                report.check(bool(image.get("repositories")), f"{where}: image {image.get('variant')} has no repositories")
                report.check(bool(image.get("tag")), f"{where}: image {image.get('variant')} has no tag")
            for binary in version.get("binaries") or []:
                report.check(bool(SHA256_HEX.match(str(binary.get("sha256", "")))), f"{where}: binary {binary.get('asset')} sha256 malformed")
            for archive in version.get("cliArchives") or []:
                report.check(bool(SHA256_HEX.match(str(archive.get("sha256", "")))), f"{where}: archive {archive.get('asset')} sha256 malformed")
            dist = version.get("distribution") or {}
            for key in ("wheel", "sdist"):
                if isinstance(dist.get(key), dict):
                    report.check(bool(SHA256_HEX.match(str(dist[key].get("sha256", "")))), f"{where}: {key} sha256 malformed")
            build = version.get("build") or {}
            if build.get("base"):
                report.check(bool(PINNED_REF.match(str(build["base"]))) or "@sha256:" in str(build["base"]), f"{where}: build base image must be pinned by digest")
        if pid:
            products[pid] = doc
    return products


def version_entry(products: dict, pid: str, version: str):
    for entry in ((products.get(pid) or {}).get("spec") or {}).get("versions") or []:
        if entry.get("version") == version:
            return entry
    return None


def default_digest(entry: dict | None):
    if not entry:
        return None
    for image in entry.get("images") or []:
        if image.get("variant") == "default":
            return image.get("digest")
    return None


def check_requires(products: dict, report: Report) -> None:
    for pid, doc in products.items():
        for version in (doc.get("spec") or {}).get("versions") or []:
            where = f"catalog/products/{pid}.yaml: version {version.get('version')}"
            requires = version.get("requires") or {}
            edge_version = requires.get("edge")
            if edge_version:
                edge = version_entry(products, "edge", edge_version)
                report.check(edge is not None, f"{where}: requires edge {edge_version}, which is not in the catalog")
                pinned = requires.get("edgeImageDigest")
                if pinned and edge is not None:
                    report.check(pinned == default_digest(edge), f"{where}: edgeImageDigest {pinned} differs from edge {edge_version} default image digest")
            for other in ("alloy", "anvil", "foundry", "nexus"):
                if requires.get(other):
                    report.check(version_entry(products, other, requires[other]) is not None, f"{where}: requires {other} {requires[other]}, which is not in the catalog")
            contracts = version.get("contracts")
            if contracts and contracts != "none":
                report.check(version_entry(products, "contracts", contracts) is not None, f"{where}: contracts {contracts} not in catalog/products/contracts.yaml")


def check_releases(products: dict, report: Report) -> list[dict]:
    releases = []
    for path in sorted((ROOT / "catalog" / "releases").glob("*.yaml")):
        doc = load_yaml(path, report)
        if doc is None or not check_header(doc, path, "SuiteRelease", report):
            continue
        rid = (doc.get("metadata") or {}).get("id")
        report.check(str(rid) == path.stem, f"{rel(path)}: metadata.id must equal file name")
        report.check(bool(SUITE_ID.match(str(rid))), f"{rel(path)}: id must match YYYY.MM.N")
        spec = doc.get("spec") or {}
        members = spec.get("products") or {}
        anchor = spec.get("anchor") or {}
        report.check(members.get(anchor.get("product")) == anchor.get("version"), f"{rel(path)}: anchor must be a member of the release")
        for pid, version in members.items():
            entry = version_entry(products, pid, str(version))
            if not report.check(entry is not None, f"{rel(path)}: {pid} {version} is not in the catalog"):
                continue
            requires = entry.get("requires") or {}
            for dep in ("edge", "alloy", "anvil", "foundry", "nexus"):
                if requires.get(dep) and dep in members:
                    report.check(str(members[dep]) == str(requires[dep]), f"{rel(path)}: {pid} {version} requires {dep} {requires[dep]} but the release pins {members[dep]}")
            contracts = entry.get("contracts")
            if contracts and contracts != "none" and "contracts" in members:
                report.check(members["contracts"] == contracts, f"{rel(path)}: {pid} {version} uses {contracts} but the release pins {members['contracts']}")
        for item in spec.get("evidence") or []:
            pid = item.get("product")
            report.check(pid in members, f"{rel(path)}: evidence for {pid}, which is not a release member")
            declares = item.get("declares") or {}
            if declares.get("edge") and "edge" in members:
                report.check(str(declares["edge"]) == str(members["edge"]), f"{rel(path)}: evidence for {pid} declares edge {declares['edge']}")
            if declares.get("edgeImageDigest") and "edge" in members:
                report.check(declares["edgeImageDigest"] == default_digest(version_entry(products, "edge", str(members["edge"]))), f"{rel(path)}: evidence for {pid} declares a different edge digest")
        for previous in spec.get("upgradeFrom") or []:
            report.check((ROOT / "catalog" / "releases" / f"{previous}.yaml").exists(), f"{rel(path)}: upgradeFrom {previous} has no release file")
            report.check(
                bool(SUITE_ID.match(str(previous)) and SUITE_ID.match(str(rid))) and suite_key(str(previous)) < suite_key(str(rid)),
                f"{rel(path)}: upgradeFrom {previous} is not a suite older than {rid} (a move to an older suite is a restore, ADR-0011)",
            )
        for why in upgrade_evidence.suite_problems(ROOT, doc):
            report.check(False, f"{rel(path)}: {why}")
        releases.append(doc)
    report.check(bool(releases), "catalog/releases: no suite release found")
    return releases


def suite_key(suite_id: str) -> tuple[int, ...]:
    return tuple(int(part) for part in suite_id.split("."))


def version_key(version: str) -> tuple[int, int, int]:
    match = SEMVER.search(version)
    return (int(match[1]), int(match[2]), int(match[3])) if match else (0, 0, 0)


def check_charts(products: dict, report: Report) -> None:
    """A chart's vendoredPath holds the copy taken from the version UPSTREAM.md names. That
    version is the one that recorded the path first; later versions whose chart did not change
    upstream keep the path (scripts/suite-release.py compares git trees). The online check
    compares the bytes themselves with the upstream tree at each version's tag."""
    for pid, doc in sorted(products.items()):
        versions = (doc.get("spec") or {}).get("versions") or []
        by_tag = {str(v.get("tag")): v for v in versions}
        for version in versions:
            where = f"catalog/products/{pid}.yaml: version {version.get('version')}"
            for chart in version.get("charts") or []:
                name, path = chart.get("name"), chart.get("vendoredPath")
                if not path:
                    continue
                source = chart.get("source") or {}
                what = f"{where}: chart {name}"
                report.check(source.get("ref") == version.get("tag"), f"{what}: source.ref {source.get('ref')} must be the version's tag {version.get('tag')}")
                if not report.check(bool(VENDORED_PATH.match(str(path))), f"{what}: vendoredPath {path} must be kubernetes/helm/vendor/<directory>"):
                    continue
                record = vendored_tree.upstream_record(ROOT / path)
                if not report.check(bool(record), f"{what}: {path}/UPSTREAM.md is missing"):
                    continue
                report.check(record.get("repository") == source.get("git"), f"{what}: {path} was copied from {record.get('repository')}, the catalog names {source.get('git')}")
                report.check(record.get("path") == source.get("path"), f"{what}: {path} was copied from {record.get('path')}, the catalog names {source.get('path')}")
                origin = by_tag.get(record.get("tag", ""))
                if report.check(origin is not None, f"{what}: {path} was copied from {record.get('tag')}, which catalog/products/{pid}.yaml does not list"):
                    report.check(record.get("commit") == origin.get("commit"), f"{what}: {path} was copied from commit {record.get('commit')}, the catalog has {origin.get('commit')} for {record.get('tag')}")
                    first = next((c.get("vendoredPath") for c in origin.get("charts") or [] if c.get("name") == name), None)
                    report.check(first == path, f"{what}: {path} holds the {record.get('tag')} copy, which {pid} {origin.get('version')} records at {first}")
                    report.check(
                        version_key(str(origin.get("version"))) <= version_key(str(version.get("version"))),
                        f"{what}: {path} holds a copy from {record.get('tag')}, a newer release",
                    )
                meta = load_yaml(ROOT / path / "Chart.yaml", report)
                if report.check(isinstance(meta, dict), f"{what}: {path}/Chart.yaml is not a mapping"):
                    found = (meta.get("name"), str(meta.get("version")), str(meta.get("appVersion")))
                    want = (name, str(chart.get("version")), str(chart.get("appVersion", meta.get("appVersion"))))
                    report.check(found == want, f"{what}: {path}/Chart.yaml is {found[0]} {found[1]} (app {found[2]}), the catalog has {want[0]} {want[1]} (app {want[2]})")


_LISTINGS: dict[str, list | None] = {}


def github_tree_sha(repository: str, ref: str, path: str) -> str | None:
    """The git tree id of `path` at `ref` in a github.com repository (anonymous contents API; one
    request per parent directory and ref, which keeps within the anonymous rate limit)."""
    owner_repo = repository.removeprefix("https://github.com/").strip("/")
    parent, _, name = path.strip("/").rpartition("/")
    url = f"https://api.github.com/repos/{owner_repo}/contents/{parent}?ref={ref}"
    if url not in _LISTINGS:
        try:
            listing = json.loads(fetch_text(url) or "null")
        except json.JSONDecodeError:
            listing = None
        _LISTINGS[url] = listing if isinstance(listing, list) else None
    return next((e.get("sha") for e in _LISTINGS[url] or [] if e.get("name") == name and e.get("type") == "dir"), None)


def check_images(images: list[dict], path: Path, report: Report) -> dict[str, str]:
    refs: dict[str, str] = {}
    for image in images:
        ref = str(image.get("reference", ""))
        report.check(bool(PINNED_REF.match(ref)), f"{rel(path)}: image {image.get('id')} must be pinned as repo:tag@sha256:<digest>")
        report.check(bool(image.get("license")), f"{rel(path)}: image {image.get('id')} has no license")
        report.check(image.get("id") not in refs, f"{rel(path)}: image {image.get('id')} is listed twice")
        refs[image.get("id")] = ref
    return refs


def check_dependencies(releases: list[dict], report: Report) -> dict[str, bool]:
    """Every pinned third-party reference, and whether its tag must still resolve to its digest: it
    must for the current suite and for candidates. An older suite keeps its pin when the tag moves,
    and so does the current one once a candidate pins the digest of the rebuilt tag."""
    path = ROOT / "catalog" / "dependencies.yaml"
    doc = load_yaml(path, report)
    if doc is None or not check_header(doc, path, "DependencyCatalog", report):
        return {}
    shared = check_images((doc.get("spec") or {}).get("images") or [], path, report)
    pins: dict[str, dict[str, str]] = {}
    for release in releases:
        rid = str((release.get("metadata") or {}).get("id"))
        spec = release.get("spec") or {}
        where = ROOT / "catalog" / "releases" / f"{rid}.yaml"
        if rid in SHARED_IMAGE_SUITES:
            report.check("dependencies" not in spec, f"{rel(where)}: this suite uses the images of {rel(path)}; an own list makes its locks stale")
            pins[rid] = shared
            continue
        own = check_images((spec.get("dependencies") or {}).get("images") or [], where, report)
        missing = sorted(set(shared) - set(own))
        report.check(not missing, f"{rel(where)}: spec.dependencies.images pins no {', '.join(missing)}")
        pins[rid] = own
    live = [r for r in releases if (r.get("spec") or {}).get("supportStatus") == "supported"]
    stable = [str(r["metadata"]["id"]) for r in live if r["metadata"].get("channel") == "stable"]
    followed = {str(r["metadata"]["id"]) for r in live if r["metadata"].get("channel") == "candidate"}
    followed |= {max(stable, key=suite_key)} if stable else set()
    refs = {ref: False for images in pins.values() for ref in images.values()}
    newest = {ref.partition("@")[0]: ref for rid in sorted(followed, key=suite_key) for ref in pins[rid].values()}
    return refs | {ref: True for ref in newest.values()}


def check_providers(report: Report) -> set[str]:
    path = ROOT / "catalog" / "providers.yaml"
    doc = load_yaml(path, report)
    targets: set[str] = set()
    if doc is None or not check_header(doc, path, "ProviderCatalog", report):
        return targets
    spec = doc.get("spec") or {}
    for group in ("targets", "infrastructure", "localClusters"):
        for item in spec.get(group) or []:
            report.check(item.get("status") in STATUSES, f"{rel(path)}: {group}/{item.get('id')} has unknown status {item.get('status')!r}")
            if group == "targets":
                targets.add(item.get("id"))
            if item.get("blueprints"):
                for blueprint in item["blueprints"]:
                    report.check(
                        (ROOT / "terraform" / "blueprints" / blueprint).is_dir() or not (ROOT / "terraform").exists(),
                        f"{rel(path)}: blueprint {blueprint} has no terraform/blueprints/{blueprint} directory",
                    )
    return targets


def check_profiles(products: dict, targets: set[str], report: Report) -> None:
    for path in sorted((ROOT / "profiles").glob("*/profile.yaml")):
        doc = load_yaml(path, report)
        if doc is None or not check_header(doc, path, "Profile", report):
            continue
        meta = doc.get("metadata") or {}
        report.check(meta.get("id") == path.parent.name, f"{rel(path)}: metadata.id must equal directory name")
        report.check(meta.get("status") in PROFILE_STATUSES, f"{rel(path)}: unknown status {meta.get('status')!r}")
        spec = doc.get("spec") or {}
        for pid in spec.get("products") or []:
            report.check(pid in products, f"{rel(path)}: unknown product {pid}")
        for target in spec.get("supportedTargets") or []:
            report.check(target in targets, f"{rel(path)}: unknown target {target}")
        for key in ("summary", "footprint", "costDrivers", "limitations", "evidence"):
            report.check(bool(spec.get(key)), f"{rel(path)}: spec.{key} is required")
        # ADR-0009: qualified/partial need a recorded run that exists in this repository.
        if meta.get("status") in ("qualified", "partial"):
            runs = [e for e in spec.get("evidence") or [] if isinstance(e, str) and e.startswith("tests/")]
            report.check(bool(runs), f"{rel(path)}: status {meta.get('status')} needs tests/... evidence")
            for e in runs:
                target = e.split(":", 1)[0].split(" ", 1)[0]
                report.check((ROOT / target).exists(), f"{rel(path)}: evidence {target} does not exist")


def check_examples(report: Report) -> None:
    schema_path = ROOT / "schemas" / "ferrum-stack.v1alpha1.schema.json"
    schema = json.loads(schema_path.read_text(encoding="utf-8"))
    try:
        import jsonschema  # type: ignore
    except ImportError:
        print("verify-catalog: jsonschema not installed; skipping example validation", file=sys.stderr)
        return
    validator = jsonschema.Draft202012Validator(schema)
    for path in sorted(ROOT.glob("examples/**/ferrum-stack*.yaml")):
        doc = load_yaml(path, report)
        if doc is None:
            continue
        errors = sorted(validator.iter_errors(doc), key=lambda e: list(e.path))
        for error in errors[:5]:
            pointer = "/".join(str(p) for p in error.path)
            report.check(False, f"{rel(path)}: /{pointer}: {error.message}")
        report.check(True, "")


# ---------------------------------------------------------------------------------------
# Online verification
# ---------------------------------------------------------------------------------------


def registry_digest(reference: str) -> str | None:
    docker = shutil.which("docker")
    if docker is None:
        return None
    result = subprocess.run(
        [docker, "buildx", "imagetools", "inspect", reference],
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )
    if result.returncode != 0:
        return None
    for line in result.stdout.splitlines():
        if line.startswith("Digest:"):
            return line.split()[1].strip()
    return None


def fetch_text(url: str) -> str | None:
    request = urllib.request.Request(url, headers={"User-Agent": "ferrum-bastion-catalog-verifier"})
    try:
        with urllib.request.urlopen(request, timeout=60) as response:  # noqa: S310 - fixed https URLs from the catalog
            return response.read().decode("utf-8", "replace")
    except (urllib.error.URLError, TimeoutError):
        return None


def parse_sums(text: str) -> dict[str, str]:
    sums: dict[str, str] = {}
    for line in text.splitlines():
        parts = line.split()
        if len(parts) >= 2 and SHA256_HEX.match(parts[0]):
            sums[parts[-1].lstrip("*").split("/")[-1]] = parts[0]
    return sums


def online(products: dict, dependency_refs: dict[str, bool], report: Report) -> None:
    if shutil.which("docker") is None:
        report.check(False, "online: docker (with buildx) is required to resolve registry digests")
    for pid, doc in sorted(products.items()):
        repo = (doc.get("metadata") or {}).get("repository", "")
        for version in (doc.get("spec") or {}).get("versions") or []:
            tag = version.get("tag")
            for image in iter_images(version):
                for repository in image.get("repositories") or []:
                    ref = f"{repository}:{image.get('tag')}"
                    actual = registry_digest(ref)
                    report.check(actual == image.get("digest"), f"online: {ref} resolves to {actual}, catalog has {image.get('digest')}")
            base_url = version.get("binaryReleaseUrl") or version.get("releaseUrl") or f"{repo}/releases/download/{tag}/"
            for binary in version.get("binaries") or []:
                text = fetch_text(base_url + binary["asset"] + ".sha256")
                actual = parse_sums(text or "").get(binary["asset"]) or (text or "").split()[0:1]
                actual = actual if isinstance(actual, str) else (actual[0] if actual else None)
                report.check(actual == binary.get("sha256"), f"online: {pid} {binary['asset']} sha256 {actual} != catalog {binary.get('sha256')}")
            assets = list(version.get("cliArchives") or [])
            dist = version.get("distribution") or {}
            assets += [dist[k] for k in ("wheel", "sdist") if isinstance(dist.get(k), dict)]
            for chart in version.get("charts") or []:
                if not chart.get("vendoredPath") or not VENDORED_PATH.match(str(chart["vendoredPath"])):
                    continue
                local = ROOT / chart["vendoredPath"]
                have = vendored_tree.tree_sha(local) if local.is_dir() else None
                source = chart.get("source") or {}
                want = github_tree_sha(str(source.get("git", repo)), str(tag), str(source.get("path")))
                what = f"online: {pid} {version.get('version')} chart {chart.get('name')}"
                if report.check(want is not None, f"{what}: cannot read the tree of {source.get('path')} at {tag} from GitHub"):
                    report.check(have == want, f"{what}: {chart['vendoredPath']} is tree {have}, {source.get('path')} at {tag} is {want}")
            sums_name = version.get("checksumsAsset") or dist.get("checksumsAsset")
            if assets and sums_name:
                sums = parse_sums(fetch_text(base_url + sums_name) or "")
                for asset in assets:
                    report.check(sums.get(asset["asset"]) == asset.get("sha256"), f"online: {pid} {asset['asset']} sha256 {sums.get(asset['asset'])} != catalog {asset.get('sha256')}")
    for ref, follows_tag in dependency_refs.items():
        name, _, digest = ref.partition("@")
        if follows_tag:
            actual = registry_digest(name)
            report.check(actual == digest, f"online: {name} resolves to {actual}, the catalog pins {digest}: a new pin is a new suite (docs/guides/new-suite-release.md)")
        else:
            report.check(registry_digest(ref) == digest, f"online: {ref}, a pin that a newer suite replaced, is no longer in its registry")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--online", action="store_true", help="also re-resolve registry digests, release checksums and vendored chart trees")
    args = parser.parse_args()

    report = Report()
    products = load_products(report)
    check_requires(products, report)
    releases = check_releases(products, report)
    check_charts(products, report)
    refs = check_dependencies(releases, report)
    targets = check_providers(report)
    check_profiles(products, targets, report)
    check_examples(report)
    if args.online:
        online(products, refs, report)

    if report.errors:
        for error in report.errors:
            print(f"FAIL {error}")
        print(f"verify-catalog: {len(report.errors)} of {report.checks} checks failed")
        return 1
    mode = "offline+online" if args.online else "offline"
    print(f"verify-catalog: {report.checks} checks passed ({mode}; {len(products)} products)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
