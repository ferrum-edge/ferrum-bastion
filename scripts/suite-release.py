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
  new <suite-id> [--latest] [--set product=version ...] [--image id=repository:tag ...]
      [--from <suite-id>]       write catalog/releases/<suite-id>.yaml with channel: candidate and
                                no upgrade path; nothing is written unless every product resolves
                                and all of them form one compatible set. The third-party images are
                                the base suite's, except those --image pins anew
  allow-upgrade <suite-id> <from-suite-id> --evidence docs/qualification/<record>.md
                                list <from-suite-id> in upgradeFrom; the record must hold a passed
                                upgrade and a passed recovery (scripts/upgrade_evidence.py)
  promote <suite-id>            make a candidate suite stable (the current suite), then sync
  sync [--check]                move pins outside catalog/ to the current suite (pin-sites.yaml)
  review <product> <from-tag> <to-tag>
                                list Bastion lines that cite upstream files changed between tags

derive, add-version and new take --migration-edge <version>: Ferrum Migration states its Edge
pairing only in prose, so a maintainer reads it and records it with this option. The tool refuses a
value that contradicts the README at the tag, and refuses to add a Migration version without one.

The network commands read GitHub (with `gh api` when gh is installed and signed in, otherwise
anonymous HTTPS) and resolve image digests with `docker buildx imagetools inspect`. They never
push, tag, publish, pull images or authenticate anywhere; they write only catalog/ files and, for
sync and promote, the pin sites. A value that cannot be resolved from upstream stops the command:
nothing is guessed. Fields upstream does not publish in machine-readable form are carried from the
previous version and printed under "verify by hand".

The current suite is the newest suite release whose channel is stable and whose supportStatus is
supported: the same rule as `ferrum-bastion init` and `ferrum-bastion catalog`.

Exit status: 0 success; 1 a check failed (sync --check), or newer releases exist (status); 2 usage
error, an upstream value could not be resolved, or a review could not compare every file.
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
import upgrade_evidence  # noqa: E402 - scripts/upgrade_evidence.py, beside this file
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
# Where Ferrum Edge defines the ConfigSync revision of its CP/DP build identity.
CONFIGSYNC_SOURCE = "src/grpc/configsync_lifecycle.rs"
CONFIGSYNC_REVISION = re.compile(r"(?m)^pub const CONFIG_SYNC_PROTOCOL_REVISION: u32 = (\d+);$")
MIGRATION_EDGE = re.compile(r"verified\s+against\s+Ferrum\s+Edge\s+`v(\d+\.\d+\.\d+)`")
TOOL = "python3 scripts/suite-release.py"
# The suites without an own image list, as in scripts/verify-catalog.py. Never add a suite here.
SHARED_IMAGE_SUITES = {"2026.12.0", "2026.12.1"}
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

    def tree(self, repo: str, tag: str) -> dict[str, str]:
        """Every file at `tag` with its object id. The compare API stops at 300 files; a complete
        recursive tree has no such limit, and GitHub says when it had to cut one."""
        tagged = self.tag(repo, tag)
        if not tagged:
            raise Failure(f"{repo} has no tag {tag}")
        data = self._api(f"repos/{repo}/git/trees/{tagged['commit']}?recursive=1")
        if not data or not data.get("tree"):
            raise Failure(f"incomplete review: cannot list the files of {repo}@{tag}")
        if data.get("truncated"):
            raise Failure(f"incomplete review: GitHub truncated the file list of {repo}@{tag}; compare the two tags in a full checkout (git diff --name-only)")
        return {e["path"]: f"{e.get('mode')} {e['sha']}" for e in data["tree"] if e.get("type") != "tree"}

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

    def image_user(self, reference: str, platforms: list[str]) -> str:
        """The USER of an image's configuration, equal on every one of `platforms` ('0' when unset)."""
        raw = json.loads(self._imagetools(["--format", "{{json .Image}}", reference]))
        if "config" in raw:  # a single-platform image
            raw = {"/".join(x for x in (raw.get("os"), raw.get("architecture")) if x): raw}
        # buildx leaves out the default variant (linux/arm64), an index may name it (linux/arm64/v8)
        configs = {k.removesuffix("/v8"): v for k, v in raw.items() if v and not k.startswith("unknown")}
        missing = [p for p in platforms if p.removesuffix("/v8") not in configs]
        if missing or not configs:
            raise Failure(f"image {reference}: no configuration for {', '.join(missing) or 'any platform'}")
        users = {str((c.get("config") or {}).get("User") or "0") for c in configs.values()}
        if len(users) != 1:
            raise Failure(f"image {reference}: platforms run as different users: {sorted(users)}")
        return users.pop()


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
    shared_images: list[dict] = field(default_factory=list)

    @classmethod
    def load(cls, root: Path) -> "Catalog":
        cat = cls(root)
        for path in sorted((root / "catalog" / "products").glob("*.yaml")):
            doc = yaml.safe_load(path.read_text(encoding="utf-8"))
            cat.products[doc["metadata"]["id"]] = doc
        for path in sorted((root / "catalog" / "releases").glob("*.yaml")):
            doc = yaml.safe_load(path.read_text(encoding="utf-8"))
            cat.suites[str(doc["metadata"]["id"])] = doc
        shared = yaml.safe_load((root / "catalog" / "dependencies.yaml").read_text(encoding="utf-8"))
        cat.shared_images = shared["spec"]["images"]
        return cat

    def images(self, suite: dict) -> list[dict]:
        """The third-party images a suite pins: its own list, else catalog/dependencies.yaml (the
        suites published before pins belonged to a suite, ADR-0012)."""
        sid = str(suite["metadata"]["id"])
        if sid in SHARED_IMAGE_SUITES:
            return self.shared_images
        own = ((suite.get("spec") or {}).get("dependencies") or {}).get("images")
        if not own:
            raise Failure(f"catalog/releases/{sid}.yaml pins no third-party images (spec.dependencies.images)")
        return own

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


