"""Tests for scripts/suite-release.py against a fake upstream (no network, no Docker).

A copy of the repository's tracked files, taken back to the first suite (2026.12.0), plays the part
of a maintainer's checkout: the scenario stays the same whatever suites the live catalog holds. The
fake upstream publishes a 1.1.0 generation of every product, and the tests walk the release flow:
derive, add-version, new, promote, allow-upgrade, sync and review. CurrentRepositoryTest checks the
live catalog.

Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import atexit
import contextlib
import functools
import hashlib
import importlib.util
import io
import json
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import yaml

shutil_which = shutil.which
REPO = Path(__file__).resolve().parents[2]
_spec = importlib.util.spec_from_file_location("suite_release", REPO / "scripts" / "suite-release.py")
sr = importlib.util.module_from_spec(_spec)
sys.modules["suite_release"] = sr
_spec.loader.exec_module(sr)


def h(*parts: str) -> str:
    return hashlib.sha256("/".join(parts).encode()).hexdigest()


def commit(repo: str, tag: str) -> str:
    return h("commit", repo, tag)[:40]


def git(cwd: Path, *args: str) -> str:
    """git in a throwaway repository, independent of the user's identity, signing and hooks."""
    config = ["-c", "user.name=fake", "-c", "user.email=fake@example.invalid", "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false", "-c", "core.hooksPath=/dev/null"]
    return subprocess.run(["git", "-C", str(cwd), *config, *args], capture_output=True, text=True, check=True).stdout.strip()


FIRST_SUITE = "2026.12.0"


def keep_versions(text: str, keep: set[str]) -> str:
    """A catalog product file with only the `keep` entries of spec.versions."""
    out, dropping = [], False
    for line in text.splitlines(keepends=True):
        m = re.match(r"    - version: (\S+)", line)
        if m:
            dropping = m.group(1).strip("'\"") not in keep
        elif re.match(r" {0,3}\S", line):
            dropping = False
        if not dropping:
            out.append(line)
    return "".join(out)


def rewind(root: Path) -> None:
    """Take a checkout back to the time FIRST_SUITE was the only suite: its pins (moved by the
    tool's own sync, while the catalog still knows the newer values), then the catalog, the
    vendored charts and the generated docs."""
    releases = root / "catalog/releases"
    first = releases / f"{FIRST_SUITE}.yaml"
    text = first.read_text(encoding="utf-8")  # it was the current suite, whatever its status is now
    for key, value in (("channel", "stable"), ("supportStatus", "supported")):
        text, n = re.subn(rf"(?m)^(  {key}: )[^\s#]+", rf"\g<1>{value}", text)
        assert n == 1, key
    first.write_text(text, encoding="utf-8")
    newer = [p for p in releases.glob("*.yaml") if p.stem != FIRST_SUITE]
    for path in newer:
        path.write_text(path.read_text(encoding="utf-8").replace("channel: stable", "channel: candidate"), encoding="utf-8")
    if newer:
        sr.sync(root, check=False)
    for path in newer:
        path.unlink()
    pins = yaml.safe_load((releases / f"{FIRST_SUITE}.yaml").read_text(encoding="utf-8"))["spec"]["products"]
    charts = set()
    for pid, version in pins.items():
        path = root / f"catalog/products/{pid}.yaml"
        path.write_text(keep_versions(path.read_text(encoding="utf-8"), {str(version)}), encoding="utf-8")
        for v in yaml.safe_load(path.read_text(encoding="utf-8"))["spec"]["versions"]:
            charts |= {c.get("vendoredPath") for c in v.get("charts") or []}
    for path in (root / "kubernetes/helm/vendor").iterdir():
        if path.is_dir() and str(path.relative_to(root)) not in charts:
            shutil.rmtree(path)
    sr.regenerate_docs(root)


@functools.cache
def first_suite_checkout() -> Path:
    """The tracked files on FIRST_SUITE, in a fresh git repository; tests work on copies of it."""
    tmp = tempfile.TemporaryDirectory()
    atexit.register(tmp.cleanup)
    root = Path(tmp.name) / "repo"
    files = subprocess.run(["git", "-C", str(REPO), "ls-files", "-z"], capture_output=True, check=True).stdout.decode().split("\0")
    for rel in filter(None, files):
        src = REPO / rel
        if src.is_file():
            dst = root / rel
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dst)
    subprocess.run(["git", "init", "-q", str(root)], check=True)
    subprocess.run(["git", "-C", str(root), "add", "-A"], check=True)
    rewind(root)
    subprocess.run(["git", "-C", str(root), "add", "-A"], check=True)
    return root


EDGE = "ferrum-edge/ferrum-edge"
CONFIGSYNC = "src/grpc/configsync_lifecycle.rs"
NODE_BASE = "node:24-bookworm-slim@sha256:" + "5" * 64
CHARTS = ("ferrum-gateway", "ferrum-mesh")


EDGE_TARGETS = [
    "ferrum-edge-linux-x86_64",
    "ferrum-edge-linux-aarch64",
    "ferrum-edge-macos-x86_64",
    "ferrum-edge-macos-aarch64",
    "ferrum-edge-windows-x86_64.exe",
]
ANVIL_TARGETS = ["x86_64-unknown-linux-gnu.tar.gz", "aarch64-apple-darwin.tar.gz", "x86_64-apple-darwin.tar.gz", "x86_64-pc-windows-msvc.zip"]
NEW_TAGS = {
    "ferrum-edge/ferrum-edge": "v1.1.0",
    "ferrum-edge/ferrum-contracts": "contracts-edge-1.1.0",
    "ferrum-edge/ferrum-foundry": "v1.1.0",
    "ferrum-edge/ferrum-nexus": "v1.1.0",
    "ferrum-edge/ferrum-edge-git-forge-ops": "v1.1.0",
    "ferrum-edge/ferrum-anvil": "anvil-v1.1.0",
    "ferrum-edge/ferrum-alloy": "v1.1.0",
    "ferrum-edge/ferrum-migration": "v1.0.2",
}


