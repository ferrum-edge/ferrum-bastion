#!/usr/bin/env python3
"""Adopt new upstream Ferrum releases (ADR-0012).

Turns published upstream releases into verified catalog entries and suite releases, and keeps
every pin outside catalog/ on the current suite. The catalog stays the only place a version,
digest or checksum is decided; everything else follows it.

Commands (paths are relative to the repository root):

  status                        newest published release of each product vs. the current suite
  derive <product> <version>    print the catalog entry upstream gives for a release (no write)
  add-version <product> <version>
                                add that entry to catalog/products/<product>.yaml
  new <suite-id> [--latest] [--set product=version ...] [--from <suite-id>]
                                write catalog/releases/<suite-id>.yaml with channel: candidate
  promote <suite-id>            make a candidate suite stable (the current suite), then sync
  sync [--check]                move pins outside catalog/ to the current suite (pin-sites.yaml)
  review <product> <from-tag> <to-tag>
                                list Bastion lines that cite upstream files changed between tags

The network commands read GitHub (with `gh api` when gh is installed and signed in, otherwise
anonymous HTTPS) and resolve image digests with `docker buildx imagetools inspect`. They never
push, tag, publish, pull images or authenticate anywhere; they write only catalog/ files and, for
sync and promote, the pin sites. A value that cannot be resolved from upstream stops the command:
nothing is guessed. Fields upstream does not publish in machine-readable form are carried from the
previous version and printed under "verify by hand".

The current suite is the newest suite release whose channel is stable and whose supportStatus is
supported: the same rule as `ferrum-bastion init` and `ferrum-bastion catalog`.

Exit status: 0 success; 1 a check failed (sync --check), or newer releases exist (status); 2 usage
error, or an upstream value could not be resolved.
"""

from __future__ import annotations

import argparse
import copy
import datetime
import fnmatch
import json
import re
import shutil
import subprocess
import sys
import urllib.error
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path

try:
    import yaml
except ImportError:  # pragma: no cover - exercised only on hosts without PyYAML
    print("suite-release: PyYAML is required (pip install pyyaml)", file=sys.stderr)
    sys.exit(2)

sys.path.insert(0, str(Path(__file__).resolve().parent))
import vendored_tree  # noqa: E402 - scripts/vendored_tree.py, beside this file

ROOT = Path(__file__).resolve().parent.parent
PIN_SITES = "scripts/pin-sites.yaml"
API_VERSION = "bastion.ferrumedge.com/v1alpha1"
SUITE_ID = re.compile(r"^(\d{4})\.(\d{2})\.(\d+)$")
SEMVER = re.compile(r"(\d+)\.(\d+)\.(\d+)")
SHA256_HEX = re.compile(r"^[0-9a-f]{64}$")
SHA40 = re.compile(r"^[0-9a-f]{40}$")
USER_AGENT = "ferrum-bastion-suite-release"
# Products are added in this order so that each one's declared requirements already exist.
PRODUCT_ORDER = ["contracts", "edge", "alloy", "foundry", "nexus", "gitforgeops", "anvil", "migration"]
# Keys whose values are declarations or facts about other things: never rewritten by the
# version substitution that turns the previous entry into the new one.
# vendoredPath is chosen by tree identity below, never by renaming the previous path.
NO_SUBSTITUTE = {"version", "contracts", "requires", "edge", "platforms", "user", "base", "declaredIn", "vendoredPath"}


class Failure(Exception):
    """A value could not be resolved or an input is invalid (exit 2)."""


# --------------------------------------------------------------------------------------------
# Upstream access


class Upstream:
    """Read-only access to GitHub and container registries. Tests substitute a fake."""

    def __init__(self) -> None:
        self.gh = shutil.which("gh")
        self.docker = shutil.which("docker")

    def _api(self, path: str):
        if self.gh:
            res = subprocess.run([self.gh, "api", path], capture_output=True, text=True, timeout=60, check=False)
            if res.returncode == 0:
                return json.loads(res.stdout)
            if "HTTP 404" in res.stderr:
                return None
        request = urllib.request.Request(
            f"https://api.github.com/{path}",
            headers={"User-Agent": USER_AGENT, "Accept": "application/vnd.github+json"},
        )
        try:
            with urllib.request.urlopen(request, timeout=60) as response:  # noqa: S310 - fixed GitHub API host
                return json.loads(response.read().decode("utf-8"))
        except urllib.error.HTTPError as exc:
            if exc.code == 404:
                return None
            raise Failure(f"GitHub API {path}: HTTP {exc.code}") from exc
        except (urllib.error.URLError, TimeoutError) as exc:
            raise Failure(f"GitHub API {path}: {exc}") from exc

    def releases(self, repo: str) -> list[dict]:
        out: list[dict] = []
        for page in (1, 2, 3):
            batch = self._api(f"repos/{repo}/releases?per_page=100&page={page}") or []
            out.extend(batch)
            if len(batch) < 100:
                break
        return out

    def tag(self, repo: str, tag: str) -> dict | None:
        ref = self._api(f"repos/{repo}/git/ref/tags/{tag}")
        if not ref:
            return None
        obj = ref["object"]
        if obj["type"] == "tag":
            annotated = self._api(f"repos/{repo}/git/tags/{obj['sha']}") or {}
            return {"commit": annotated["object"]["sha"], "tagObject": obj["sha"], "date": annotated.get("tagger", {}).get("date", "")}
        commit = self._api(f"repos/{repo}/commits/{obj['sha']}") or {}
        return {"commit": obj["sha"], "tagObject": None, "date": commit.get("commit", {}).get("committer", {}).get("date", "")}

    def text(self, url: str) -> str | None:
        request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
        try:
            with urllib.request.urlopen(request, timeout=60) as response:  # noqa: S310 - https URLs from the catalog
                return response.read().decode("utf-8", "replace")
        except urllib.error.HTTPError as exc:
            if exc.code == 404:
                return None
            raise Failure(f"{url}: HTTP {exc.code}") from exc
        except (urllib.error.URLError, TimeoutError) as exc:
            raise Failure(f"{url}: {exc}") from exc

    def file(self, repo: str, ref: str, path: str) -> str | None:
        return self.text(f"https://raw.githubusercontent.com/{repo}/{ref}/{path}")

    def tree_sha(self, repo: str, ref: str, path: str) -> str | None:
        parent, _, name = path.rstrip("/").rpartition("/")
        listing = self._api(f"repos/{repo}/contents/{parent}?ref={ref}") or []
        for entry in listing:
            if entry.get("name") == name and entry.get("type") == "dir":
                return entry.get("sha")
        return None

    def changed_files(self, repo: str, base: str, head: str) -> tuple[list[str], bool]:
        data = self._api(f"repos/{repo}/compare/{base}...{head}")
        if data is None:
            raise Failure(f"cannot compare {repo} {base}...{head}")
        files = [f["filename"] for f in data.get("files") or []]
        return files, len(files) >= 300  # GitHub truncates the list at 300 files

    def _imagetools(self, args: list[str]) -> str:
        if not self.docker:
            raise Failure("docker (with buildx) is required to resolve image digests")
        res = subprocess.run([self.docker, "buildx", "imagetools", "inspect", *args], capture_output=True, text=True, timeout=120, check=False)
        if res.returncode != 0:
            raise Failure(f"cannot inspect image {args[-1]}: {res.stderr.strip()[:200]}")
        return res.stdout

    def image_digest(self, reference: str) -> str:
        for line in self._imagetools([reference]).splitlines():
            if line.startswith("Digest:"):
                return line.split()[1].strip()
        raise Failure(f"no digest for {reference}")

    def image_platforms(self, reference: str) -> list[str]:
        raw = json.loads(self._imagetools(["--raw", reference]))
        out = []
        for m in raw.get("manifests") or []:
            p = m.get("platform") or {}
            if p.get("os") in (None, "unknown"):
                continue  # attestation manifests
            out.append("/".join(x for x in (p.get("os"), p.get("architecture"), p.get("variant")) if x))
        return sorted(set(out))