def declarations(cat: Catalog, up: Upstream, pid: str, tag: str, d: Derivation, migration_edge: str | None) -> None:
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
            d.actions.append(f"add the contracts release for Edge {e['version']} first: {TOOL} add-version contracts contracts-edge-{e['version']}")
        if e.get("buildIdentity"):
            m = CONFIGSYNC_REVISION.search(up.file(repo, tag, CONFIGSYNC_SOURCE) or "")
            if not m:
                raise Failure(f"{repo}@{tag} {CONFIGSYNC_SOURCE} defines no CONFIG_SYNC_PROTOCOL_REVISION; cannot resolve the build identity")
            e["buildIdentity"] = f"{e['version']}+configsync.r{m.group(1)}"
            d.resolved.append(f"buildIdentity {e['buildIdentity']} ({CONFIGSYNC_SOURCE})")
            d.verify.append(f"buildIdentity {e['buildIdentity']}: read from {CONFIGSYNC_SOURCE}; confirm it against a CP or DP log line of the released binary")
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
            contracts_from("catalog contracts entry for the declared Edge", cat.contracts_for_edge(e["requires"]["edge"]) or f"contracts-edge-{e['requires']['edge']}")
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
        m = MIGRATION_EDGE.search(up.file(repo, tag, "README.md") or "")
        stated = m.group(1) if m else None
        says = f"README.md at {tag} says its mappings were verified against Ferrum Edge v{stated}" if stated else f"no 'verified against Ferrum Edge' sentence was found in README.md at {tag}"
        recorded = (e.get("requires") or {}).get("edge")
        if migration_edge and recorded and migration_edge != recorded:
            raise Failure(f"catalog/products/migration.yaml records edge {recorded} for {e['version']}, --migration-edge says {migration_edge}")
        confirmed = migration_edge or recorded
        if confirmed and stated and confirmed != stated:
            raise Failure(f"migration {e['version']}: edge {confirmed} was given, but {says}")
        if confirmed:
            set_requires("edge", confirmed, "prose, confirmed by the maintainer")
            e.setdefault("declaredIn", []).append("README.md (prose, confirmed by the maintainer)")
            d.verify.append(f"requires.edge = {confirmed} was entered by hand: {says}; confirm docs/compatibility.md agrees")
        else:
            d.actions.append(f"{says}. Read README.md and docs/compatibility.md at {tag}, then pass --migration-edge <version> to record the Edge version they name")
    if pid != "contracts" and e.get("contracts") not in (None, "none") and cat.entry("contracts", e["contracts"]) is None:
        d.actions.append(f"add {e['contracts']} first: {TOOL} add-version contracts {e['contracts']}")


