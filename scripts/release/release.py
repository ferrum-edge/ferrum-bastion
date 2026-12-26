#!/usr/bin/env python3
"""Assemble, describe and draft a Ferrum Bastion GitHub release (docs/guides/releasing.md).

  release.py assets VERSION               print the names of the release's assets
  release.py sums VERSION DIR             check the unsigned assets in DIR and write DIR/SHA256SUMS
  release.py changelog VERSION            check that CHANGELOG.md has a section for VERSION
  release.py check VERSION DIR            check the complete, signed asset set in DIR
  release.py notes VERSION --commit SHA   print the release notes
  release.py draft VERSION DIR --repo OWNER/NAME --commit SHA
                                          create the draft of tag vVERSION, or bring an existing
                                          draft of the same commit to exactly the assets in DIR,
                                          then download it again and verify it
  release.py verify VERSION --repo OWNER/NAME --commit SHA [--keep DIR]
                                          read-only: check every asset of the draft, the signature
                                          and the provenance; leave the verified files in DIR

`draft` never publishes. Before each change it checks that the release is still the same unpublished
draft and that the tag still points at the commit; GitHub offers no way to make that check and the
change one step. `draft` and `verify` need `gh` and `cosign`, and a token that can write contents,
because GitHub shows drafts to nobody else. The other commands use no network.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import shutil
import subprocess
import sys
import tempfile
import time
from collections.abc import Callable
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
INSTALL_GUIDE = ROOT / "docs" / "guides" / "installation.md"
PLATFORMS = ("linux-aarch64", "linux-x86_64", "macos-aarch64", "macos-x86_64")
SUMS = "SHA256SUMS"
SIGNATURE = "SHA256SUMS.sigstore.json"
WORKFLOW = ".github/workflows/release.yml"
OIDC_ISSUER = "https://token.actions.githubusercontent.com"
VERSION_RE = re.compile(r"\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?")
COMMIT_RE = re.compile(r"[0-9a-f]{40}")


class ReleaseError(Exception):
    """A condition that must stop the release; the message says what to do."""


Run = Callable[[list[str]], str]


def run_tool(argv: list[str]) -> str:
    try:
        done = subprocess.run(argv, capture_output=True, text=True, timeout=900, check=False)
    except FileNotFoundError as err:
        raise ReleaseError(f"{argv[0]} is not installed") from err
    except subprocess.TimeoutExpired as err:
        raise ReleaseError(f"timed out: {' '.join(argv)}") from err
    if done.returncode != 0:
        raise ReleaseError(f"{' '.join(argv)} exited {done.returncode}: {done.stderr.strip()}")
    return done.stdout


def archives(version: str) -> list[str]:
    names = [f"ferrum-bastion-{p}-{version}.tar.gz" for p in PLATFORMS]
    return sorted([*names, f"ferrum-bastion-bundles-{version}.tar.gz"])


def unsigned_assets(version: str) -> list[str]:
    """Everything SHA256SUMS lists: the archives and one SBOM per binary."""
    return sorted([*archives(version), *(f"ferrum-bastion-{p}-{version}.cdx.json" for p in PLATFORMS)])


def all_assets(version: str) -> list[str]:
    return sorted([*unsigned_assets(version), SUMS, SIGNATURE])


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def check_names(directory: Path, expected: list[str]) -> None:
    present = sorted(p.name for p in directory.iterdir())
    missing = [n for n in expected if n not in present]
    extra = [n for n in present if n not in expected]
    if missing or extra:
        raise ReleaseError(f"{directory}: missing assets {missing}, unexpected files {extra}")
    empty = [n for n in expected if (directory / n).stat().st_size == 0]
    if empty:
        raise ReleaseError(f"{directory}: empty assets {empty}")


def write_sums(version: str, directory: Path) -> None:
    names = unsigned_assets(version)
    check_names(directory, names)
    text = "".join(f"{sha256(directory / n)}  {n}\n" for n in names)
    (directory / SUMS).write_text(text, encoding="utf-8")


def check_complete(version: str, directory: Path) -> None:
    check_names(directory, all_assets(version))
    expected = "".join(f"{sha256(directory / n)}  {n}\n" for n in unsigned_assets(version))
    if (directory / SUMS).read_text(encoding="utf-8") != expected:
        raise ReleaseError(f"{directory / SUMS} does not list exactly the checksums of the assets")


def check_changelog(version: str, text: str) -> None:
    """A heading `## [VERSION]`; a mention, or a heading of another level, is no section."""
    if not re.search(rf"(?m)^## \[{re.escape(version)}\](?=\s|$)", text):
        raise ReleaseError(f"CHANGELOG.md has no section '## [{version}]'")


def commit_marker(commit: str) -> str:
    return f"<!-- ferrum-bastion release commit: {commit} -->"


def notes(version: str, commit: str, repo: str) -> str:
    """The installation guide's download commands with this version, so they cannot drift apart."""
    guide = INSTALL_GUIDE.read_text(encoding="utf-8")
    found = re.findall(r"<!-- BEGIN release notes -->\n(.*?)<!-- END release notes -->", guide, re.S)
    if len(found) != 1:
        raise ReleaseError(f"{INSTALL_GUIDE} needs exactly one 'release notes' section")
    install, count = re.subn(r"(?m)^VERSION=\S+", f"VERSION={version}", found[0])
    if count != 1:
        raise ReleaseError(f"{INSTALL_GUIDE}: the release notes section must set VERSION exactly once")
    blob = f"https://github.com/{repo}/blob/v{version}"
    return (
        f"What changed: [CHANGELOG]({blob}/CHANGELOG.md). What was exercised, and what was not: "
        f"[implementation status]({blob}/docs/STATUS.md). What later releases keep compatible: "
        f"[support policy]({blob}/docs/support-policy.md).\n\n"
        f"## Install\n\n{install.strip()}\n\n"
        f"Next: a [quick start]({blob}/README.md#quick-start-docker-compose).\n\n"
        f"{commit_marker(commit)}\n"
    )