# --------------------------------------------------------------------------------------------
# Catalog


def version_key(version: str) -> tuple[int, int, int]:
    m = SEMVER.search(str(version))
    return tuple(int(x) for x in m.groups()) if m else (0, 0, 0)  # type: ignore[return-value]


def suite_key(sid: str) -> tuple[int, int, int]:
    m = SUITE_ID.match(str(sid))
    return tuple(int(x) for x in m.groups()) if m else (0, 0, 0)  # type: ignore[return-value]


def repo_slug(url: str) -> str:
    return url.rstrip("/").removeprefix("https://github.com/")


@dataclass
class Catalog:
    root: Path
    products: dict[str, dict] = field(default_factory=dict)
    suites: dict[str, dict] = field(default_factory=dict)

    @classmethod
    def load(cls, root: Path) -> "Catalog":
        cat = cls(root)
        for path in sorted((root / "catalog" / "products").glob("*.yaml")):
            doc = yaml.safe_load(path.read_text(encoding="utf-8"))
            cat.products[doc["metadata"]["id"]] = doc
        for path in sorted((root / "catalog" / "releases").glob("*.yaml")):
            doc = yaml.safe_load(path.read_text(encoding="utf-8"))
            cat.suites[str(doc["metadata"]["id"])] = doc
        return cat

    def repo(self, pid: str) -> str:
        return repo_slug(self.products[pid]["metadata"]["repository"])

    def versions(self, pid: str) -> list[dict]:
        return list((self.products[pid].get("spec") or {}).get("versions") or [])

    def entry(self, pid: str, version: str) -> dict | None:
        return next((v for v in self.versions(pid) if str(v.get("version")) == str(version)), None)

    def entry_by_tag(self, pid: str, tag: str) -> dict | None:
        return next((v for v in self.versions(pid) if str(v.get("tag")) == tag), None)

    def newest(self, pid: str) -> dict:
        versions = self.versions(pid)
        if not versions:
            raise Failure(f"catalog/products/{pid}.yaml has no version to start from")
        return max(versions, key=lambda v: version_key(v["version"]))

    def current_suite(self) -> dict:
        eligible = [
            s for s in self.suites.values()
            if (s.get("metadata") or {}).get("channel") == "stable" and (s.get("spec") or {}).get("supportStatus") == "supported"
        ]
        if not eligible:
            raise Failure("the catalog has no stable, supported suite release")
        return max(eligible, key=lambda s: suite_key(s["metadata"]["id"]))

    def templates(self, pid: str) -> tuple[str, str]:
        """(version, tag) templates of a product with `{n}` for the X.Y.Z core:
        ('{n}', 'v{n}') for Edge, ('{n}', 'anvil-v{n}') for Anvil, and
        ('contracts-edge-{n}', 'contracts-edge-{n}') for Contracts."""
        e = self.newest(pid)
        core = SEMVER.search(str(e["version"]))
        if not core:
            raise Failure(f"{pid} version {e['version']} has no X.Y.Z core")
        return str(e["version"]).replace(core.group(0), "{n}"), str(e["tag"]).replace(core.group(0), "{n}")

    def contracts_for_edge(self, edge_version: str) -> str | None:
        hits = [v["version"] for v in self.versions("contracts") if str(v.get("edge")) == str(edge_version)]
        return max(hits, key=version_key) if hits else None

    def edge_default_digest(self, edge_version: str) -> str | None:
        e = self.entry("edge", edge_version)
        for image in (e or {}).get("images") or []:
            if image.get("variant") == "default":
                return image.get("digest")
        return None


# --------------------------------------------------------------------------------------------
# Deriving a version entry from upstream


@dataclass
class Derivation:
    entry: dict
    resolved: list[str] = field(default_factory=list)
    declared: list[str] = field(default_factory=list)
    verify: list[str] = field(default_factory=list)
    actions: list[str] = field(default_factory=list)


def substitute(value, old: str, new: str, key: str | None = None):
    if key in NO_SUBSTITUTE:
        return value
    if isinstance(value, dict):
        return {k: substitute(v, old, new, k) for k, v in value.items()}
    if isinstance(value, list):
        return [substitute(v, old, new, key) for v in value]
    if isinstance(value, str):
        return value.replace(old, new)
    return value