def derive(cat: Catalog, up: Upstream, pid: str, version: str, migration_edge: str | None = None) -> Derivation:
    if pid not in cat.products:
        raise Failure(f"unknown product {pid!r} (known: {', '.join(sorted(cat.products))})")
    existing = cat.entry(pid, version)
    older = [v for v in cat.versions(pid) if version_key(v["version"]) < version_key(version)]
    template = existing or (max(older, key=lambda v: version_key(v["version"])) if older else cat.newest(pid))
    old = str(template["version"])
    entry = substitute(copy.deepcopy(template), old, version)
    entry["version"] = version
    entry.pop("declaredIn", None)
    if pid != "migration" or existing is None:
        # re-read from the product's own declarations below. Migration declares only in prose: what
        # a maintainer recorded for this version stays, another version's pairing is never carried.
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
        # by digest: a tag can move between two reads
        pinned = f"{image['repositories'][0]}@{image['digest']}"
        platforms = up.image_platforms(pinned) if "platforms" in image or "user" in image else []
        if "platforms" in image:
            image["platforms"] = platforms
        if "user" in image:
            before, image["user"] = str(image["user"]), up.image_user(pinned, platforms)
            changed = "" if before == image["user"] else f" (was {before} at {template['tag']})"
            d.verify.append(f"images.{image['variant']}.user = {image['user']}{changed}, read from the image: confirm the bundles and charts run it as that user")
        if "base" in image:
            d.verify.append(f"images.{image['variant']}.base = {image['base']}, carried: confirm the Dockerfile's base at {tag}")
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
        dockerfile = str(build.get("dockerfile"))
        stages = re.findall(r"(?mi)^FROM\s+(?:--\S+\s+)*(\S+)", up.file(repo, tag, dockerfile) or "")
        if not stages or not re.search(r"@sha256:[0-9a-f]{64}$", stages[-1]):
            raise Failure(f"{repo}@{tag} {dockerfile}: the final stage has no digest-pinned base image")
        before, build["base"] = str(build.get("base")), stages[-1]
        d.resolved.append(f"build.base {build['base']} ({dockerfile})")
        d.verify.append(f"build.base = {build['base']}{'' if before == build['base'] else f' (was {before})'}, read from {dockerfile}: confirm the runtime stage and its user")
    if entry.get("migrations"):
        d.verify.append(f"migrations: carried ({json.dumps(entry['migrations'])}); read the upgrade notes up to {tag} and correct what changed")
    declarations(cat, up, pid, tag, d, migration_edge)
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
    # short values on one line, prose one item per line
    flow = bool(data) and len(data) <= 8 and all(isinstance(x, (int, float, bool)) or (isinstance(x, str) and " " not in x) for x in data)
    return dumper.represent_sequence("tag:yaml.org,2002:seq", data, flow_style=flow or not data)


_Dumper.add_representer(list, _represent_list)


def dump(data) -> str:
    # PyYAML breaks a line after the word that passes `width`, and insert_version indents by 4:
    # 130 stays below yamllint's 160.
    return yaml.dump(data, Dumper=_Dumper, sort_keys=False, width=130, allow_unicode=True)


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