class Draft:
    """The one draft release of a tag, reached through `gh`."""

    def __init__(self, repo: str, version: str, commit: str, run: Run = run_tool, pause: float = 3.0) -> None:
        self.repo, self.version, self.commit = repo, version, commit
        self.tag = f"v{version}"
        self.run, self.pause = run, pause

    def api_lines(self, path: str) -> list[dict]:
        out = self.run(["gh", "api", "--paginate", path, "--jq", ".[] | tojson"])
        return [json.loads(line) for line in out.splitlines() if line.strip()]

    def find(self) -> dict | None:
        """Drafts have no tag endpoint, so the release is looked up in the list."""
        found = [r for r in self.api_lines(f"repos/{self.repo}/releases?per_page=100") if r["tag_name"] == self.tag]
        if len(found) > 1:
            raise ReleaseError(f"{len(found)} releases use tag {self.tag}; delete the wrong drafts by hand first")
        return found[0] if found else None

    def require_ours(self, release: dict) -> None:
        if not release["draft"]:
            raise ReleaseError(f"{self.tag} is already published; a published release is never changed")
        if commit_marker(self.commit) not in (release.get("body") or ""):
            raise ReleaseError(
                f"the existing draft of {self.tag} was not made from commit {self.commit}; "
                "review it and delete it by hand before running the release again"
            )

    def require_tag(self) -> None:
        # The full ref: GitHub answers the documented short form `commits/tags/NAME` with HTTP 422.
        tagged = self.run(["gh", "api", f"repos/{self.repo}/commits/refs/tags/{self.tag}", "--jq", ".sha"]).strip()
        if tagged != self.commit:
            raise ReleaseError(f"tag {self.tag} points at {tagged}, not at the built commit {self.commit}")

    def recheck(self, release: dict) -> None:
        """`release`, found earlier, is still our unpublished draft, and the tag has not moved."""
        now = json.loads(self.run(["gh", "api", f"repos/{self.repo}/releases/{release['id']}"]))
        if now["id"] != release["id"] or now["tag_name"] != self.tag:
            raise ReleaseError(f"release {release['id']} is no longer the draft of {self.tag}")
        self.require_ours(now)
        self.require_tag()

    def current(self) -> dict:
        """The one release of the tag, which must be our unpublished draft."""
        release = self.find()
        if release is None:
            raise ReleaseError(f"{self.tag} has no draft release that this token can see")
        self.recheck(release)
        return release

    def assets(self, release: dict) -> list[dict]:
        return self.api_lines(f"repos/{self.repo}/releases/{release['id']}/assets?per_page=100")

    def ensure(self, notes_file: Path) -> dict:
        release = self.find()
        if release is None:
            self.require_tag()
            argv = ["gh", "release", "create", self.tag, "--repo", self.repo, "--draft", "--verify-tag"]
            argv += ["--title", f"Ferrum Bastion {self.tag}", "--notes-file", str(notes_file)]
            if "-" in self.version:
                argv.append("--prerelease")
            self.run(argv)
            for _ in range(5):
                release = self.find()
                if release is not None:
                    break
                time.sleep(self.pause)
        if release is None:
            raise ReleaseError(f"the draft of {self.tag} was created but is not listed; run the job again")
        self.recheck(release)
        return release

    def reconcile(self, directory: Path, notes_file: Path) -> list[str]:
        """Upload what is missing, half-uploaded or different; returns the names uploaded."""
        check_complete(self.version, directory)
        release = self.ensure(notes_file)
        expected = {n: f"sha256:{sha256(directory / n)}" for n in all_assets(self.version)}
        present = self.assets(release)
        unexpected = sorted(a["name"] for a in present if a["name"] not in expected)
        if unexpected:
            raise ReleaseError(f"the draft holds assets this release does not have: {unexpected}; remove them by hand")
        good = {a["name"] for a in present if a["state"] == "uploaded" and a.get("digest") == expected[a["name"]]}
        for asset in present:
            if asset["name"] not in good:
                self.recheck(release)
                self.run(["gh", "api", "--method", "DELETE", f"repos/{self.repo}/releases/assets/{asset['id']}"])
        uploaded = [n for n in expected if n not in good]
        for name in uploaded:
            self.recheck(release)
            # `gh release upload` finds the release by tag again; the id cannot name another one.
            url = f"https://uploads.github.com/repos/{self.repo}/releases/{release['id']}/assets?name={name}"
            argv = ["gh", "api", "--method", "POST", url, "--header", "Content-Type: application/octet-stream"]
            self.run([*argv, "--input", str(directory / name)])
        self.require_assets(release, expected)
        return uploaded

    def require_assets(self, release: dict, expected: dict[str, str]) -> None:
        """`release` is still the only one of the tag, is ours, and holds exactly `expected`."""
        current = self.current()
        if current["id"] != release["id"]:
            raise ReleaseError(f"another release replaced the draft of {self.tag} during this run")
        remote = {a["name"]: a.get("digest") if a["state"] == "uploaded" else a["state"] for a in self.assets(current)}
        if remote != expected:
            wrong = sorted(n for n in {*remote, *expected} if remote.get(n) != expected.get(n))
            raise ReleaseError(f"the draft's assets are not the expected ones: {wrong}")

    def verify(self, directory: Path) -> None:
        """Download the draft into the empty `directory` and check all of it. Changes nothing on GitHub."""
        release = self.current()
        self.run(["gh", "release", "download", self.tag, "--repo", self.repo, "--dir", str(directory)])
        check_complete(self.version, directory)
        identity = f"https://github.com/{self.repo}/{WORKFLOW}@refs/tags/{self.tag}"
        self.run(
            ["cosign", "verify-blob", "--bundle", str(directory / SIGNATURE), "--certificate-identity", identity]
            + ["--certificate-oidc-issuer", OIDC_ISSUER, str(directory / SUMS)]
        )
        for name in archives(self.version):
            self.run(
                ["gh", "attestation", "verify", str(directory / name), "--repo", self.repo]
                + ["--signer-workflow", f"{self.repo}/{WORKFLOW}", "--source-ref", f"refs/tags/{self.tag}"]
                + ["--source-digest", self.commit]
            )
        # Binds the files just checked to this release: the download above finds it by tag.
        self.require_assets(release, {n: f"sha256:{sha256(directory / n)}" for n in all_assets(self.version)})


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("assets", "changelog", "sums", "check", "notes", "draft", "verify"):
        sub = commands.add_parser(name)
        sub.add_argument("version")
        if name in ("sums", "check", "draft"):
            sub.add_argument("dir", type=Path)
        if name == "verify":
            sub.add_argument("--keep", type=Path, metavar="DIR", help="a new directory for the verified files")
        if name in ("notes", "draft", "verify"):
            sub.add_argument("--commit", required=True)
            sub.add_argument("--repo", default="ferrum-edge/ferrum-bastion")
    args = parser.parse_args(argv)
    try:
        if not VERSION_RE.fullmatch(args.version):
            raise ReleaseError(f"{args.version!r} is not a release version such as 1.4.0")
        if args.command in ("notes", "draft", "verify") and not COMMIT_RE.fullmatch(args.commit):
            raise ReleaseError("--commit must be a full commit sha")
        if args.command == "assets":
            print("\n".join(all_assets(args.version)))
        elif args.command == "changelog":
            check_changelog(args.version, (ROOT / "CHANGELOG.md").read_text(encoding="utf-8"))
        elif args.command == "sums":
            write_sums(args.version, args.dir)
        elif args.command == "check":
            check_complete(args.version, args.dir)
        elif args.command == "notes":
            print(notes(args.version, args.commit, args.repo), end="")
        else:
            draft = Draft(args.repo, args.version, args.commit)
            with tempfile.TemporaryDirectory() as tmp:
                downloaded = Path(tmp) / "assets"
                downloaded.mkdir()
                if args.command == "draft":
                    notes_file = Path(tmp) / "notes.md"
                    notes_file.write_text(notes(args.version, args.commit, args.repo), encoding="utf-8")
                    uploaded = draft.reconcile(args.dir, notes_file)
                    print(f"draft {draft.tag}: uploaded {uploaded or 'nothing (already complete)'}")
                elif args.keep and args.keep.exists():
                    raise ReleaseError(f"{args.keep} already exists")
                draft.verify(downloaded)
                if args.command == "verify" and args.keep:
                    shutil.copytree(downloaded, args.keep)
            print(f"draft {draft.tag}: {len(all_assets(args.version))} assets of commit {args.commit} verified")
    except ReleaseError as err:
        print(f"release: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