def parse_sums(text: str) -> dict[str, str]:
    sums: dict[str, str] = {}
    for line in (text or "").splitlines():
        parts = line.split()
        if len(parts) >= 2 and SHA256_HEX.match(parts[0]):
            sums[parts[-1].lstrip("*").split("/")[-1]] = parts[0]
    return sums


def pin_file(text: str) -> dict[str, str]:
    """`key value` lines of a contracts PIN file (tag, commit, edge_version)."""
    out = {}
    for line in (text or "").splitlines():
        parts = line.split()
        if len(parts) == 2 and not SHA256_HEX.match(parts[0]):
            out[parts[0]] = parts[1]
    return out


def image_ref_parts(reference: str) -> tuple[str, str]:
    """('v1.0.1', 'sha256:...') from 'repo:v1.0.1@sha256:...' (tag may be empty)."""
    name, _, digest = reference.partition("@")
    tail = name.rsplit("/", 1)[-1]
    tag = tail.split(":", 1)[1] if ":" in tail else ""
    return tag, digest


def declarations(cat: Catalog, up: Upstream, pid: str, tag: str, d: Derivation) -> None:
    """Fill requires/contracts/edge from what the product declares at `tag` (machine-readable
    files only). Anything without such a file is carried and listed under verify-by-hand."""
    repo, e = cat.repo(pid), d.entry

    def need(path: str) -> str:
        text = up.file(repo, tag, path)
        if text is None:
            raise Failure(f"{repo}@{tag} has no {path}; cannot read its declared pairing")
        e.setdefault("declaredIn", []).append(path)
        return text

    def set_requires(key: str, value: str, source: str) -> None:
        e.setdefault("requires", {})[key] = value
        d.declared.append(f"requires.{key} = {value} ({source})")

    def contracts_from(source: str, value: str | None) -> None:
        if value:
            e["contracts"] = value
            d.declared.append(f"contracts = {value} ({source})")

    if pid == "contracts":
        m = re.fullmatch(r"contracts-edge-(.+)", tag)
        if not m:
            raise Failure(f"contracts tag {tag} does not name an Edge version")
        e["edge"] = m.group(1)
        d.declared.append(f"edge = {m.group(1)} (tag name)")
    elif pid == "edge":
        contracts = cat.contracts_for_edge(e["version"])
        if contracts:
            contracts_from("catalog contracts entry naming this Edge version", contracts)
        else:
            e["contracts"] = f"contracts-edge-{e['version']}"
            d.actions.append(f"add the contracts release for Edge {e['version']} first: scripts/suite-release.py add-version contracts contracts-edge-{e['version']}")
        if e.get("buildIdentity"):
            d.verify.append(f"buildIdentity {e['buildIdentity']}: confirm the configsync revision (ferrum-edge docs/cp_dp_mode.md, `ferrum-edge --version`)")
    elif pid in ("foundry", "alloy"):
        doc = json.loads(need("docs/compatibility.json"))
        edge = doc.get("edge") or {}
        release = (edge.get("release") or {}).get("version") if isinstance(edge.get("release"), dict) else edge.get("release")
        if not release:
            raise Failure(f"{repo}@{tag} docs/compatibility.json names no Edge release")
        set_requires("edge", str(release).lstrip("v"), "docs/compatibility.json")
        if pid == "foundry":
            digest = image_ref_parts(str(edge.get("image") or ""))[1]
            if not digest:
                raise Failure(f"{repo}@{tag} docs/compatibility.json names no Edge image digest")
            set_requires("edgeImageDigest", digest, "docs/compatibility.json")
            contracts_from("catalog contracts entry for the declared Edge", cat.contracts_for_edge(e["requires"]["edge"]))
        else:
            contracts_from("contracts/ferrum-contracts/PIN", pin_file(need("contracts/ferrum-contracts/PIN")).get("tag"))
    elif pid == "nexus":
        env = dict(
            line.split("=", 1) for line in need("release/compatibility.env").splitlines()
            if "=" in line and not line.lstrip().startswith("#")
        )
        etag, digest = image_ref_parts(env.get("FERRUM_EDGE_IMAGE", ""))
        if not etag or not digest:
            raise Failure(f"{repo}@{tag} release/compatibility.env has no pinned FERRUM_EDGE_IMAGE")
        set_requires("edge", etag.lstrip("v"), "release/compatibility.env")
        set_requires("edgeImageDigest", digest, "release/compatibility.env")
        contracts_from("contracts/ferrum-contracts/PIN", pin_file(need("contracts/ferrum-contracts/PIN")).get("tag"))
    elif pid == "gitforgeops":
        pin = pin_file(need("contracts/ferrum-contracts/PIN"))
        if not pin.get("edge_version"):
            raise Failure(f"{repo}@{tag} contracts/ferrum-contracts/PIN has no edge_version")
        set_requires("edge", pin["edge_version"].lstrip("v"), "contracts/ferrum-contracts/PIN")
        digest = cat.edge_default_digest(e["requires"]["edge"])
        if digest:
            e["requires"]["edgeImageDigest"] = digest
            d.declared.append("requires.edgeImageDigest from the catalog entry of the declared Edge")
        contracts_from("contracts/ferrum-contracts/PIN", pin.get("tag"))
    elif pid == "anvil":
        pin = pin_file(need("contracts/ferrum-contracts/PIN"))
        contracts_from("contracts/ferrum-contracts/PIN", pin.get("tag"))
        contract = cat.entry("contracts", pin.get("tag", ""))
        if pin.get("edge_version"):
            set_requires("edge", pin["edge_version"].lstrip("v"), "contracts/ferrum-contracts/PIN")
        elif contract and contract.get("edge"):
            set_requires("edge", str(contract["edge"]), f"the Edge version {pin.get('tag')} names")
        # Anvil declares no Alloy pairing. Its diagnostic fixture PIN records which Alloy produced
        # a stored example report: test provenance, not a requirement, so it is never turned into
        # requires.alloy (#35). The pairing is checked by hand like Migration's.
        # Read directly, not through need(): it is not a declaration and stays out of declaredIn.
        fixture = up.file(repo, tag, "crates/anvil-diagnostics/tests/fixtures/alloy/PIN")
        alloy_commit = pin_file(fixture).get("commit") if fixture is not None else None
        alloy = next((v for v in cat.versions("alloy") if alloy_commit and v.get("commit") == alloy_commit), None)
        if alloy:
            provenance = f"was produced by Alloy {alloy['version']}"
        elif alloy_commit:
            provenance = f"was produced by Alloy commit {alloy_commit}, which is not in the catalog"
        else:
            provenance = "is absent at this tag"
        d.verify.append(
            "requires.alloy: Anvil declares no Alloy pairing; its diagnostic fixture "
            f"(crates/anvil-diagnostics/tests/fixtures/alloy/PIN) {provenance}. "
            "Import a diagnostic report from the suite's Alloy into this Anvil before promoting"
        )
    elif pid == "migration":
        d.verify.append("requires.edge: ferrum-migration declares its Edge pairing only in prose (README.md, docs/compatibility.md)")
    if pid != "contracts" and e.get("contracts") not in (None, "none") and cat.entry("contracts", e["contracts"]) is None:
        d.actions.append(f"add {e['contracts']} first: scripts/suite-release.py add-version contracts {e['contracts']}")