def suite_document(sid: str, members: dict[str, str], images: list[dict], cat: Catalog, today: str) -> str:
    evidence = []
    build = (cat.entry("edge", members["edge"]) or {}).get("buildIdentity")
    identity = [f"CP and DP must run the identical build identity {build}."] if build else []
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
            "dependencies": {"images": images},
            "evidence": evidence,
            "upgradeFrom": [],
            "supportStatus": "supported",
            "endOfSupport": None,
            "notes": [f"Generated by scripts/suite-release.py on {today} from published upstream releases (ADR-0012)."] + identity,
        },
    }
    header = (
        f"# Suite release {sid}. Generated by scripts/suite-release.py from published upstream releases;\n"
        "# every pairing below is declared by the product at its release tag (evidence). The channel\n"
        "# stays candidate until `scripts/suite-release.py promote` makes it the current suite.\n"
        "# upgradeFrom stays empty until `allow-upgrade` records a rehearsed upgrade and recovery.\n"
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
        if e.get("buildIdentity"):
            facts[f"{pid}.buildIdentity"] = str(e["buildIdentity"])
        for chart in e.get("charts") or []:
            if chart.get("vendoredPath"):
                facts[f"{pid}.chart.{chart['name']}"] = str(chart["vendoredPath"])
    for image in cat.images(suite):
        facts[f"image.{image['id']}.reference"] = image["reference"]
    if "nexus.version" in facts:
        facts["nexus.localImageTag"] = f"{facts['nexus.version']}-{facts['nexus.commit7']}"
    return facts


def hash_moves(cat: Catalog, suite: dict) -> tuple[dict[str, str], dict[str, tuple[str, str]], dict[str, str]]:
    """Old -> current replacements for values unique enough to rewrite anywhere: image digests,
    third-party ones included (and the image tag written before them), release checksums and asset names. Vendored chart
    paths are not: the same path also names the chart inside a rendered tree, which never moves
    (`rendered/<stack>/<env>/kubernetes/helm/vendor/ferrum-gateway`). pin-sites.yaml lists the
    places that name the repository's copy."""
    digests: dict[str, str] = {}
    tags: dict[str, tuple[str, str]] = {}
    other: dict[str, str] = {}
    current = {i["id"]: image_ref_parts(i["reference"]) for i in cat.images(suite)}
    pinned = {digest for _, digest in current.values()}
    for image in [*cat.shared_images, *(i for s in cat.suites.values() for i in cat.images(s))]:
        tag, digest = image_ref_parts(image["reference"])
        if image["id"] in current and digest not in pinned:
            new_tag, new_digest = current[image["id"]]
            digests[digest.removeprefix("sha256:")] = new_digest.removeprefix("sha256:")
            tags[digest.removeprefix("sha256:")] = (tag, new_tag)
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


def differences(old, new, path: str = "") -> list[str]:
    """Paths at which two catalog entries differ (declaredIn is a note, not a fact)."""
    if isinstance(old, dict) and isinstance(new, dict):
        return [x for k in dict.fromkeys([*old, *new]) if k != "declaredIn" for x in differences(old.get(k), new.get(k), f"{path}.{k}".lstrip("."))]
    if isinstance(old, list) and isinstance(new, list) and len(old) == len(new):
        return [x for i, (a, b) in enumerate(zip(old, new)) for x in differences(a, b, f"{path}[{i}]")]
    return [] if str(old) == str(new) else [f"{path}: catalog has {old!r}, upstream gives {new!r}"]


def versioned_names(entry: dict) -> dict[str, str]:
    """The names in a catalog entry that say which release they belong to."""
    dist = entry.get("distribution") or {}
    named = {"tag": entry.get("tag"), "binaryReleaseUrl": entry.get("binaryReleaseUrl"), "releaseUrl": entry.get("releaseUrl"),
             "signature.certificateIdentity": (entry.get("signature") or {}).get("certificateIdentity")}
    named |= {f"images.{i.get('variant')}.tag": i.get("tag") for i in entry.get("images") or []}
    for key in ("binaries", "cliArchives"):
        named |= {f"{key}.{a.get('os')}-{a.get('arch')}": a.get("asset") for a in entry.get(key) or []}
    named |= {f"distribution.{k}": dist[k].get("asset") for k in ("wheel", "sdist") if isinstance(dist.get(k), dict)}
    return {k: str(v) for k, v in named.items() if v}


def misnamed(cat: Catalog, pid: str, entry: dict) -> list[str]:
    """Names in an entry already in the catalog that are not those of its own version. `derive`
    reads upstream under the names the entry gives, so an image tag left on the previous release
    would resolve and compare equal. The expected names come from the next older entry. An asset
    upstream renamed is accepted when its name carries this version."""
    version = str(entry["version"])
    older = [v for v in cat.versions(pid) if version_key(v["version"]) < version_key(version)]
    if not older:
        return []
    previous = max(older, key=lambda v: version_key(v["version"]))
    want = versioned_names(substitute(copy.deepcopy(previous), str(previous["version"]), version))
    have = versioned_names(entry)
    def wrong(k: str) -> bool:
        exact = k == "tag" or k.startswith("images.")
        return have[k] != want[k] and version in want[k] and (exact or version not in have[k])

    return [f"{k}: catalog has {have[k]!r}, {version} should have {want[k]!r}" for k in want if k in have and wrong(k)]


def add_version(root: Path, up: Upstream, pid: str, version: str, migration_edge: str | None = None) -> Derivation:
    cat = Catalog.load(root)
    if cat.entry(pid, version) is not None:
        raise Failure(f"catalog/products/{pid}.yaml already has {version}")
    d = derive(cat, up, pid, version, migration_edge)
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
        tag = (cat.entry(pid, str(pins[pid])) or {}).get("tag")
        print(f"  {pid:12} pinned {str(pins[pid]):22} latest {latest:22} {state}, pinned tag {tag}")
    if newer:
        print(f"\n{newer} product(s) have a newer release: see docs/guides/new-suite-release.md")
    return 1 if newer else 0


def repinned_images(up: Upstream, base: list[dict], wanted: list[str]) -> tuple[list[dict], list[str]]:
    """The base suite's third-party images with the `id=repository:tag` pins of --image resolved to
    their digests, and what a person has to check about each new pin."""
    images = copy.deepcopy(base)
    for image in images:  # true of the shared list only: nothing compares a new suite with the starter
        image["purpose"] = image["purpose"].removesuffix("; same pin as the Foundry starter")
    verify = []
    for item in wanted:
        iid, _, reference = item.partition("=")
        image = next((i for i in images if i["id"] == iid), None)
        name, _, given = reference.partition("@")
        tag = image_ref_parts(reference)[0]
        if image is None or not tag:
            raise Failure(f"--image {item!r}: expected id=repository:tag with an id of {', '.join(i['id'] for i in images)}")
        old = image["reference"]
        # values files, charts and scripts write the repository apart from the digest
        if name.removesuffix(f":{tag}") != old.partition("@")[0].removesuffix(f":{image_ref_parts(old)[0]}"):
            raise Failure(f"--image {item!r}: {iid} comes from {old.partition('@')[0]}; another repository is a change by hand")
        digest = up.image_digest(name)
        if given and given != digest:
            raise Failure(f"--image {item!r}: {name} resolves to {digest}")
        image["reference"] = f"{name}@{digest}"
        if image["reference"] != old:
            verify.append(f"image {iid}: {old} -> {image['reference']}: read the upstream release notes, and check that data written by the old version stays readable")
    return images, verify


def cmd_new(root: Path, up: Upstream, sid: str, latest: bool, sets: list[str], base_id: str | None, migration_edge: str | None = None, repins: list[str] | None = None) -> int:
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
    # Resolve everything in memory first: a refused run writes nothing. Every product whose version
    # differs from the base suite is derived, entries an earlier run or a person added included, so
    # the checklist is complete and an entry that no longer matches upstream is refused.
    images, verify = repinned_images(up, cat.images(base), repins or [])
    reviews: list[str] = []
    added: list[tuple[str, dict]] = []
    blocked: list[str] = []
    for pid in PRODUCT_ORDER:
        if pid not in wanted or wanted[pid] == members[pid]:
            continue
        existing = cat.entry(pid, wanted[pid])
        wrong = misnamed(cat, pid, existing) if existing else []
        if wrong:
            blocked += [f"{pid} {wanted[pid]}: catalog/products/{pid}.yaml names another release at {x}; correct or remove the entry" for x in wrong]
            members[pid] = wanted[pid]
            continue
        d = derive(cat, up, pid, wanted[pid], migration_edge)
        need = d.entry.get("contracts")
        if pid not in ("contracts", "edge") and need not in (None, "none", members.get("contracts")):
            # adding that contracts entry would not help: the suite pins one contracts release
            d.actions = [a for a in d.actions if not a.startswith(f"add {need} first")]
            blocked.append(f"{pid} {wanted[pid]}: uses {need}, the suite would pin {members.get('contracts')}; wait for the lagging product's release or pin matching versions with --set")
        blocked += [f"{pid} {wanted[pid]}: {a}" for a in d.actions]
        if existing is None:
            added.append((pid, d.entry))
            cat.products[pid]["spec"]["versions"].insert(0, d.entry)
        else:
            blocked += [f"{pid} {wanted[pid]}: catalog/products/{pid}.yaml differs from upstream at {x}; correct or remove the entry" for x in differences(existing, d.entry)]
        verify += [f"{pid}: {v}" for v in d.verify]
        old = cat.entry(pid, members[pid]) or {}
        reviews.append(f"{TOOL} review {pid} {old.get('tag')} {d.entry['tag']}")
        members[pid] = wanted[pid]
    if blocked:
        raise Failure("required first (nothing was written):\n  " + "\n  ".join(blocked))
    problems = []
    for pid, version in members.items():
        e = cat.entry(pid, version) or {}
        for dep, need in (e.get("requires") or {}).items():
            if dep in members and str(members[dep]) != str(need):
                problems.append(f"{pid} {version} requires {dep} {need}, the suite would pin {members[dep]}")
            if dep == "edgeImageDigest" and str(need) != str(cat.edge_default_digest(members["edge"])):
                problems.append(f"{pid} {version} declares Edge image {need}, the Edge {members['edge']} image is {cat.edge_default_digest(members['edge'])}")
        if e.get("contracts") not in (None, "none") and "contracts" in members and e["contracts"] != members["contracts"]:
            problems.append(f"{pid} {version} uses {e['contracts']}, the suite would pin {members['contracts']}")
    if problems:
        raise Failure("the products do not declare one compatible set:\n  " + "\n  ".join(problems) + "\nwait for the lagging product's release or pin its matching version with --set (nothing was written)")
    anvil = cat.entry("anvil", members.get("anvil", "")) or {}
    if anvil and "alloy" in members and "alloy" not in (anvil.get("requires") or {}):
        # nothing checks this pairing, whether or not the Anvil version changed
        verify.append(f"anvil {members['anvil']}: declares no Alloy pairing (its fixture PIN is provenance only): import a diagnostic report from Alloy {members['alloy']} into it before promoting")
    today = datetime.date.today().isoformat()
    path = root / "catalog" / "releases" / f"{sid}.yaml"
    for pid, entry in added:
        insert_version(root / "catalog" / "products" / f"{pid}.yaml", entry)
        print(f"added {pid} {entry['version']} to catalog/products/{pid}.yaml")
    path.write_text(suite_document(sid, members, images, cat, today), encoding="utf-8")
    print(f"wrote {path.relative_to(root)} (channel: candidate, upgradeFrom: [])")
    # the generated compatibility matrix lists candidates too; keep `make catalog` green
    regenerate_docs(root)
    print_checklist(verify, reviews, sid, str(base["metadata"]["id"]))
    return 0


def print_checklist(verify: list[str], reviews: list[str], sid: str, base_id: str) -> None:
    print("\nverify by hand:")
    for item in verify or ["(nothing beyond the list below)"]:
        print(f"  - {item}")
    print(
        "\nnext steps (docs/guides/new-suite-release.md):\n"
        "  1. make catalog-online       re-resolve every digest and checksum\n"
        "  2. re-verify citations, per changed product:\n"
        + "".join(f"       {r}\n" for r in reviews)
        + "  3. read each product's release notes and correct the carried fields above\n"
        f"  4. {TOOL} promote {sid}   then make check and the e2e suites\n"
        "  5. add a dated record under docs/qualification/ before claiming any status for the new suite\n"
        f"  6. no stack can upgrade in place yet: rehearse {base_id} to {sid} and its recovery, record both, then\n"
        f"       {TOOL} allow-upgrade {sid} {base_id} --evidence docs/qualification/<record>.md"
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
    unproven = upgrade_evidence.suite_problems(root, yaml.safe_load(text))
    if unproven:
        raise Failure(f"{path.relative_to(root)} advertises an upgrade without recorded evidence:\n  " + "\n  ".join(unproven))
    new, n = re.subn(r"(?m)^(  channel: )candidate$", r"\1stable", text)
    if n != 1:
        raise Failure(f"{path.relative_to(root)} is not a candidate (no 'channel: candidate' line)")
    verify = subprocess.run([sys.executable, str(root / "scripts" / "verify-catalog.py")], capture_output=True, text=True, check=False)
    if verify.returncode != 0:
        raise Failure(f"the catalog is not valid (nothing was written):\n{(verify.stdout + verify.stderr).strip()}")
    path.write_text(new, encoding="utf-8")
    print(f"{sid} is now stable")
    return cmd_sync(root, check=False)


def cmd_allow_upgrade(root: Path, sid: str, from_id: str, record: str) -> int:
    cat = Catalog.load(root)
    for s in (sid, from_id):
        if s not in cat.suites:
            raise Failure(f"no catalog/releases/{s}.yaml")
    if suite_key(from_id) >= suite_key(sid):
        raise Failure(f"{from_id} is not older than {sid}: a move to an older suite is a restore (ADR-0011)")
    why = upgrade_evidence.problem(root, record, from_id, sid)
    if why:
        raise Failure(f"no recorded evidence for {from_id} to {sid}: {why}")
    spec = cat.suites[sid]["spec"]
    listed = [str(s) for s in spec.get("upgradeFrom") or []]
    if from_id not in listed:
        listed.append(from_id)
    proven = {**{str(k): v for k, v in (spec.get("upgradeEvidence") or {}).items()}, from_id: record}
    path = root / "catalog" / "releases" / f"{sid}.yaml"
    text = re.sub(r"(?m)^  upgradeEvidence:.*\n(?:    .*\n)*", "", path.read_text(encoding="utf-8"))
    block = f"  upgradeFrom: {json.dumps(listed)}\n  upgradeEvidence:\n" + "".join(
        f"    {json.dumps(k)}: {json.dumps(v)}\n" for k, v in proven.items())
    text, n = re.subn(r"(?m)^  upgradeFrom:.*\n(?:  +- .*\n)*", lambda _: block, text)
    if n != 1:
        raise Failure(f"{path.relative_to(root)} has no single 'upgradeFrom:' line")
    path.write_text(text, encoding="utf-8")
    print(f"{sid} now upgrades in place from {', '.join(listed)} (evidence: {record})")
    regenerate_docs(root)
    return 0


def cmd_sync(root: Path, check: bool) -> int:
    findings = sync(root, check)
    suite = Catalog.load(root).current_suite()["metadata"]["id"]
    for f in findings:
        print(f"{f.path}:{f.line}: {f.found} -> {f.expected} ({f.why})")
    if check:
        if findings:
            print(f"suite-release: {len(findings)} pin(s) are not on the current suite {suite}; run {TOOL} sync")
            return 1
        print(f"suite-release: every pin outside catalog/ follows the current suite {suite}")
        return 0
    if findings:
        regenerate_docs(root)
    print(f"suite-release: {len(findings)} pin(s) moved to suite {suite}")
    if findings:
        print("regenerate derived files if their inputs moved: kubernetes/kustomize/regenerate-base.sh (Helm), "
              "cargo update -p ferrum-alloy in integrations/alloy/reference-service, integrations/alloy/edge/regenerate.sh (ferrum-alloy CLI), then make check")
    return 0


CITATION = re.compile(r"(ferrum-[a-z-]+)@(v?[\w.-]*\d)[ :]+((?:[\w.-]+/)*[\w.-]+\.[A-Za-z]+)")


def cmd_review(root: Path, up: Upstream, pid: str, base: str, head: str) -> int:
    cat = Catalog.load(root)
    if pid not in cat.products:
        raise Failure(f"unknown product {pid!r}")
    repo = cat.repo(pid)
    name = repo.split("/")[-1]
    old, new = up.tree(repo, base), up.tree(repo, head)
    changed_set = {path for path in {*old, *new} if old.get(path) != new.get(path)}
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
    print(f"{repo} {base}...{head}: {len(changed_set)} file(s) changed")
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
        p.add_argument("--migration-edge", metavar="VERSION")
    p = sub.add_parser("new")
    p.add_argument("suite")
    p.add_argument("--latest", action="store_true")
    p.add_argument("--set", action="append", default=[], metavar="PRODUCT=VERSION")
    p.add_argument("--image", action="append", default=[], metavar="ID=REPOSITORY:TAG")
    p.add_argument("--from", dest="base")
    p.add_argument("--migration-edge", metavar="VERSION")
    p = sub.add_parser("allow-upgrade")
    p.add_argument("suite")
    p.add_argument("from_suite")
    p.add_argument("--evidence", required=True, metavar="RECORD")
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
            print_derivation(args.product, derive(Catalog.load(root), up, args.product, args.version, args.migration_edge))
            return 0
        if args.command == "add-version":
            d = add_version(root, up, args.product, args.version, args.migration_edge)
            print_derivation(args.product, d)
            print(f"\nadded to catalog/products/{args.product}.yaml")
            return 0
        if args.command == "new":
            return cmd_new(root, up, args.suite, args.latest, args.set, args.base, args.migration_edge, args.image)
        if args.command == "allow-upgrade":
            return cmd_allow_upgrade(root, args.suite, args.from_suite, args.evidence)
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
