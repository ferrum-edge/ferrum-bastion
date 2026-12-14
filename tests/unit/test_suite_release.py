"""Tests for scripts/suite-release.py against a fake upstream (no network, no Docker).

A copy of the repository's tracked files plays the part of a maintainer's checkout. The fake
upstream publishes a 1.1.0 generation of every product, and the tests walk the release flow:
derive, add-version, new, promote, sync and review.

Run: python -m unittest discover -s tests/unit -p 'test_*.py'
"""

from __future__ import annotations

import contextlib
import hashlib
import importlib.util
import io
import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import yaml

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


EDGE = "ferrum-edge/ferrum-edge"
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
        self.known: dict[tuple[str, str], dict] = {}
        for pid in catalog.products:
            repo = catalog.repo(pid)
            for v in catalog.versions(pid):
                self.known[(repo, str(v["tag"]))] = {"commit": v["commit"], "tagObject": v.get("tagObject"), "date": f"{v['released']}T12:00:00Z"}
        for repo, tag in NEW_TAGS.items():
            self.known[(repo, tag)] = {"commit": commit(repo, tag), "tagObject": h("tag", repo, tag)[:40], "date": "2027-01-10T12:00:00Z"}
        self.edge_digest = "sha256:" + h("image", "ferrumedge/ferrum-edge:v1.1.0")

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
        return "sha256:" + h("image", name)

    def image_platforms(self, reference):
        return ["linux/amd64", "linux/arm64"]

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
        edge_new = f"ferrumedge/ferrum-edge@{self.edge_digest}"
        if repo == EDGE and path.startswith("charts/") and (repo, ref) in self.known:
            try:
                return git(self.edge_checkout(), "show", f"{ref}:{path}")
            except subprocess.CalledProcessError:
                return None
        files = {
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

    def changed_files(self, repo, base, head):
        return list(self.changed), False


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
        files = subprocess.run(["git", "-C", str(REPO), "ls-files", "-z"], capture_output=True, check=True).stdout.decode().split("\0")
        for rel in filter(None, files):
            src = REPO / rel
            if src.is_file():
                dst = self.root / rel
                dst.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(src, dst)
        subprocess.run(["git", "init", "-q", str(self.root)], check=True)
        subprocess.run(["git", "-C", str(self.root), "add", "-A"], check=True)
        self.up = FakeUpstream(sr.Catalog.load(self.root), Path(self.tmp.name))

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def read(self, rel: str) -> str:
        return (self.root / rel).read_text(encoding="utf-8")

    def tool(self, *argv: str) -> tuple[int, str]:
        return run(list(argv), self.root, self.up)

    def script(self, name: str, *args: str) -> subprocess.CompletedProcess:
        return subprocess.run([sys.executable, str(self.root / "scripts" / name), *args], capture_output=True, text=True, check=False)

    def adopt_everything(self) -> None:
        """new --latest; Migration declares its Edge pairing only in prose, so a maintainer
        confirms it by hand (as the tool says) and runs new again."""
        code, out = self.tool("new", "2027.01.0", "--latest")
        self.assertEqual(code, 2, out)
        self.assertIn("migration 1.0.2 requires edge 1.0.1, the suite would pin 1.1.0", out)
        path = self.root / "catalog/products/migration.yaml"
        text = path.read_text(encoding="utf-8")
        head, sep, rest = text.partition("    - version: 1.0.2\n")
        path.write_text(head + sep + rest.replace("edge: 1.0.1", "edge: 1.1.0", 1), encoding="utf-8")
        code, out = self.tool("new", "2027.01.0", "--latest")
        self.assertEqual(code, 0, out)


class ReleaseFlowTest(CheckoutCase):
    def test_status_lists_newer_releases(self):
        code, out = self.tool("status")
        self.assertEqual(code, 1, out)
        self.assertRegex(out, r"edge\s+pinned 1\.0\.1\s+latest 1\.1\.0\s+NEWER RELEASE")
        self.assertRegex(out, r"contracts\s+pinned contracts-edge-1\.0\.1\s+latest contracts-edge-1\.1\.0")
        self.assertNotIn("latest latest", out)  # prereleases are ignored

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
        self.assertEqual(e["buildIdentity"], "1.1.0+configsync.r10")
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
        self.assertEqual(suite["spec"]["upgradeFrom"], ["2026.12.0"])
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
                "--set", "anvil=1.1.0"]
        # Alloy left at 1.0.0 is still refused: Alloy 1.0.0 declares Edge 1.0.1 and its contracts.
        code, out = self.tool("new", "2027.01.0", *sets)
        self.assertEqual(code, 2, out)
        self.assertIn("alloy 1.0.0 requires edge 1.0.1, the suite would pin 1.1.0", out)
        self.assertNotIn("requires alloy", out)
        # Migration declares its Edge pairing in prose only: the maintainer confirms it by hand.
        path = self.root / "catalog/products/migration.yaml"
        head, sep, rest = path.read_text(encoding="utf-8").partition("    - version: 1.0.2\n")
        path.write_text(head + sep + rest.replace("edge: 1.0.1", "edge: 1.1.0", 1), encoding="utf-8")
        code, out = self.tool("new", "2027.01.0", *sets, "--set", "alloy=1.1.0")
        self.assertEqual(code, 0, out)
        self.assertNotIn("requires alloy", out)
        # the Anvil entry was added by the refused run; the candidate's checklist still names the pairing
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

    def test_review_lists_citations_of_changed_upstream_files(self):
        self.up.changed = ["Dockerfile.release", "docs/configuration.md", "src/unrelated.rs"]
        code, out = self.tool("review", "edge", "v1.0.1", "v1.1.0")
        self.assertEqual(code, 0, out)
        self.assertIn("catalog/products/edge.yaml: sources: docs/configuration.md", out)
        self.assertIn("integrations/alloy/reference-service/Dockerfile:10: cites ferrum-edge@v1.0.1 Dockerfile.release", out)
        self.assertNotIn("unrelated", out)


class CurrentRepositoryTest(unittest.TestCase):
    def test_every_pin_follows_the_current_suite(self):
        code, out = run(["sync", "--check"], REPO, FakeUpstream(sr.Catalog.load(REPO)))  # needs no upstream
        self.assertEqual(code, 0, out)

    def test_suite_ids_order_numerically(self):
        self.assertGreater(sr.suite_key("2026.12.10"), sr.suite_key("2026.12.9"))
        self.assertEqual(sr.version_key("contracts-edge-1.10.0"), (1, 10, 0))


if __name__ == "__main__":
    unittest.main()