def derive(cat: Catalog, up: Upstream, pid: str, version: str) -> Derivation:
    if pid not in cat.products:
        raise Failure(f"unknown product {pid!r} (known: {', '.join(sorted(cat.products))})")
    existing = cat.entry(pid, version)
    older = [v for v in cat.versions(pid) if version_key(v["version"]) < version_key(version)]
    template = existing or (max(older, key=lambda v: version_key(v["version"])) if older else cat.newest(pid))
    old = str(template["version"])
    entry = substitute(copy.deepcopy(template), old, version)
    entry["version"] = version
    entry.pop("declaredIn", None)
    if pid != "migration":
        # re-read from the product's own declarations below; Migration declares only in prose
        entry.pop("requires", None)
    d = Derivation(entry)
    repo = cat.repo(pid)
    tag = str(entry["tag"])

    tagged = up.tag(repo, tag)
    if not tagged:
        raise Failure(f"{repo} has no tag {tag}")
    release = next((r for r in up.releases(repo) if r.get("tag_name") == tag), None)
    if release is None or release.get("draft") or release.get("prerelease"):
        raise Failure(f"{repo} {tag} is not a published release")
    old_commit = str(template.get("commit", ""))
    entry["commit"] = tagged["commit"]
    if "tagObject" in entry:
        if not tagged["tagObject"]:
            raise Failure(f"{repo} {tag} is not an annotated tag")
        entry["tagObject"] = tagged["tagObject"]
    entry["released"] = str(release.get("published_at") or tagged["date"])[:10]
    entry = substitute(entry, old_commit, tagged["commit"]) if old_commit and old_commit != tagged["commit"] else entry
    d.entry = entry
    d.resolved.append(f"commit {entry['commit']} (tag {tag}), released {entry['released']}")

    for image in entry.get("images") or []:
        digests = {r: up.image_digest(f"{r}:{image['tag']}") for r in image["repositories"]}
        if len(set(digests.values())) != 1:
            raise Failure(f"{pid} {image['variant']} image: mirrors disagree: {digests}")
        image["digest"] = next(iter(digests.values()))
        if "platforms" in image:
            image["platforms"] = up.image_platforms(f"{image['repositories'][0]}:{image['tag']}")
        if "user" in image:
            d.verify.append(f"images.{image['variant']}.user: confirm the image's USER (Dockerfile at {tag})")
        d.resolved.append(f"image {image['variant']} {image['tag']} = {image['digest']}")

    release_url = f"https://github.com/{repo}/releases/download/{tag}/"
    for binary in entry.get("binaries") or []:
        text = up.text((entry.get("binaryReleaseUrl") or release_url) + binary["asset"] + ".sha256")
        value = (text or "").split()[0:1]
        if not value or not SHA256_HEX.match(value[0]):
            raise Failure(f"{pid} {tag}: no checksum for {binary['asset']}")
        binary["sha256"] = value[0]
        d.resolved.append(f"binary {binary['asset']} sha256 {value[0]}")

    def checksums(name: str, base: str, assets: list[dict]) -> None:
        sums = parse_sums(up.text(base + name) or "")
        for asset in assets:
            if asset["asset"] not in sums:
                raise Failure(f"{pid} {tag}: {name} lists no {asset['asset']}")
            asset["sha256"] = sums[asset["asset"]]
            d.resolved.append(f"{asset['asset']} sha256 {asset['sha256']}")

    if entry.get("cliArchives"):
        checksums(entry.get("checksumsAsset") or "SHA256SUMS", entry.get("releaseUrl") or release_url, entry["cliArchives"])
    dist = entry.get("distribution") or {}
    dist_assets = [dist[k] for k in ("wheel", "sdist") if isinstance(dist.get(k), dict)]
    if dist_assets:
        checksums(dist.get("checksumsAsset") or "SHA256SUMS", release_url, dist_assets)

    for chart in entry.get("charts") or []:
        src = chart.get("source") or {}
        src["ref"] = tag
        meta = yaml.safe_load(up.file(repo, tag, f"{src['path']}/Chart.yaml") or "null")
        if not isinstance(meta, dict):
            raise Failure(f"{repo}@{tag} has no {src['path']}/Chart.yaml")
        chart["version"], chart["appVersion"] = str(meta.get("version")), str(meta.get("appVersion"))
        chart["vendoredPath"] = vendored_chart(cat, up, pid, tag, str(entry.get("commit")), chart, template, d)

    build = entry.get("build")
    if build:
        d.verify.append(f"build.base: confirm the base image docker/Dockerfile uses at {tag} and pin it by digest")
    if entry.get("migrations"):
        d.verify.append("migrations: read the upgrade notes between the two releases")
    declarations(cat, up, pid, tag, d)
    return d