class FakeUpstream(sr.Upstream):
    """Publishes the 1.x releases in the catalog plus NEW_TAGS. Values are derived from names."""

    def __init__(self, catalog: sr.Catalog, workdir: Path | None = None) -> None:  # noqa: D107 - no network clients
        self.gh = self.docker = None
        self.catalog = catalog
        self.workdir = workdir
        self._edge: Path | None = None
        self.chart_changed = False
        self.mirror_mismatch = False
        self.drop_checksum = False
        self.changed: list[str] = []
        self.configsync = 12
        self.migration_readme = "Mappings were verified against Ferrum Edge `v1.1.0` at\n"
        self.known: dict[tuple[str, str], dict] = {}
        for pid in catalog.products:
            repo = catalog.repo(pid)
            for v in catalog.versions(pid):
                self.known[(repo, str(v["tag"]))] = {"commit": v["commit"], "tagObject": v.get("tagObject"), "date": f"{v['released']}T12:00:00Z"}
        for repo, tag in NEW_TAGS.items():
            self.known[(repo, tag)] = {"commit": commit(repo, tag), "tagObject": h("tag", repo, tag)[:40], "date": "2027-01-10T12:00:00Z"}
        self.edge_digest = "sha256:" + h("image", "ferrumedge/ferrum-edge:v1.1.0")
        self.declared_edge_digest = self.edge_digest  # what the other products say they were tested with
        self.resolved: dict[str, str] = {}

    def releases(self, repo):
        return [
            {"tag_name": tag, "published_at": info["date"], "draft": False, "prerelease": False}
            for (r, tag), info in self.known.items()
            if r == repo
        ] + [{"tag_name": "latest", "published_at": "2027-01-11T00:00:00Z", "draft": False, "prerelease": True}]

    def edge_checkout(self) -> Path:
        """A git repository standing in for ferrum-edge, built on first use: charts/ holds the
        vendored charts at v1.0.1, and v1.1.0 has the same tree or, with chart_changed, charts
        declaring appVersion 1.1.0. Chart files and trees come from it, so tree ids are real."""
        if self._edge is None:
            if self.workdir is None:
                raise AssertionError("this fake upstream has no directory for a ferrum-edge checkout")
            path = self.workdir / "ferrum-edge"
            for name in CHARTS:
                shutil.copytree(self.catalog.root / f"kubernetes/helm/vendor/{name}", path / "charts" / name, ignore=shutil.ignore_patterns("UPSTREAM.md"))
            git(path, "init", "-q")
            git(path, "add", "-A")
            git(path, "commit", "-q", "-m", "v1.0.1")
            git(path, "tag", "v1.0.1")
            if self.chart_changed:
                for name in CHARTS:
                    chart = path / "charts" / name / "Chart.yaml"
                    text = chart.read_text(encoding="utf-8")
                    assert text.count('appVersion: "1.0.1"') == 1, chart
                    chart.write_text(text.replace('appVersion: "1.0.1"', 'appVersion: "1.1.0"'), encoding="utf-8")
                git(path, "commit", "-q", "-am", "v1.1.0")
            else:
                git(path, "commit", "-q", "--allow-empty", "-m", "v1.1.0")
            git(path, "tag", "v1.1.0")
            self.known[(EDGE, "v1.1.0")]["commit"] = git(path, "rev-parse", "HEAD")
            self._edge = path
        return self._edge

    def edge_commit(self) -> str:
        return git(self.edge_checkout(), "rev-parse", "v1.1.0")

    def tag(self, repo, tag):
        if (repo, tag) == (EDGE, "v1.1.0"):
            self.edge_checkout()
        return self.known.get((repo, tag))

    def image_digest(self, reference):
        if self.mirror_mismatch and reference.startswith("ghcr.io/"):
            return "sha256:" + h("other", reference)
        name = reference.split("/", 1)[1] if reference.startswith(("docker.io/", "ghcr.io/")) else reference
        name = name.replace("ferrum-edge/", "ferrumedge/", 1)
        digest = "sha256:" + h("image", name)
        self.resolved[digest] = name
        return digest

    def image_platforms(self, reference):
        self.resolved[reference.split("@")[1]]  # read by the digest that was resolved, never by tag
        return ["linux/amd64", "linux/arm64"]

    def image_user(self, reference, platforms):
        assert platforms == ["linux/amd64", "linux/arm64"], platforms
        return "0" if self.resolved[reference.split("@")[1]].endswith("-ebpf-tools") else "65532:65532"

    def text(self, url):
        if "/v1.1.0/" in url and "ferrum-edge/ferrum-edge" in url:
            asset = url.rsplit("/", 1)[1].removesuffix(".sha256")
            if self.drop_checksum and asset == EDGE_TARGETS[0]:
                return None
            return f"{h('asset', asset, '1.1.0')}  {asset}\n"
        if url.endswith("/anvil-v1.1.0/SHA256SUMS"):
            return "".join(f"{h('asset', 'anvil', t)}  anvil-cli-1.1.0-{t}\n" for t in ANVIL_TARGETS)
        if url.endswith("/v1.0.2/SHA256SUMS") and "ferrum-migration" in url:
            return f"{h('wheel')}  ferrum_migration-1.0.2-py3-none-any.whl\n{h('sdist')}  ferrum_migration-1.0.2.tar.gz\n"
        return None

    def file(self, repo, ref, path):
        edge_new = f"ferrumedge/ferrum-edge@{self.declared_edge_digest}"
        if repo == EDGE and path.startswith("charts/") and (repo, ref) in self.known:
            try:
                return git(self.edge_checkout(), "show", f"{ref}:{path}")
            except subprocess.CalledProcessError:
                return None
        files = {
            (EDGE, CONFIGSYNC): f"/// Revision\npub const CONFIG_SYNC_PROTOCOL_REVISION: u32 = {self.configsync};\n",
            ("ferrum-edge/ferrum-nexus", "docker/Dockerfile"): f"FROM node:24@sha256:{'4' * 64} AS build\nRUN true\nFROM {NODE_BASE}\nUSER node\n",
            ("ferrum-edge/ferrum-migration", "README.md"): self.migration_readme,
            ("ferrum-edge/ferrum-foundry", "docs/compatibility.json"): json.dumps({"edge": {"image": edge_new, "release": {"version": "v1.1.0"}}}),
            ("ferrum-edge/ferrum-alloy", "docs/compatibility.json"): json.dumps({"edge": {"release": "v1.1.0", "image": edge_new}}),
            ("ferrum-edge/ferrum-alloy", "contracts/ferrum-contracts/PIN"): "tag contracts-edge-1.1.0\ncommit abc\nedge_version v1.1.0\n",
            ("ferrum-edge/ferrum-nexus", "release/compatibility.env"): f"# pinned\nFERRUM_EDGE_IMAGE=ferrumedge/ferrum-edge:v1.1.0@{self.edge_digest}\n",
            ("ferrum-edge/ferrum-nexus", "contracts/ferrum-contracts/PIN"): "tag contracts-edge-1.1.0\ncommit abc\n" + h("x") + "  fixtures/a.json\n",
            ("ferrum-edge/ferrum-edge-git-forge-ops", "contracts/ferrum-contracts/PIN"): "tag contracts-edge-1.1.0\ncommit abc\nedge_version v1.1.0\n",
            ("ferrum-edge/ferrum-anvil", "contracts/ferrum-contracts/PIN"): "tag contracts-edge-1.1.0\ncommit abc\n",
            # As at anvil-v1.1.0: the fixture's producer is the historical Alloy 1.0.0 (#35).
            ("ferrum-edge/ferrum-anvil", "crates/anvil-diagnostics/tests/fixtures/alloy/PIN"): f"commit {self.catalog.entry('alloy', '1.0.0')['commit']}\nrun 1\n",
        }
        if (repo, ref) not in self.known:
            return None
        return files.get((repo, path))

    def tree_sha(self, repo, ref, path):
        if repo != EDGE or (repo, ref) not in self.known:
            return None
        try:
            return git(self.edge_checkout(), "rev-parse", f"{ref}:{path}")
        except subprocess.CalledProcessError:
            return None

    def tree(self, repo, tag):
        """1000 files, of which `changed` differ between v1.0.1 and any other tag."""
        same = {f"src/file{i}.rs": "100644 a" for i in range(1000)}
        return {**same, **{path: "100644 " + ("b" if tag == "v1.0.1" else "c") for path in self.changed}}


def run(argv: list[str], root: Path, up) -> tuple[int, str]:
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        code = sr.main(argv, root=root, up=up)
    return code, out.getvalue() + err.getvalue()


class CheckoutCase(unittest.TestCase):
    """Each test gets a fresh git checkout of the tracked files."""

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name) / "repo"
        shutil.copytree(first_suite_checkout(), self.root, symlinks=True)
        self.up = FakeUpstream(sr.Catalog.load(self.root), Path(self.tmp.name))

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def read(self, rel: str) -> str:
        return (self.root / rel).read_text(encoding="utf-8")

    def tool(self, *argv: str) -> tuple[int, str]:
        return run(list(argv), self.root, self.up)

    def script(self, name: str, *args: str) -> subprocess.CompletedProcess:
        return subprocess.run([sys.executable, str(self.root / "scripts" / name), *args], capture_output=True, text=True, check=False)

    def adopt_everything(self) -> str:
        """new --latest with the pairing Migration states only in prose; returns the output."""
        code, out = self.tool("new", "2027.01.0", "--latest", "--migration-edge", "1.1.0")
        self.assertEqual(code, 0, out)
        return out

    def record(self, name: str = "2027-01-12-local-62.md", **facts: str) -> str:
        """A qualification record of the 2026.12.0 to 2027.01.0 rehearsal."""
        values = {"Commit": f"`{'a' * 40}`", "Target": "kubernetes (kind)", "Lock before": f"`sha256:{'1' * 64}`",
                  "Lock after": f"`sha256:{'2' * 64}`", "Upgrade": "pass", "Recovery": "pass", **facts}
        lines = "".join(f"- {k}: {v}\n" for k, v in values.items() if v)
        rel = f"docs/qualification/{name}"
        (self.root / rel).write_text(f"# Record\n\n## Suite upgrade 2026.12.0 to 2027.01.0\n\n{lines}\n## Other\n\ntext\n", encoding="utf-8")
        return rel