def vendored_chart(cat: Catalog, up: Upstream, pid: str, tag: str, commit: str, chart: dict, template: dict, d: Derivation) -> str:
    """The vendored copy of `chart` at `tag`: a directory whose bytes are the upstream tree at
    the tag (same git tree id) and whose UPSTREAM.md names the release it was copied from.
    The previous version's copy is kept when the chart did not change; a changed chart goes
    beside it, and until it is vendored the derivation lists the command that does it."""
    repo, path = cat.repo(pid), str((chart.get("source") or {}).get("path"))
    want = up.tree_sha(repo, tag, path)
    if not want:
        raise Failure(f"cannot resolve the tree of {path} at {repo}@{tag}")
    previous = next((c.get("vendoredPath") for c in template.get("charts") or [] if c.get("name") == chart["name"]), None)
    dest = f"kubernetes/helm/vendor/{chart['name']}-{tag}"
    for candidate in dict.fromkeys(filter(None, (previous, dest))):
        local = cat.root / candidate
        if not local.is_dir() or vendored_tree.tree_sha(local) != want:
            continue
        record = vendored_tree.upstream_record(local)
        if record.get("path") != path:
            raise Failure(f"{candidate}/UPSTREAM.md records path {record.get('path')!r}, expected {path}")
        source = cat.entry_by_tag(pid, record.get("tag", "")) if candidate == previous else None
        if candidate == dest and (record.get("tag"), record.get("commit")) != (tag, commit):
            raise Failure(f"{dest}/UPSTREAM.md records {record.get('tag')} {record.get('commit')}, expected {tag} {commit}: vendor it again")
        if candidate == previous and (source is None or str(source.get("commit")) != record.get("commit")):
            raise Failure(f"{candidate}/UPSTREAM.md records {record.get('tag')} {record.get('commit')}, which no catalog version matches")
        how = "unchanged upstream, keeps" if candidate == previous else "vendored at"
        d.resolved.append(f"chart {chart['name']} {chart['version']}: tree {want} {how} {candidate}")
        return candidate
    if (cat.root / dest).exists():
        raise Failure(f"{dest} is not the upstream tree of {path} at {tag} ({want}): vendor it again")
    d.actions.append(
        f"chart {chart['name']} changed upstream: vendor it first with "
        f"scripts/vendor-upstream-charts.sh --source <ferrum-edge checkout at {tag}> --tag {tag} "
        f"--commit {commit} --chart {chart['name']} --dest {dest}"
    )
    d.resolved.append(f"chart {chart['name']} {chart['version']}: tree {want}, to be vendored at {dest}")
    return dest


# --------------------------------------------------------------------------------------------
# Writing catalog files


class _Dumper(yaml.SafeDumper):
    def increase_indent(self, flow=False, indentless=False):  # noqa: D401 - PyYAML hook
        return super().increase_indent(flow, False)


def _represent_list(dumper, data):
    flow = bool(data) and all(isinstance(x, (str, int, float, bool)) for x in data) and len(data) <= 8
    return dumper.represent_sequence("tag:yaml.org,2002:seq", data, flow_style=flow or not data)


_Dumper.add_representer(list, _represent_list)


def dump(data) -> str:
    return yaml.dump(data, Dumper=_Dumper, sort_keys=False, width=150, allow_unicode=True)


def insert_version(path: Path, entry: dict) -> None:
    """Insert `entry` as the first item of spec.versions (newest first), keeping comments."""
    text = path.read_text(encoding="utf-8")
    lines = text.splitlines(keepends=True)
    try:
        at = next(i for i, line in enumerate(lines) if line.rstrip() == "  versions:")
    except StopIteration as exc:
        raise Failure(f"{path}: no '  versions:' line") from exc
    block = "".join("    " + line if line.strip() else line for line in dump([entry]).splitlines(keepends=True))
    path.write_text("".join(lines[: at + 1]) + block + "".join(lines[at + 1 :]), encoding="utf-8")


def suite_document(sid: str, base: dict, members: dict[str, str], cat: Catalog, today: str) -> str:
    evidence = []
    for pid in PRODUCT_ORDER:
        if pid not in members or pid == "edge":
            continue
        e = cat.entry(pid, members[pid]) or {}
        declares = dict(e.get("requires") or {})
        if pid == "contracts":
            declares = {"edge": e.get("edge")}
        elif e.get("contracts") and e.get("contracts") != "none":
            declares["contracts"] = e["contracts"]
        repo = cat.repo(pid).split("/")[-1]
        files = ", ".join(e.get("declaredIn") or []) or "carried from the previous suite: verify by hand"
        evidence.append({"product": pid, "declares": declares, "source": f"{repo}@{e.get('tag')} {files}"})
    doc = {
        "apiVersion": API_VERSION,
        "kind": "SuiteRelease",
        "metadata": {"id": sid, "channel": "candidate", "published": today},
        "spec": {
            "anchor": {"product": "edge", "version": members["edge"]},
            "products": {pid: members[pid] for pid in PRODUCT_ORDER if pid in members},
            "evidence": evidence,
            "upgradeFrom": [base["metadata"]["id"]],
            "supportStatus": "supported",
            "endOfSupport": None,
            "notes": [f"Generated by scripts/suite-release.py on {today} from published upstream releases (ADR-0012)."],
        },
    }
    header = (
        f"# Suite release {sid}. Generated by scripts/suite-release.py from published upstream releases;\n"
        "# every pairing below is declared by the product at its release tag (evidence). The channel\n"
        "# stays candidate until `scripts/suite-release.py promote` makes it the current suite.\n"
    )
    return header + dump(doc)


# --------------------------------------------------------------------------------------------
# Pin sync


def tracked_files(root: Path) -> list[str]:
    res = subprocess.run(["git", "-C", str(root), "ls-files", "-z"], capture_output=True, check=False)
    if res.returncode != 0:
        raise Failure("git ls-files failed: sync works on a git checkout")
    return [p for p in res.stdout.decode("utf-8").split("\0") if p]


def matches(path: str, globs: list[str]) -> bool:
    return any(fnmatch.fnmatch(path, g) for g in globs)


def suite_facts(cat: Catalog, suite: dict) -> dict[str, str]:
    facts = {"suite": str(suite["metadata"]["id"])}
    for pid, version in (suite["spec"].get("products") or {}).items():
        e = cat.entry(pid, str(version))
        if e is None:
            raise Failure(f"suite {facts['suite']} pins {pid} {version}, which is not in the catalog")
        facts[f"{pid}.version"] = str(e["version"])
        facts[f"{pid}.tag"] = str(e["tag"])
        facts[f"{pid}.commit"] = str(e["commit"])
        facts[f"{pid}.commit7"] = str(e["commit"])[:7]
        for chart in e.get("charts") or []:
            if chart.get("vendoredPath"):
                facts[f"{pid}.chart.{chart['name']}"] = str(chart["vendoredPath"])
    if "nexus.version" in facts:
        facts["nexus.localImageTag"] = f"{facts['nexus.version']}-{facts['nexus.commit7']}"
    return facts


def hash_moves(cat: Catalog, suite: dict) -> tuple[dict[str, str], dict[str, tuple[str, str]], dict[str, str]]:
    """Old -> current replacements for values unique enough to rewrite anywhere: image digests
    (and the image tag written before them), release checksums and asset names. Vendored chart
    paths are not: the same path also names the chart inside a rendered tree, which never moves
    (`rendered/<stack>/<env>/kubernetes/helm/vendor/ferrum-gateway`). pin-sites.yaml lists the
    places that name the repository's copy."""
    digests: dict[str, str] = {}
    tags: dict[str, tuple[str, str]] = {}
    other: dict[str, str] = {}
    members = suite["spec"].get("products") or {}
    for pid, version in members.items():
        cur = cat.entry(pid, str(version)) or {}
        for e in cat.versions(pid):
            if e is cur:
                continue

            def move(old, new):
                if old and new and old != new:
                    other[str(old)] = str(new)

            for img in e.get("images") or []:
                new = next((i for i in cur.get("images") or [] if i.get("variant") == img.get("variant")), None)
                if new and img.get("digest") != new.get("digest"):
                    digests[img["digest"].removeprefix("sha256:")] = new["digest"].removeprefix("sha256:")
                    tags[img["digest"].removeprefix("sha256:")] = (str(img.get("tag")), str(new.get("tag")))
            for kind, key in (("binaries", ("os", "arch")), ("cliArchives", ("target",))):
                for a in e.get(kind) or []:
                    new = next((b for b in cur.get(kind) or [] if all(b.get(k) == a.get(k) for k in key)), None)
                    if new:
                        move(a.get("sha256"), new.get("sha256"))
                        move(a.get("asset"), new.get("asset"))
            for k in ("wheel", "sdist"):
                a, b = (e.get("distribution") or {}).get(k), (cur.get("distribution") or {}).get(k)
                if isinstance(a, dict) and isinstance(b, dict):
                    move(a.get("sha256"), b.get("sha256"))
                    move(a.get("asset"), b.get("asset"))
    return digests, tags, other


@dataclass
class Finding:
    path: str
    line: int
    found: str
    expected: str
    why: str


def sync(root: Path, check: bool) -> list[Finding]:
    cat = Catalog.load(root)
    suite = cat.current_suite()
    facts = suite_facts(cat, suite)
    config = yaml.safe_load((root / PIN_SITES).read_text(encoding="utf-8")) or {}
    historical = list(config.get("historical") or [])
    rules = list(config.get("rules") or [])
    for rule in rules:
        if rule.get("fact") not in facts:
            raise Failure(f"{PIN_SITES}: rule for unknown fact {rule.get('fact')!r} (known: {', '.join(sorted(facts))})")
        if "(?P<value>" not in rule.get("pattern", ""):
            raise Failure(f"{PIN_SITES}: rule for {rule['fact']} has no (?P<value>...) group")
    digests, tag_moves, other = hash_moves(cat, suite)
    findings: list[Finding] = []
    files = [p for p in tracked_files(root) if not matches(p, historical) and p != PIN_SITES]
    hits = [0] * len(rules)
    digest_re = re.compile(r"(?:(?P<tag>[\w.-]+)@)?(?:sha256:)?(?<![0-9a-f])(?P<hex>[0-9a-f]{64})(?![0-9a-f])") if digests else None
    short_res = [
        (re.compile(rf"(?<![0-9a-f]){re.escape(old[:n])}(?=…|\.\.\.)"), new[:n], old)
        for old, new in {**digests, **{k: v for k, v in other.items() if SHA256_HEX.match(k)}}.items()
        for n in (12, 8)
    ]
    other_res = [
        (re.compile(rf"(?<![\w.-]){re.escape(old)}(?![\w.-])"), new) for old, new in sorted(other.items(), key=lambda kv: -len(kv[0]))
    ]
    for rel in files:
        path = root / rel
        try:
            text = path.read_text(encoding="utf-8")
        except (UnicodeDecodeError, OSError):
            continue
        new_text = text

        def note(m: re.Match, found: str, expected: str, why: str) -> None:
            findings.append(Finding(rel, m.string.count("\n", 0, m.start()) + 1, found, expected, why))

        if digest_re is not None:
            def fix_digest(m: re.Match) -> str:
                hex_ = m.group("hex")
                if hex_ not in digests:
                    return m.group(0)
                tag = m.group("tag")
                old_tag, new_tag = tag_moves[hex_]
                out = m.group(0).replace(hex_, digests[hex_])
                if tag and tag == old_tag:
                    out = new_tag + out[len(tag):]
                note(m, m.group(0), out, "image digest of a version the current suite does not pin")
                return out

            new_text = digest_re.sub(fix_digest, new_text)
        for regex, new, old in short_res:
            def fix_short(m: re.Match, new=new) -> str:
                note(m, m.group(0), new, "abbreviated digest of a version the current suite does not pin")
                return new

            new_text = regex.sub(fix_short, new_text)
        for regex, new in other_res:
            def fix_other(m: re.Match, new=new) -> str:
                note(m, m.group(0), new, "checksum or asset of a version the current suite does not pin")
                return new

            new_text = regex.sub(fix_other, new_text)
        for i, rule in enumerate(rules):
            if not matches(rel, rule.get("files") or []):
                continue
            want = facts[rule["fact"]]
            hits[i] += len(re.findall(rule["pattern"], new_text))

            def fix_rule(m: re.Match, want=want, fact=rule["fact"]) -> str:
                if m.group("value") == want:
                    return m.group(0)
                note(m, m.group("value"), want, f"{fact} pin ({PIN_SITES})")
                s, e = m.span("value")
                return m.group(0)[: s - m.start()] + want + m.group(0)[e - m.start():]

            new_text = re.sub(rule["pattern"], fix_rule, new_text)
        if new_text != text and not check:
            path.write_text(new_text, encoding="utf-8")
    stale = [f"{r['fact']} {r['pattern']!r}" for r, n in zip(rules, hits) if n == 0]
    if stale:
        raise Failure(f"{PIN_SITES}: rules that match nothing (a pin site moved or was removed; update the rule):\n  " + "\n  ".join(stale))
    return findings