class ReleaseFlowTest(CheckoutCase):
    def test_status_lists_newer_releases(self):
        code, out = self.tool("status")
        self.assertEqual(code, 1, out)
        self.assertRegex(out, r"edge\s+pinned 1\.0\.1\s+latest 1\.1\.0\s+NEWER RELEASE")
        self.assertRegex(out, r"contracts\s+pinned contracts-edge-1\.0\.1\s+latest contracts-edge-1\.1\.0")
        self.assertNotIn("latest latest", out)  # prereleases are ignored
        self.assertRegex(out, r"migration .*, pinned tag v1\.0\.1\n")  # what a checkout needs
        self.assertRegex(out, r"anvil .*, pinned tag anvil-v1\.0\.0\n")

    def test_the_first_suite_can_be_restored_after_its_support_ended(self):
        self.adopt_everything()
        self.assertEqual(self.tool("promote", "2027.01.0")[0], 0)
        path = self.root / "catalog/releases/2026.12.0.yaml"
        path.write_text(path.read_text(encoding="utf-8").replace("supportStatus: supported", "supportStatus: unsupported"), encoding="utf-8")
        rewind(self.root)
        cat = sr.Catalog.load(self.root)
        self.assertEqual(list(cat.suites), [FIRST_SUITE])
        self.assertEqual(cat.current_suite()["metadata"]["id"], FIRST_SUITE)
        self.assertEqual(self.tool("sync", "--check")[0], 0)

    def test_an_image_user_needs_the_configuration_of_every_platform(self):
        def user(raw: dict, platforms: list[str]) -> str:
            up = sr.Upstream.__new__(sr.Upstream)
            up._imagetools = lambda args: json.dumps(raw)
            return up.image_user("repo@sha256:x", platforms)

        amd, arm = {"config": {"User": "65532"}}, {"config": {"User": "0"}}
        both = ["linux/amd64", "linux/arm64/v8"]
        self.assertEqual(user({"linux/amd64": amd, "linux/arm64": amd, "unknown/unknown": {}}, both), "65532")
        self.assertEqual(user({**amd, "os": "linux", "architecture": "amd64"}, both[:1]), "65532")
        for raw, why in (
            ({"linux/amd64": amd}, "no configuration for linux/arm64/v8"),
            ({"linux/amd64": amd, "linux/arm64": None}, "no configuration for linux/arm64/v8"),
            ({**amd, "os": "linux", "architecture": "amd64"}, "no configuration for linux/arm64/v8"),
            ({"linux/amd64": amd, "linux/arm64": arm}, "platforms run as different users"),
        ):
            with self.assertRaisesRegex(sr.Failure, why):
                user(raw, both)

    def test_new_refuses_products_tested_with_another_edge_image(self):
        before = {p: p.read_bytes() for p in (self.root / "catalog").rglob("*.yaml")}
        self.up.declared_edge_digest = "sha256:" + "7" * 64
        code, out = self.tool("new", "2027.01.0", "--latest", "--migration-edge", "1.1.0")
        self.assertEqual(code, 2, out)
        self.assertIn(f"foundry 1.1.0 declares Edge image sha256:{'7' * 64}, the Edge 1.1.0 image is {self.up.edge_digest}", out)
        self.assertEqual({p: p.read_bytes() for p in (self.root / "catalog").rglob("*.yaml")}, before)

    def test_new_refuses_an_entry_that_still_names_the_previous_release(self):
        for pid, version in (("contracts", "contracts-edge-1.1.0"), ("edge", "1.1.0"), ("foundry", "1.1.0")):
            self.assertEqual(self.tool("add-version", pid, version)[0], 0)
        path = self.root / "catalog/products/foundry.yaml"
        clean = path.read_text(encoding="utf-8")
        new, old = (sr.Catalog.load(self.root).entry("foundry", v)["images"][0] for v in ("1.1.0", "1.0.0"))
        # the old tag with the digest upstream gives for it: consistent, but the old image
        stale = "sha256:" + h("image", "ferrumedge/ferrum-foundry:v1.0.0")
        path.write_text(clean.replace(f"tag: {new['tag']}\n          digest: {new['digest']}", f"tag: {old['tag']}\n          digest: {stale}", 1), encoding="utf-8")
        self.assertNotEqual(path.read_text(encoding="utf-8"), clean)
        code, out = self.tool("new", "2027.01.0", "--latest", "--migration-edge", "1.1.0")
        self.assertEqual(code, 2, out)
        self.assertIn("images.default.tag: catalog has 'v1.0.0', 1.1.0 should have 'v1.1.0'", out)
        path.write_text(clean, encoding="utf-8")
        self.adopt_everything()

    def test_the_retry_check_of_the_migration_test_reads_the_whole_warning(self):
        """tests/integration/migration/run.sh, case H, for suites after GitForgeOps 1.0.1."""
        script = self.read("tests/integration/migration/run.sh")
        functions = "\n".join(re.findall(r"(?m)^(?:lacks|warns_of_retry|lacks_retry_warning)\(\) .*$", script))
        # what onboard.sh wrote for the first suite; a suite with a later GitForgeOps removes it there
        section = (
            "  v1.0.1, documented for gateway backup files) imports the bundled ferrum-migration examples, but\n"
            "  `gitforgeops validate` accepts the result only for the NGINX and Traefik examples: the Envoy, Istio and Kong\n"
            "  examples carry a retry policy, and GitForgeOps v1.0.1 rejects every imported proxy with `retry`\n"
            "  (`retry.backoff: invalid type: map`, GitForgeOps issue #800, fixed after v1.0.1;\n"
        )
        note = (
            "- **This conversion has proxies with a retry policy** (kong-orders-api), so GitForgeOps v1.0.1 `validate`\n"
            "  will reject the imported tree. Do not drop or edit the retry policy to get a passing validation (that\n"
        )
        plan = Path(self.tmp.name) / "plan.md"

        def accepted(text: str | None) -> bool:
            plan.unlink(missing_ok=True)
            if text is not None:
                plan.write_text(text, encoding="utf-8")
            return subprocess.run(["bash", "-c", f'{functions}\nlacks_retry_warning "$0"', str(plan)], capture_output=True, check=False).returncode == 0

        for text in (section, note, None, ""):
            self.assertFalse(accepted(text), text)
        self.assertTrue(accepted("GitForgeOps v1.1.0 accepts retry policies.\nGitForgeOps v1.0.1 rejected them.\n"))

    def test_derive_resolves_every_pinned_value_from_upstream(self):
        cat = sr.Catalog.load(self.root)
        d = sr.derive(cat, self.up, "edge", "1.1.0")
        e = d.entry
        self.assertEqual(e["tag"], "v1.1.0")
        self.assertEqual(e["commit"], self.up.edge_commit())
        self.assertEqual(e["released"], "2027-01-10")
        self.assertEqual(e["images"][0]["digest"], self.up.edge_digest)
        self.assertEqual(e["images"][1]["tag"], "v1.1.0-ebpf")
        self.assertEqual(e["binaries"][0]["sha256"], h("asset", EDGE_TARGETS[0], "1.1.0"))
        self.assertIn("refs/tags/v1.1.0", e["signature"]["certificateIdentity"])
        # read from upstream, not carried from 1.0.1's r10
        self.assertEqual(e["buildIdentity"], "1.1.0+configsync.r12")
        self.assertEqual(e["images"][0]["user"], "65532:65532")
        self.assertTrue(any("images.default.user = 65532:65532 (was 65532 at v1.0.1)" in v for v in d.verify), d.verify)
        self.assertTrue(any("buildIdentity" in v for v in d.verify))
        # the gateway chart's tree did not change upstream: the vendored copy is that tree
        self.assertEqual(e["charts"][0]["vendoredPath"], "kubernetes/helm/vendor/ferrum-gateway")
        self.assertEqual(e["charts"][0]["appVersion"], "1.0.1")
        self.assertTrue(any("unchanged upstream, keeps kubernetes/helm/vendor/ferrum-gateway" in r for r in d.resolved), d.resolved)
        # contracts-edge-1.1.0 is not in the catalog yet: add it first
        self.assertTrue(any("add-version contracts contracts-edge-1.1.0" in a for a in d.actions))

    def test_derive_fails_closed(self):
        cat = sr.Catalog.load(self.root)
        self.up.mirror_mismatch = True
        with self.assertRaisesRegex(sr.Failure, "mirrors disagree"):
            sr.derive(cat, self.up, "gitforgeops", "1.1.0")
        self.up.mirror_mismatch = False
        self.up.drop_checksum = True
        with self.assertRaisesRegex(sr.Failure, "no checksum for ferrum-edge-linux-x86_64"):
            sr.derive(cat, self.up, "edge", "1.1.0")
        with self.assertRaisesRegex(sr.Failure, "has no tag v9.9.9"):
            sr.derive(cat, self.up, "edge", "9.9.9")

    def test_a_changed_chart_must_be_vendored_before_the_version_is_added(self):
        self.tool("add-version", "contracts", "contracts-edge-1.1.0")
        self.up.chart_changed = True
        code, out = self.tool("add-version", "edge", "1.1.0")
        self.assertEqual(code, 2, out)
        self.assertIn("--dest kubernetes/helm/vendor/ferrum-gateway-v1.1.0", out)
        self.assertNotIn("1.1.0", yaml.safe_load(self.read("catalog/products/edge.yaml"))["spec"]["versions"][0]["version"])

    def vendor_new_charts(self) -> None:
        """Runs the scripts/vendor-upstream-charts.sh commands add-version prints, against the
        fake ferrum-edge checkout."""
        for chart in CHARTS:
            result = subprocess.run(
                [str(self.root / "scripts/vendor-upstream-charts.sh"), "--source", str(self.up.edge_checkout()), "--tag", "v1.1.0",
                 "--commit", self.up.edge_commit(), "--chart", chart, "--dest", f"kubernetes/helm/vendor/{chart}-v1.1.0"],
                capture_output=True, text=True, check=False,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
        subprocess.run(["git", "-C", str(self.root), "add", "-A"], check=True)

    def test_a_changed_chart_is_vendored_beside_the_old_one_and_sync_moves_its_path(self):
        self.up.chart_changed = True
        gitops = {rel: self.read(rel) for rel in ("gitops/argocd/application-ferrum-edge.yaml", "gitops/flux/helmreleases.yaml")}
        self.tool("add-version", "contracts", "contracts-edge-1.1.0")
        code, out = self.tool("add-version", "edge", "1.1.0")
        self.assertEqual(code, 2, out)
        self.assertIn("--commit " + self.up.edge_commit(), out)
        # `new` says the same, and writes nothing until the charts are there
        before = self.read("catalog/products/alloy.yaml")
        code, out = self.tool("new", "2027.01.0", "--latest", "--migration-edge", "1.1.0")
        self.assertEqual(code, 2, out)
        self.assertIn("--dest kubernetes/helm/vendor/ferrum-mesh-v1.1.0", out)
        self.assertEqual(self.read("catalog/products/alloy.yaml"), before)
        self.vendor_new_charts()
        self.adopt_everything()
        versions = yaml.safe_load(self.read("catalog/products/edge.yaml"))["spec"]["versions"]
        self.assertEqual(versions[0]["charts"][0]["vendoredPath"], "kubernetes/helm/vendor/ferrum-gateway-v1.1.0")
        self.assertEqual(versions[1]["charts"][0]["vendoredPath"], "kubernetes/helm/vendor/ferrum-gateway")

        self.assertEqual(self.tool("promote", "2027.01.0")[0], 0)
        self.assertIn('GATEWAY_CHART="$ROOT/kubernetes/helm/vendor/ferrum-gateway-v1.1.0"', self.read("tests/e2e/kubernetes/run.sh"))
        self.assertIn('GATEWAY="$ROOT/kubernetes/helm/vendor/ferrum-gateway-v1.1.0"', self.read("tests/e2e/kubernetes/static.sh"))
        self.assertIn('CHART="$ROOT/kubernetes/helm/vendor/ferrum-gateway-v1.1.0"', self.read("kubernetes/kustomize/regenerate-base.sh"))
        self.assertIn("(kubernetes/helm/vendor/ferrum-mesh-v1.1.0,", self.read("kubernetes/manifests/gateway-api/ferrum-gatewayclass-example.yaml"))
        self.assertIn("`kubernetes/helm/vendor/ferrum-gateway-v1.1.0`", self.read("docs/providers/gcp.md"))
        # paths inside a rendered tree are where render writes the chart: they never move
        for rel, text in gitops.items():
            self.assertEqual(self.read(rel), text, rel)
        self.assertEqual(self.tool("sync", "--check")[0], 0)
        # the older suite keeps its chart
        self.assertTrue((self.root / "kubernetes/helm/vendor/ferrum-gateway/Chart.yaml").is_file())
        for script in ("verify-catalog.py",):
            result = self.script(script)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        vendored = subprocess.run([str(self.root / "scripts/verify-vendored-charts.sh")], capture_output=True, text=True, check=False)
        self.assertEqual(vendored.returncode, 0, vendored.stderr)
        self.assertIn("all 4 vendored chart(s) verified", vendored.stderr)

    def test_a_copy_of_another_release_is_not_the_changed_chart(self):
        """The new directory must hold the upstream tree at the new tag, not any valid copy."""
        self.up.chart_changed = True
        self.tool("add-version", "contracts", "contracts-edge-1.1.0")
        shutil.copytree(self.root / "kubernetes/helm/vendor/ferrum-gateway", self.root / "kubernetes/helm/vendor/ferrum-gateway-v1.1.0")
        code, out = self.tool("add-version", "edge", "1.1.0")
        self.assertEqual(code, 2, out)
        self.assertIn("kubernetes/helm/vendor/ferrum-gateway-v1.1.0 is not the upstream tree of charts/ferrum-gateway at v1.1.0", out)
        # the right bytes with another release's record are refused too
        shutil.rmtree(self.root / "kubernetes/helm/vendor/ferrum-gateway-v1.1.0")
        self.vendor_new_charts()
        record = self.root / "kubernetes/helm/vendor/ferrum-gateway-v1.1.0/UPSTREAM.md"
        record.write_text(record.read_text(encoding="utf-8").replace(self.up.edge_commit(), commit(EDGE, "v1.1.0")), encoding="utf-8")
        code, out = self.tool("add-version", "edge", "1.1.0")
        self.assertEqual(code, 2, out)
        self.assertIn(f"expected v1.1.0 {self.up.edge_commit()}: vendor it again", out)

    def test_verify_catalog_ties_charts_and_upgrade_paths_to_the_catalog(self):
        record = self.root / "kubernetes/helm/vendor/ferrum-gateway/UPSTREAM.md"
        good = "a2974b9f1594de32fec3722612f899946486a8ab"
        record.write_text(record.read_text(encoding="utf-8").replace(good, "0" * 40), encoding="utf-8")
        edge = self.root / "catalog/products/edge.yaml"
        text = edge.read_text(encoding="utf-8")
        edge.write_text(text.replace("vendoredPath: kubernetes/helm/vendor/ferrum-mesh", "vendoredPath: kubernetes/helm/vendor/ferrum-mesh-copy"), encoding="utf-8")
        shutil.copytree(self.root / "kubernetes/helm/vendor/ferrum-gateway", self.root / "kubernetes/helm/vendor/ferrum-mesh-copy")
        suite = self.root / "catalog/releases/2026.12.0.yaml"
        suite.write_text(suite.read_text(encoding="utf-8").replace("upgradeFrom: []", 'upgradeFrom: ["2026.12.0"]'), encoding="utf-8")
        result = self.script("verify-catalog.py")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn(f"was copied from commit {'0' * 40}, the catalog has {good} for v1.0.1", result.stdout)
        self.assertIn("ferrum-mesh: kubernetes/helm/vendor/ferrum-mesh-copy was copied from charts/ferrum-gateway", result.stdout)
        self.assertIn("ferrum-mesh-copy/Chart.yaml is ferrum-gateway 0.1.0 (app 1.0.1), the catalog has ferrum-mesh", result.stdout)
        self.assertIn("upgradeFrom 2026.12.0 is not a suite older than 2026.12.0", result.stdout)

    def test_new_promote_sync_moves_every_pin_and_nothing_historical(self):
        before = {rel: self.read(rel) for rel in ("tests/e2e/kubernetes/RESULTS.md", "docs/STATUS.md", "CHANGELOG.md", "cli/tests/fixtures/local-compose/ferrum-stack.yaml")}
        self.adopt_everything()
        suite = yaml.safe_load(self.read("catalog/releases/2027.01.0.yaml"))
        self.assertEqual(suite["metadata"]["channel"], "candidate")
        for path in (self.root / "catalog").rglob("*.yaml"):  # .yamllint.yaml: line-length
            self.assertLessEqual(max(map(len, path.read_text(encoding="utf-8").splitlines())), 160, path)
        # no upgrade path is advertised until one was rehearsed
        self.assertEqual(suite["spec"]["upgradeFrom"], [])
        self.assertTrue(any("1.1.0+configsync.r12" in n for n in suite["spec"]["notes"]), suite["spec"]["notes"])
        self.assertEqual(suite["spec"]["products"]["edge"], "1.1.0")
        self.assertEqual(suite["spec"]["products"]["contracts"], "contracts-edge-1.1.0")
        foundry = next(x for x in suite["spec"]["evidence"] if x["product"] == "foundry")
        self.assertEqual(foundry["declares"]["edgeImageDigest"], self.up.edge_digest)
        self.assertEqual(foundry["source"], "ferrum-foundry@v1.1.0 docs/compatibility.json")
        # a candidate is not current yet: pins stay where they are
        self.assertEqual(self.tool("sync", "--check")[0], 0)
        self.assertIn('suite: "2026.12.0"', self.read("examples/local-compose/ferrum-stack.yaml"))
        verify = self.script("verify-catalog.py")
        self.assertEqual(verify.returncode, 0, verify.stdout + verify.stderr)
        # the candidate alone keeps the generated docs current (CI runs gen-docs.py --check)
        gen = self.script("gen-docs.py", "--check")
        self.assertEqual(gen.returncode, 0, gen.stdout + gen.stderr)
        self.assertIn("2027.01.0", self.read("docs/matrices/compatibility.md"))
        self.assertIn('suite: "2026.12.0"', self.read("examples/local-compose/ferrum-stack.yaml"))

        code, out = self.tool("promote", "2027.01.0")
        self.assertEqual(code, 0, out)
        self.assertEqual(self.tool("sync", "--check")[0], 0)
        gen = self.script("gen-docs.py", "--check")
        self.assertEqual(gen.returncode, 0, gen.stderr)
        new_edge = self.up.edge_digest
        self.assertIn('suite: "2027.01.0"', self.read("examples/local-compose/ferrum-stack.yaml"))
        self.assertIn(f'tag: "v1.1.0@{new_edge}"', self.read("kubernetes/helm/values-profiles/gateway/ferrum-edge.yaml"))
        self.assertIn(f"ferrum-edge:v1.1.0@{new_edge}", self.read("kubernetes/kustomize/base/ferrum-gateway.yaml"))
        defaults = self.read("ansible/roles/ferrum_edge/defaults/main.yml")
        self.assertIn('ferrum_edge_version: "1.1.0"', defaults)
        self.assertIn(h("asset", "ferrum-edge-linux-x86_64", "1.1.0"), defaults)
        self.assertIn("(catalog/products/edge.yaml, v1.1.0)", defaults)
        self.assertIn('load_pinned "ferrumedge/ferrum-edge:v1.1.0"', self.read("tests/e2e/cli/kind.sh"))
        self.assertIn("ferrum-bastion/nexus:1.1.0-" + commit("ferrum-edge/ferrum-nexus", "v1.1.0")[:7], self.read("tests/e2e/kubernetes/run.sh"))
        self.assertIn('GFO_TAG="v1.1.0"', self.read("gitops/gitforgeops/bootstrap.sh"))
        self.assertIn('tag = "v1.1.0"', self.read("integrations/alloy/reference-service/Cargo.toml"))
        self.assertIn("anvil-cli-1.1.0-x86_64-unknown-linux-gnu.tar.gz", self.read("integrations/anvil/INSTALL.md"))
        self.assertIn("releases/download/anvil-v1.1.0/", self.read("integrations/anvil/INSTALL.md"))
        self.assertIn("(1.1.0+configsync.r12)", self.read("profiles/distributed/profile.yaml"))
        self.assertIn("(1.1.0+configsync.r12)", self.read("docs/profiles.md"))
        self.assertIn('GFO_TAG="v1.1.0"', self.read("gitops/gitforgeops/tests/run.sh"))
        self.assertIn('MIGRATION_VERSION="1.0.2"', self.read("integrations/migration/onboard.sh"))
        self.assertIn("The current suite is [`2027.01.0`]", self.read("README.md"))
        self.assertIn("Current suite: `2027.01.0`", self.read("docs/matrices/compatibility.md"))
        # records of what was tested, and fixtures pinned to a named suite, are untouched
        for rel, text in before.items():
            self.assertEqual(self.read(rel), text, rel)
        self.assertNotIn("c86003cf", self.read("kubernetes/helm/values-profiles/local/ferrum-edge.yaml"))

    def test_new_candidate_keeps_generated_docs_current(self):
        code, out = self.tool("new", "2026.12.4", "--from", "2026.12.0")
        self.assertEqual(code, 0, out)
        gen = self.script("gen-docs.py", "--check")
        self.assertEqual(gen.returncode, 0, gen.stdout + gen.stderr)
        matrix = self.read("docs/matrices/compatibility.md")
        self.assertIn("2026.12.4", matrix)
        self.assertIn("Current suite: `2026.12.0`", matrix)
        self.assertEqual(self.tool("sync", "--check")[0], 0)

    def test_a_repinned_third_party_image_is_a_new_suite(self):
        """Older suites keep what they locked: neither their files nor the shared list change."""
        kept = ["catalog/dependencies.yaml", "catalog/releases/2026.12.0.yaml", "kubernetes/helm/charts/bastion-postgres/values.yaml",
                "containers/compose/README.md"]  # rendered into every compose stack, whatever its suite
        before = {rel: self.read(rel) for rel in kept}
        old = {i["id"]: i["reference"] for i in yaml.safe_load(before["catalog/dependencies.yaml"])["spec"]["images"]}
        name = "docker.io/library/postgres:16.99-alpine"
        repin = f"{name}@{self.up.image_digest(name)}"
        code, out = self.tool("new", "2026.12.4", "--from", "2026.12.0", "--image", f"postgres={name}")
        self.assertEqual(code, 0, out)
        self.assertIn(f"image postgres: {old['postgres']} -> {repin}", out)
        images = yaml.safe_load(self.read("catalog/releases/2026.12.4.yaml"))["spec"]["dependencies"]["images"]
        self.assertEqual({i["id"]: i["reference"] for i in images}, {**old, "postgres": repin})
        self.assertNotIn("Foundry starter", self.read("catalog/releases/2026.12.4.yaml"))
        self.assertLessEqual(max(map(len, self.read("catalog/releases/2026.12.4.yaml").splitlines())), 160)
        verify = self.script("verify-catalog.py")
        self.assertEqual(verify.returncode, 0, verify.stdout + verify.stderr)
        self.assertEqual(self.tool("sync", "--check")[0], 0)  # a candidate moves nothing
        self.assertIn(old["postgres"], self.read("containers/compose/compose.yaml"))

        code, out = self.tool("promote", "2026.12.4")
        self.assertEqual(code, 0, out)
        self.assertEqual(self.tool("sync", "--check")[0], 0)
        compose = self.read("containers/compose/compose.yaml")
        self.assertEqual((compose.count(repin), compose.count(old["postgres"])), (3, 0))
        self.assertIn(old["nginx"], self.read("containers/compose/compose.production.yaml"))
        digest = repin.split("@")[1]
        self.assertIn(f'digest: "{digest}"', self.read("kubernetes/helm/values-profiles/api-management/ferrum-postgres.yaml"))
        self.assertIn(f"POSTGRES_DIGEST={digest}", self.read("tests/e2e/kubernetes/run.sh"))
        for rel, text in before.items():
            self.assertEqual(self.read(rel), text, rel)

        def pinned(*suite: str) -> str:
            result = subprocess.run(["bash", "-euc", '. "$0/tests/lib/suite-pins.sh"; suite_third_party_image "$0" postgres "$@"', str(self.root), *suite],
                                    capture_output=True, text=True, check=True)
            return result.stdout.strip()

        self.assertEqual((pinned(), pinned("2026.12.0")), (repin, old["postgres"]))
        # the next suite starts from the pins of the one before it
        self.assertEqual(self.tool("new", "2026.12.5")[0], 0)
        self.assertEqual(yaml.safe_load(self.read("catalog/releases/2026.12.5.yaml"))["spec"]["dependencies"]["images"], images)

    def test_new_refuses_an_image_it_cannot_pin(self):
        for item, why in (
            ("redis=docker.io/library/redis:8", "with an id of postgres, oauth2-proxy, nginx"),
            ("postgres=docker.io/library/postgres", "expected id=repository:tag"),
            ("postgres=ghcr.io/other/postgres:16.99-alpine", "another repository is a change by hand"),
            (f"postgres=docker.io/library/postgres:16.99-alpine@sha256:{'0' * 64}", "resolves to sha256:"),
        ):
            code, out = self.tool("new", "2026.12.4", "--from", "2026.12.0", "--image", item)
            self.assertEqual(code, 2, out)
            self.assertIn(why, out)
        self.assertFalse((self.root / "catalog/releases/2026.12.4.yaml").exists())

    def test_verify_catalog_wants_every_new_suite_to_pin_its_images(self):
        self.assertEqual(self.tool("new", "2026.12.4", "--from", "2026.12.0")[0], 0)
        new, first = (self.root / f"catalog/releases/{s}.yaml" for s in ("2026.12.4", "2026.12.0"))
        doc = yaml.safe_load(new.read_text(encoding="utf-8"))
        images = doc["spec"].pop("dependencies")
        new.write_text(yaml.safe_dump(doc, sort_keys=False), encoding="utf-8")
        before = {p: p.read_bytes() for p in self.root.rglob("*") if p.is_file() and ".git" not in p.parts and p.suffix != ".pyc"}
        code, out = self.tool("promote", "2026.12.4")
        self.assertEqual(code, 2, out)
        self.assertIn("catalog/releases/2026.12.4.yaml: spec.dependencies.images pins no nginx, oauth2-proxy, postgres", out)
        self.assertEqual({p: p.read_bytes() for p in before}, before)
        code, out = self.tool("new", "2026.12.5", "--from", "2026.12.4")
        self.assertEqual(code, 2, out)
        self.assertIn("2026.12.4.yaml pins no third-party images", out)
        shell = subprocess.run(["bash", "-euc", '. "$0/tests/lib/suite-pins.sh"; suite_third_party_image "$0" postgres 2026.12.4', str(self.root)],
                               capture_output=True, text=True, check=False)
        self.assertIn("suite 2026.12.4 pins no image postgres", shell.stderr)
        first.write_text(first.read_text(encoding="utf-8") + "  dependencies: {images: []}\n", encoding="utf-8")
        out = self.script("verify-catalog.py").stdout
        self.assertIn("catalog/releases/2026.12.4.yaml: spec.dependencies.images pins no nginx, oauth2-proxy, postgres", out)
        self.assertIn("catalog/releases/2026.12.0.yaml: this suite uses the images of catalog/dependencies.yaml", out)
        images["images"][0]["reference"] = "docker.io/library/postgres:16"
        new.write_text(yaml.safe_dump({**doc, "spec": {**doc["spec"], "dependencies": images}}), encoding="utf-8")
        self.assertIn("2026.12.4.yaml: image postgres must be pinned", self.script("verify-catalog.py").stdout)

    def test_only_the_current_suite_and_candidates_follow_a_moving_tag(self):
        """An older suite keeps its digest after upstream rebuilt the tag, so `make catalog-online`
        asks only whether that digest still exists."""
        spec = importlib.util.spec_from_file_location("verify_catalog", self.root / "scripts/verify-catalog.py")
        verify = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(verify)

        def followed() -> dict[str, bool]:
            report = verify.Report()
            refs = verify.check_dependencies(verify.check_releases(verify.load_products(report), report), report)
            self.assertEqual(report.errors, [])
            return {ref.partition("@")[0].rpartition("/")[2]: follows for ref, follows in refs.items()}

        others = {"oauth2-proxy:v7.15.6": True, "nginx:1.31.11-alpine": True}
        self.assertEqual(followed(), {"postgres:16.16-alpine": True, **others})
        self.tool("new", "2026.12.4", "--from", "2026.12.0", "--image", "postgres=docker.io/library/postgres:16.99-alpine")
        self.assertEqual(followed(), {"postgres:16.16-alpine": True, "postgres:16.99-alpine": True, **others})
        self.tool("promote", "2026.12.4")
        refs = followed()
        self.assertEqual(refs, {"postgres:16.16-alpine": False, "postgres:16.99-alpine": True, **others})

        # upstream rebuilt the current suite's tag: that fails until a candidate pins the new digest,
        # and then the tag must give the candidate's digest and the old one must still exist
        def by_reference() -> dict[str, bool]:
            report = verify.Report()
            refs = verify.check_dependencies(verify.check_releases(verify.load_products(report), report), report)
            return {ref: follows for ref, follows in refs.items() if "postgres:16.99" in ref}

        name = "docker.io/library/postgres:16.99-alpine"
        pinned = f"{name}@{self.up.image_digest(name)}"
        self.up.image_digest = lambda reference: f"sha256:{'2' * 64}"
        self.assertEqual(self.tool("new", "2026.12.5")[0], 0)
        self.assertEqual(by_reference(), {pinned: True})  # a candidate with the old digest covers nothing
        (self.root / "catalog/releases/2026.12.5.yaml").unlink()
        self.assertEqual(self.tool("new", "2026.12.5", "--image", f"postgres={name}")[0], 0)
        self.assertEqual(by_reference(), {pinned: False, f"{name}@sha256:{'2' * 64}": True})

        asked = []
        report = verify.Report()
        verify.registry_digest = lambda ref: asked.append(ref) or ref.partition("@")[2] or "sha256:moved"
        verify.shutil.which = lambda _: "docker"
        self.addCleanup(setattr, verify.shutil, "which", shutil_which)
        old = f"docker.io/library/postgres:16.16-alpine@sha256:{'1' * 64}"
        verify.online({}, {old: False, old.replace("16.16", "16.99"): True}, report)
        self.assertEqual(asked, [old, "docker.io/library/postgres:16.99-alpine"])
        self.assertEqual(len(report.errors), 1)
        self.assertIn("a new pin is a new suite", report.errors[0])

    def test_new_fails_when_the_docs_generator_fails(self):
        (self.root / "scripts/gen-docs.py").write_text("import sys\nsys.exit('generator broke')\n", encoding="utf-8")
        code, out = self.tool("new", "2026.12.4", "--from", "2026.12.0")
        self.assertNotEqual(code, 0, out)
        self.assertIn("scripts/gen-docs.py failed: generator broke", out)

    def test_anvil_alloy_fixture_pin_is_provenance_not_a_requirement(self):
        """#35: Anvil 1.1.0's diagnostic fixture was produced by Alloy 1.0.0. That is test
        provenance, not a pairing Anvil declares: the 1.1.0 family must form a candidate, with
        the pairing left to verify by hand."""
        sets = ["--set", "contracts=contracts-edge-1.1.0", "--set", "edge=1.1.0", "--set", "foundry=1.1.0",
                "--set", "nexus=1.1.0", "--set", "gitforgeops=1.1.0", "--set", "migration=1.0.2",
                "--set", "anvil=1.1.0", "--migration-edge", "1.1.0"]
        # Alloy left at 1.0.0 is still refused: Alloy 1.0.0 declares Edge 1.0.1 and its contracts.
        code, out = self.tool("new", "2027.01.0", *sets)
        self.assertEqual(code, 2, out)
        self.assertIn("alloy 1.0.0 requires edge 1.0.1, the suite would pin 1.1.0", out)
        self.assertNotIn("requires alloy", out)
        code, out = self.tool("new", "2027.01.0", *sets, "--set", "alloy=1.1.0")
        self.assertEqual(code, 0, out)
        self.assertNotIn("requires alloy", out)
        self.assertIn("anvil 1.1.0: declares no Alloy pairing", out)
        self.assertIn("from Alloy 1.1.0 into it before promoting", out)
        d = sr.derive(sr.Catalog.load(self.root), self.up, "anvil", "1.1.0")
        self.assertNotIn("alloy", d.entry["requires"])
        self.assertTrue(any("produced by Alloy 1.0.0" in v for v in d.verify), d.verify)
        anvil = next(v for v in yaml.safe_load(self.read("catalog/products/anvil.yaml"))["spec"]["versions"] if v["version"] == "1.1.0")
        self.assertNotIn("alloy", anvil["requires"])
        self.assertNotIn("crates/anvil-diagnostics/tests/fixtures/alloy/PIN", anvil.get("declaredIn") or [])
        suite = yaml.safe_load(self.read("catalog/releases/2027.01.0.yaml"))
        self.assertEqual(suite["spec"]["products"]["anvil"], "1.1.0")
        self.assertEqual(suite["spec"]["products"]["alloy"], "1.1.0")
        verify = self.script("verify-catalog.py")
        self.assertEqual(verify.returncode, 0, verify.stdout + verify.stderr)

    def test_sync_check_reports_a_pin_left_on_an_older_suite(self):
        self.adopt_everything()
        self.tool("promote", "2027.01.0")
        path = self.root / "kubernetes/helm/values-profiles/local/ferrum-edge.yaml"
        old = "c86003cf66cf4906e9c9753f6570525c9b5a477b32eeebdf313a1821e9bce631"
        path.write_text(path.read_text().replace(sr.Catalog.load(self.root).edge_default_digest("1.1.0").split(":")[1], old), encoding="utf-8")
        code, out = self.tool("sync", "--check")
        self.assertEqual(code, 1, out)
        self.assertIn("kubernetes/helm/values-profiles/local/ferrum-edge.yaml", out)
        self.assertEqual(self.tool("sync")[0], 0)
        self.assertEqual(self.tool("sync", "--check")[0], 0)

    def test_sync_refuses_a_rule_that_matches_nothing(self):
        path = self.root / "gitops/gitforgeops/bootstrap.sh"
        path.write_text(path.read_text().replace("GFO_TAG=", "GITFORGEOPS_TAG="), encoding="utf-8")
        code, out = self.tool("sync", "--check")
        self.assertEqual(code, 2, out)
        self.assertIn("rules that match nothing", out)

    def test_new_refuses_an_older_or_existing_suite_id(self):
        self.assertIn("must be newer", self.tool("new", "2026.11.0")[1])
        self.assertIn("already exists", self.tool("new", "2026.12.0")[1])
        self.assertIn("YYYY.MM.N", self.tool("new", "2027.1")[1])

    def test_new_needs_the_migration_pairing_before_it_writes_anything(self):
        before = {p: p.read_bytes() for p in (self.root / "catalog").rglob("*.yaml")}
        code, out = self.tool("new", "2027.01.0", "--latest")
        self.assertEqual(code, 2, out)
        self.assertIn("README.md at v1.0.2 says its mappings were verified against Ferrum Edge v1.1.0", out)
        self.assertIn("--migration-edge <version>", out)
        # a value the README contradicts is refused
        code, out = self.tool("new", "2027.01.0", "--latest", "--migration-edge", "1.0.1")
        self.assertEqual(code, 2, out)
        self.assertIn("edge 1.0.1 was given, but README.md at v1.0.2 says", out)
        # a release that still targets the old Edge does not form a set
        self.up.migration_readme = "Mappings were verified against Ferrum Edge `v1.0.1` at\n"
        code, out = self.tool("new", "2027.01.0", "--latest", "--migration-edge", "1.0.1")
        self.assertEqual(code, 2, out)
        self.assertIn("migration 1.0.2 requires edge 1.0.1, the suite would pin 1.1.0", out)
        self.assertEqual({p: p.read_bytes() for p in (self.root / "catalog").rglob("*.yaml")}, before)
        # add-version asks too, and records the answer
        self.up.migration_readme = "reworded\n"
        self.assertEqual(self.tool("add-version", "migration", "1.0.2")[0], 2)
        code, out = self.tool("add-version", "migration", "1.0.2", "--migration-edge", "1.0.1")
        self.assertEqual(code, 0, out)
        self.assertIn("no 'verified against Ferrum Edge' sentence was found", out)
        entry = sr.Catalog.load(self.root).entry("migration", "1.0.2")
        self.assertEqual(entry["requires"], {"edge": "1.0.1"})
        self.assertEqual(entry["declaredIn"], ["README.md (prose, confirmed by the maintainer)"])

    def test_the_checklist_does_not_depend_on_which_run_added_an_entry(self):
        for pid, version in (("contracts", "contracts-edge-1.1.0"), ("edge", "1.1.0"), ("nexus", "1.1.0")):
            code, out = self.tool("add-version", pid, version)
            self.assertEqual(code, 0, out)
        code, out = self.tool("add-version", "migration", "1.0.2", "--migration-edge", "1.1.0")
        self.assertEqual(code, 0, out)
        out = self.adopt_everything()
        for item in (
            "edge: buildIdentity 1.1.0+configsync.r12",
            "edge: images.default.user = 65532:65532",
            "edge: migrations: carried",
            f"nexus: build.base = {NODE_BASE}",
            "nexus: migrations: carried",
            "migration: requires.edge = 1.1.0 was entered by hand",
            "anvil 1.1.0: declares no Alloy pairing",
            "suite-release.py review edge v1.0.1 v1.1.0",
            "suite-release.py review migration v1.0.1 v1.0.2",
        ):
            self.assertIn(item, out)

    def test_new_names_a_product_built_on_other_contracts(self):
        for pid in ("foundry", "nexus"):
            code, out = self.tool("new", "2027.01.0", "--set", f"{pid}=1.1.0")
            self.assertEqual(code, 2, out)
            self.assertIn(f"{pid} 1.1.0: uses contracts-edge-1.1.0, the suite would pin contracts-edge-1.0.1", out)
            self.assertNotIn("add-version contracts", out)

    def test_new_refuses_an_entry_that_differs_from_upstream(self):
        self.tool("add-version", "contracts", "contracts-edge-1.1.0")
        self.tool("add-version", "edge", "1.1.0")
        path = self.root / "catalog/products/edge.yaml"
        path.write_text(path.read_text(encoding="utf-8").replace("1.1.0+configsync.r12", "1.1.0+configsync.r10"), encoding="utf-8")
        code, out = self.tool("new", "2027.01.0", "--latest", "--migration-edge", "1.1.0")
        self.assertEqual(code, 2, out)
        self.assertIn("buildIdentity: catalog has '1.1.0+configsync.r10', upstream gives '1.1.0+configsync.r12'", out)

    def test_an_upgrade_is_advertised_only_with_recorded_evidence(self):
        self.adopt_everything()
        rel = "catalog/releases/2027.01.0.yaml"
        clean = self.read(rel)

        def allow(record: str) -> tuple[int, str]:
            return self.tool("allow-upgrade", "2027.01.0", "2026.12.0", "--evidence", record)

        for record, why in (
            ("docs/qualification/2027-01-12-absent.md", "does not exist"),
            ("docs/STATUS.md", "is not a dated record"),
            ("docs/qualification/2026-12-12-local-61.md", "has no section"),
            ({"Recovery": "fail"}, "'- Recovery: ...'"),
            ({"Recovery": ""}, "'- Recovery: ...'"),
            ({"Upgrade": "not run"}, "'- Upgrade: ...'"),
            ({"Lock after": f"`sha256:{'1' * 64}`"}, "the lock did not change"),
        ):
            code, out = allow(record if isinstance(record, str) else self.record(**record))
            self.assertEqual(code, 2, out)
            self.assertIn(why, out)
            self.assertEqual(self.read(rel), clean)
        good = self.record()
        passed = self.read(good)
        section = passed[passed.index("## Suite upgrade"):passed.index("## Other")]
        failed = section.replace("Recovery: pass", "Recovery: fail")
        for text, why in (
            (passed.replace(section, f"<!--\n{section}-->\n"), "has no section"),
            (passed.replace(section, f"```markdown\n{section}```\n"), "has no section"),
            (passed.replace(section, f"~~~\n{section}"), "has no section"),
            (passed.replace("- Recovery: pass", "<!-- - Recovery: pass -->"), "'- Recovery: ...'"),
            (passed + failed, "has 2 headings"),
            (passed + failed.replace("2027.01.0\n", "2027.01.0 (second attempt)\n", 1), "has 2 headings"),
        ):
            (self.root / good).write_text(text, encoding="utf-8")
            code, out = allow(good)
            self.assertEqual(code, 2, out)
            self.assertIn(why, out)
            self.assertEqual(self.read(rel), clean)
        # an example or a commented copy beside the one real section changes nothing
        (self.root / good).write_text(f"{passed}\n<!-- {failed} -->\n\n```\n{failed}```\n", encoding="utf-8")
        self.assertIsNone(sr.upgrade_evidence.problem(self.root, good, "2026.12.0", "2027.01.0"))
        code, out = self.tool("allow-upgrade", "2026.12.0", "2027.01.0", "--evidence", self.record())
        self.assertEqual(code, 2, out)
        self.assertIn("is a restore", out)

        # a hand edit is refused by promote and by CI's catalog check
        (self.root / rel).write_text(clean.replace("upgradeFrom: []", 'upgradeFrom: ["2026.12.0"]'), encoding="utf-8")
        code, out = self.tool("promote", "2027.01.0")
        self.assertEqual(code, 2, out)
        self.assertIn("without recorded evidence", out)
        verify = self.script("verify-catalog.py")
        self.assertEqual(verify.returncode, 1, verify.stdout)
        self.assertIn("upgradeFrom 2026.12.0: upgradeEvidence names no record for it", verify.stdout)
        (self.root / rel).write_text(clean, encoding="utf-8")

        # after promotion, with the record: listed, and accepted by every check
        self.assertEqual(self.tool("promote", "2027.01.0")[0], 0)
        record = self.record()
        for _ in range(2):  # repeating it changes nothing
            code, out = allow(record)
            self.assertEqual(code, 0, out)
        spec = yaml.safe_load(self.read(rel))["spec"]
        self.assertEqual(spec["upgradeFrom"], ["2026.12.0"])
        self.assertEqual(spec["upgradeEvidence"], {"2026.12.0": record})
        for script, args in (("verify-catalog.py", ()), ("gen-docs.py", ("--check",))):
            result = self.script(script, *args)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        # several sources stay one per line, within the line length of .yamllint.yaml
        (self.root / rel).write_text(self.read(rel).replace(
            f'    "2026.12.0": "{record}"\n', "".join(f'    "2026.12.{n}": "docs/qualification/2027-01-12-a-rather-long-record-name-{n}.md"\n' for n in (1, 2))
        ).replace('upgradeFrom: ["2026.12.0"]', 'upgradeFrom: ["2026.12.1", "2026.12.2"]'), encoding="utf-8")
        self.assertEqual(allow(record)[0], 0)
        spec = yaml.safe_load(self.read(rel))["spec"]
        self.assertEqual(spec["upgradeFrom"], ["2026.12.1", "2026.12.2", "2026.12.0"])
        self.assertEqual(list(spec["upgradeEvidence"]), spec["upgradeFrom"])
        self.assertLessEqual(max(map(len, self.read(rel).splitlines())), 160)
        # and refused again once the record is gone
        (self.root / record).unlink()
        self.assertEqual(self.script("verify-catalog.py").returncode, 1)

    def test_review_lists_citations_of_changed_upstream_files(self):
        self.up.changed = ["Dockerfile.release", "docs/configuration.md", "src/unrelated.rs"] + [f"docs/new{i}.md" for i in range(400)]
        cited = self.root / "README.md"  # own fixture: the repository's citations move with each suite
        cited.write_text("ferrum-edge@v1.0.1 Dockerfile.release:16\n", encoding="utf-8")
        code, out = self.tool("review", "edge", "v1.0.1", "v1.1.0")
        self.assertEqual(code, 0, out)
        self.assertIn("403 file(s) changed", out)  # more than the 300 the compare API returns
        self.assertIn("catalog/products/edge.yaml: sources: docs/configuration.md", out)
        self.assertIn("README.md:1: cites ferrum-edge@v1.0.1 Dockerfile.release", out)
        self.assertNotIn("unrelated", out)

    def test_an_incomplete_upstream_tree_is_not_a_review(self):
        class Truncating(sr.Upstream):
            def __init__(self, reply):
                self.reply = reply

            def tag(self, repo, tag):
                return {"commit": "c" * 40}

            def _api(self, path):
                return self.reply

        entry = {"path": "a", "type": "blob", "mode": "100644", "sha": "1"}
        for reply in ({"tree": [entry], "truncated": True}, None):
            code, out = run(["review", "edge", "v1.0.1", "v1.1.0"], self.root, Truncating(reply))
            self.assertEqual(code, 2, out)
            self.assertIn("incomplete review", out)
        code, out = run(["review", "edge", "v1.0.1", "v1.1.0"], self.root, Truncating({"tree": [entry], "truncated": False}))
        self.assertEqual(code, 0, out)

    def test_e2e_scripts_test_the_current_suite_while_a_candidate_is_in_the_catalog(self):
        """The product files list the candidate's versions first (tests/lib/suite-pins.sh)."""
        def pins(expr: str) -> str:
            result = subprocess.run(["bash", "-euc", f'. "$0/tests/lib/suite-pins.sh"; {expr}', str(self.root)], capture_output=True, text=True, check=False)
            return result.stdout.strip() if result.returncode == 0 else f"exit {result.returncode}: {result.stderr.strip()}"

        def expected(version: str) -> list[str]:
            cat = sr.Catalog.load(self.root)
            edge, nexus = cat.entry("edge", version), cat.entry("nexus", {"1.0.1": "1.0.0"}.get(version, version))
            return [edge["images"][0]["digest"], nexus["commit"], edge["binaries"][0]["sha256"]]

        exprs = ['suite_image_digest "$0" edge', 'suite_commit "$0" nexus', 'suite_binary_sha256 "$0" edge ferrum-edge-linux-x86_64']
        self.adopt_everything()
        self.assertEqual(sr.Catalog.load(self.root).versions("edge")[0]["version"], "1.1.0")
        self.assertEqual(pins('suite_current "$0"'), "2026.12.0")
        self.assertEqual([pins(e) for e in exprs], expected("1.0.1"))
        self.assertEqual(pins('suite_image_digest "$0" edge 2027.01.0'), expected("1.1.0")[0])
        self.assertIn("no suite 1999.01.0", pins('suite_version "$0" edge 1999.01.0'))
        self.assertIn("no default image digest", pins('suite_image_digest "$0" nexus'))
        self.tool("promote", "2027.01.0")
        self.assertEqual(pins('suite_current "$0"'), "2027.01.0")
        # quoted scalars are the same YAML values
        for sid in ("2026.12.0", "2027.01.0"):
            path = self.root / f"catalog/releases/{sid}.yaml"
            text = path.read_text(encoding="utf-8")
            path.write_text(text.replace("channel: stable", 'channel: "stable"').replace("supportStatus: supported", "supportStatus: 'supported'"), encoding="utf-8")
            self.assertEqual(pins('suite_current "$0"'), "2027.01.0")
        self.assertEqual([pins(e) for e in exprs], expected("1.1.0"))

    def test_a_cached_nexus_image_must_be_built_from_the_pinned_commit(self):
        bin_dir = Path(self.tmp.name) / "bin"
        bin_dir.mkdir()
        docker = bin_dir / "docker"
        docker.write_text('#!/bin/sh\n[ "$FAKE_REVISION" != absent ] || exit 1\necho "$FAKE_REVISION"\n', encoding="utf-8")
        docker.chmod(0o755)
        for revision, ok in (("a" * 40, True), ("b" * 40, False), ("", False), ("absent", False)):
            result = subprocess.run(
                ["bash", "-c", f'PATH="{bin_dir}:$PATH"; . "$0/tests/lib/suite-pins.sh"; nexus_image_is_commit nexus:x {"a" * 40}', str(self.root)],
                capture_output=True, text=True, check=False, env={"PATH": "/usr/bin:/bin", "FAKE_REVISION": revision},
            )
            self.assertEqual(result.returncode == 0, ok, result.stderr)


class CurrentRepositoryTest(unittest.TestCase):
    def test_every_pin_follows_the_current_suite(self):
        code, out = run(["sync", "--check"], REPO, FakeUpstream(sr.Catalog.load(REPO)))  # needs no upstream
        self.assertEqual(code, 0, out)

    def test_the_current_suite_is_the_newest_stable_supported_one(self):
        """Read the live suite files independently of the tool and of the shell helper."""
        eligible = []
        for path in (REPO / "catalog/releases").glob("*.yaml"):
            doc = yaml.safe_load(path.read_text(encoding="utf-8"))
            if doc["metadata"]["channel"] == "stable" and doc["spec"]["supportStatus"] == "supported":
                eligible.append(tuple(int(x) for x in path.stem.split(".")) + (path.stem,))
        newest = max(eligible)[-1]
        self.assertEqual(sr.Catalog.load(REPO).current_suite()["metadata"]["id"], newest)
        shell = subprocess.run(["bash", "-euc", '. "$0/tests/lib/suite-pins.sh"; suite_current "$0"', str(REPO)], capture_output=True, text=True, check=True)
        self.assertEqual(shell.stdout.strip(), newest)

    def test_suite_ids_order_numerically(self):
        self.assertGreater(sr.suite_key("2026.12.10"), sr.suite_key("2026.12.9"))
        self.assertEqual(sr.version_key("contracts-edge-1.10.0"), (1, 10, 0))


if __name__ == "__main__":
    unittest.main()