# --------------------------------------------------------------------------------------------
# Commands


def print_derivation(pid: str, d: Derivation) -> None:
    print(f"# {pid} {d.entry['version']}")
    print(dump([d.entry]), end="")
    for title, items in (("resolved from upstream", d.resolved), ("declared by the product", d.declared), ("verify by hand", d.verify), ("required first", d.actions)):
        if items:
            print(f"\n{title}:")
            for item in items:
                print(f"  - {item}")


def add_version(root: Path, up: Upstream, pid: str, version: str) -> Derivation:
    cat = Catalog.load(root)
    if cat.entry(pid, version) is not None:
        raise Failure(f"catalog/products/{pid}.yaml already has {version}")
    d = derive(cat, up, pid, version)
    if d.actions:
        print_derivation(pid, d)
        raise Failure(f"{pid} {version} needs the steps under 'required first' before it can be added")
    insert_version(root / "catalog" / "products" / f"{pid}.yaml", d.entry)
    return d


def published_versions(cat: Catalog, up: Upstream, pid: str) -> list[str]:
    """Catalog version strings of the product's published (non-draft, non-prerelease) releases."""
    vt, tt = cat.templates(pid)
    rx = re.compile("^" + re.escape(tt).replace(re.escape("{n}"), r"(\d+\.\d+\.\d+)") + "$")
    out = []
    for r in up.releases(cat.repo(pid)):
        m = rx.match(str(r.get("tag_name", "")))
        if m and not r.get("draft") and not r.get("prerelease"):
            out.append(vt.replace("{n}", m.group(1)))
    return sorted(set(out), key=version_key)


def cmd_status(root: Path, up: Upstream) -> int:
    cat = Catalog.load(root)
    suite = cat.current_suite()
    pins = suite["spec"]["products"]
    newer = 0
    print(f"current suite {suite['metadata']['id']}")
    for pid in PRODUCT_ORDER:
        if pid not in pins:
            continue
        latest = (published_versions(cat, up, pid) or [str(pins[pid])])[-1]
        state = "current"
        if version_key(latest) > version_key(str(pins[pid])):
            newer += 1
            state = "NEWER RELEASE" + (" (already in the catalog)" if cat.entry(pid, latest) else "")
        print(f"  {pid:12} pinned {str(pins[pid]):22} latest {latest:22} {state}")
    if newer:
        print(f"\n{newer} product(s) have a newer release: see docs/guides/new-suite-release.md")
    return 1 if newer else 0


def cmd_new(root: Path, up: Upstream, sid: str, latest: bool, sets: list[str], base_id: str | None) -> int:
    if not SUITE_ID.match(sid):
        raise Failure(f"suite id {sid!r} must look like YYYY.MM.N")
    cat = Catalog.load(root)
    if sid in cat.suites:
        raise Failure(f"catalog/releases/{sid}.yaml already exists")
    base = cat.suites.get(base_id) if base_id else cat.current_suite()
    if base is None:
        raise Failure(f"no suite {base_id}")
    if suite_key(sid) <= suite_key(base["metadata"]["id"]):
        raise Failure(f"suite {sid} must be newer than {base['metadata']['id']}")
    members = {k: str(v) for k, v in base["spec"]["products"].items()}
    wanted: dict[str, str] = {}
    if latest:
        for pid in PRODUCT_ORDER:
            if pid in members:
                versions = published_versions(cat, up, pid)
                if versions and version_key(versions[-1]) > version_key(members[pid]):
                    wanted[pid] = versions[-1]
    for item in sets:
        pid, _, version = item.partition("=")
        if pid not in members or not version:
            raise Failure(f"--set {item!r}: expected product=version for a product of the suite")
        wanted[pid] = version
    verify: list[str] = []
    for pid in PRODUCT_ORDER:
        if pid not in wanted:
            continue
        if Catalog.load(root).entry(pid, wanted[pid]) is None:
            d = add_version(root, up, pid, wanted[pid])
            print(f"added {pid} {wanted[pid]} to catalog/products/{pid}.yaml")
            verify += [f"{pid}: {v}" for v in d.verify]
        members[pid] = wanted[pid]
    cat = Catalog.load(root)
    problems = []
    for pid, version in members.items():
        e = cat.entry(pid, version) or {}
        for dep, need in (e.get("requires") or {}).items():
            if dep in members and str(members[dep]) != str(need):
                problems.append(f"{pid} {version} requires {dep} {need}, the suite would pin {members[dep]}")
        if e.get("contracts") not in (None, "none") and "contracts" in members and e["contracts"] != members["contracts"]:
            problems.append(f"{pid} {version} uses {e['contracts']}, the suite would pin {members['contracts']}")
    if problems:
        raise Failure("the products do not declare one compatible set:\n  " + "\n  ".join(problems) + "\nwait for the lagging product's release or pin its matching version with --set")
    anvil = cat.entry("anvil", members.get("anvil", "")) or {}
    if anvil and "alloy" in members and "alloy" not in (anvil.get("requires") or {}):
        # also when the Anvil entry was added by an earlier (refused) run: nothing checks this pairing
        verify.append(f"anvil {members['anvil']}: declares no Alloy pairing (its fixture PIN is provenance only): import a diagnostic report from Alloy {members['alloy']} into it before promoting")
    today = datetime.date.today().isoformat()
    path = root / "catalog" / "releases" / f"{sid}.yaml"
    path.write_text(suite_document(sid, base, members, cat, today), encoding="utf-8")
    print(f"wrote {path.relative_to(root)} (channel: candidate, upgradeFrom: [{base['metadata']['id']}])")
    # the generated compatibility matrix lists candidates too; keep `make catalog` green
    regenerate_docs(root)
    print_checklist(verify, sid)
    return 0


def print_checklist(verify: list[str], sid: str) -> None:
    print("\nverify by hand:")
    for item in verify or ["(nothing beyond the list below)"]:
        print(f"  - {item}")
    print(
        "\nnext steps (docs/guides/new-suite-release.md):\n"
        "  1. make catalog-online       re-resolve every digest and checksum\n"
        f"  2. scripts/suite-release.py review <product> <old-tag> <new-tag>   per changed product\n"
        "  3. read each product's release notes; keep upgradeFrom only if an in-place upgrade is supported\n"
        f"  4. scripts/suite-release.py promote {sid}   then make check and the e2e suites\n"
        "  5. add a dated record under docs/qualification/ before claiming any status for the new suite"
    )


def regenerate_docs(root: Path) -> None:
    """Rewrite the generated docs (scripts/gen-docs.py) from the catalog; fail if the generator fails."""
    try:
        gen = subprocess.run([sys.executable, str(root / "scripts" / "gen-docs.py")], capture_output=True, text=True, timeout=300, check=False)
    except subprocess.TimeoutExpired as exc:
        raise Failure("scripts/gen-docs.py timed out") from exc
    if gen.returncode != 0:
        raise Failure(f"scripts/gen-docs.py failed: {gen.stderr.strip() or gen.stdout.strip()}")


def cmd_promote(root: Path, sid: str) -> int:
    path = root / "catalog" / "releases" / f"{sid}.yaml"
    if not path.is_file():
        raise Failure(f"no catalog/releases/{sid}.yaml")
    text = path.read_text(encoding="utf-8")
    new, n = re.subn(r"(?m)^(  channel: )candidate$", r"\1stable", text)
    if n != 1:
        raise Failure(f"{path.relative_to(root)} is not a candidate (no 'channel: candidate' line)")
    path.write_text(new, encoding="utf-8")
    print(f"{sid} is now stable")
    return cmd_sync(root, check=False)


def cmd_sync(root: Path, check: bool) -> int:
    findings = sync(root, check)
    suite = Catalog.load(root).current_suite()["metadata"]["id"]
    for f in findings:
        print(f"{f.path}:{f.line}: {f.found} -> {f.expected} ({f.why})")
    if check:
        if findings:
            print(f"suite-release: {len(findings)} pin(s) are not on the current suite {suite}; run scripts/suite-release.py sync")
            return 1
        print(f"suite-release: every pin outside catalog/ follows the current suite {suite}")
        return 0
    if findings:
        regenerate_docs(root)
    print(f"suite-release: {len(findings)} pin(s) moved to suite {suite}")
    if findings:
        print("regenerate derived files if their inputs moved: kubernetes/kustomize/regenerate-base.sh (Helm), "
              "cargo update -p ferrum-alloy in integrations/alloy/reference-service, then make check")
    return 0


CITATION = re.compile(r"(ferrum-[a-z-]+)@(v?[\w.-]*\d)[ :]+((?:[\w.-]+/)*[\w.-]+\.[A-Za-z]+)")


def cmd_review(root: Path, up: Upstream, pid: str, base: str, head: str) -> int:
    cat = Catalog.load(root)
    if pid not in cat.products:
        raise Failure(f"unknown product {pid!r}")
    repo = cat.repo(pid)
    name = repo.split("/")[-1]
    changed, truncated = up.changed_files(repo, base, head)
    changed_set = set(changed)
    sources = [str(s).split()[0] for s in (cat.products[pid].get("spec") or {}).get("sources") or []]
    hits = [f"catalog/products/{pid}.yaml: sources: {s}" for s in sources if s in changed_set]
    for rel in tracked_files(root):
        try:
            text = (root / rel).read_text(encoding="utf-8")
        except (UnicodeDecodeError, OSError):
            continue
        for m in CITATION.finditer(text):
            if m.group(1) == name and m.group(2) == base and m.group(3) in changed_set:
                hits.append(f"{rel}:{text.count(chr(10), 0, m.start()) + 1}: cites {m.group(0)}")
    print(f"{repo} {base}...{head}: {len(changed)} file(s) changed{' (truncated by GitHub at 300)' if truncated else ''}")
    for h in hits:
        print(f"  re-verify {h}")
    if not hits:
        print("  no Bastion citation points at a changed file")
    return 0


def main(argv: list[str] | None = None, root: Path = ROOT, up: Upstream | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("status")
    for name in ("derive", "add-version"):
        p = sub.add_parser(name)
        p.add_argument("product")
        p.add_argument("version")
    p = sub.add_parser("new")
    p.add_argument("suite")
    p.add_argument("--latest", action="store_true")
    p.add_argument("--set", action="append", default=[], metavar="PRODUCT=VERSION")
    p.add_argument("--from", dest="base")
    p = sub.add_parser("promote")
    p.add_argument("suite")
    p = sub.add_parser("sync")
    p.add_argument("--check", action="store_true")
    p = sub.add_parser("review")
    p.add_argument("product")
    p.add_argument("base")
    p.add_argument("head")
    args = parser.parse_args(argv)
    up = up or Upstream()
    try:
        if args.command == "status":
            return cmd_status(root, up)
        if args.command == "derive":
            print_derivation(args.product, derive(Catalog.load(root), up, args.product, args.version))
            return 0
        if args.command == "add-version":
            d = add_version(root, up, args.product, args.version)
            print_derivation(args.product, d)
            print(f"\nadded to catalog/products/{args.product}.yaml")
            return 0
        if args.command == "new":
            return cmd_new(root, up, args.suite, args.latest, args.set, args.base)
        if args.command == "promote":
            return cmd_promote(root, args.suite)
        if args.command == "sync":
            return cmd_sync(root, args.check)
        return cmd_review(root, up, args.product, args.base, args.head)
    except Failure as exc:
        print(f"suite-release: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
