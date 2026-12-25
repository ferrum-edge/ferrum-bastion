"""scripts/release/release.py: the asset set, the notes, and completing an interrupted draft."""

from __future__ import annotations

import json
import tempfile
import unittest
from pathlib import Path

from support import load_release_module

release = load_release_module()
VERSION = "9.9.9"
COMMIT = "a" * 40
REPO = "ferrum-edge/ferrum-bastion"


class FakeGitHub:
    """Enough of `gh` and `cosign` to hold releases of one repository."""

    def __init__(self) -> None:
        self.releases: list[dict] = []
        self.tag_commit = COMMIT
        self.calls: list[list[str]] = []
        self.fail_upload_of: str | None = None
        self.next_id = 100

    def add_release(self, **over) -> dict:
        self.next_id += 1
        rel = {"id": self.next_id, "tag_name": f"v{VERSION}", "draft": True, "body": "", "assets": {}} | over
        self.releases.append(rel)
        return rel

    def put(self, rel: dict, name: str, data: bytes, state: str = "uploaded") -> None:
        if name in rel["assets"]:
            raise release.ReleaseError(f"asset {name} already exists")
        self.next_id += 1
        rel["assets"][name] = {"id": self.next_id, "data": data, "state": state}

    def by_tag(self, tag: str) -> dict:
        return next(r for r in self.releases if r["tag_name"] == tag)

    def __call__(self, argv: list[str]) -> str:
        self.calls.append(argv)
        if argv[0] == "cosign" or argv[1:3] == ["attestation", "verify"]:
            return ""
        if argv[1:3] == ["release", "create"]:
            body = Path(argv[argv.index("--notes-file") + 1]).read_text()
            self.add_release(tag_name=argv[3], draft="--draft" in argv, body=body)
            return ""
        if argv[1:3] == ["release", "upload"]:
            path = Path(argv[4])
            if path.name == self.fail_upload_of:
                self.put(self.by_tag(argv[3]), path.name, b"", state="starter")
                raise release.ReleaseError("connection reset")
            self.put(self.by_tag(argv[3]), path.name, path.read_bytes())
            return ""
        if argv[1:3] == ["release", "download"]:
            for name, asset in self.by_tag(argv[3])["assets"].items():
                (Path(argv[argv.index("--dir") + 1]) / name).write_bytes(asset["data"])
            return ""
        if "DELETE" in argv:
            wanted = int(argv[-1].rsplit("/", 1)[1])
            for rel in self.releases:
                rel["assets"] = {n: a for n, a in rel["assets"].items() if a["id"] != wanted}
            return ""
        path = next(a for a in argv if a.startswith("repos/"))
        if "/commits/" in path:
            return self.tag_commit + "\n"
        if "/assets" in path:
            rel = next(r for r in self.releases if f"/{r['id']}/" in path)
            rows = [self.asset_row(n, a) for n, a in rel["assets"].items()]
        else:
            rows = [{k: v for k, v in r.items() if k != "assets"} for r in self.releases]
        return "".join(json.dumps(r) + "\n" for r in rows)

    @staticmethod
    def asset_row(name: str, asset: dict) -> dict:
        import hashlib

        done = asset["state"] == "uploaded"
        digest = f"sha256:{hashlib.sha256(asset['data']).hexdigest()}" if done else None
        return {"id": asset["id"], "name": name, "state": asset["state"], "digest": digest}


class ReleaseTest(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dist = Path(tmp.name) / "dist"
        self.dist.mkdir()
        for name in release.unsigned_assets(VERSION):
            (self.dist / name).write_text(f"content of {name}")
        release.write_sums(VERSION, self.dist)
        (self.dist / release.SIGNATURE).write_text("{}")
        self.notes = Path(tmp.name) / "notes.md"
        self.notes.write_text(release.notes(VERSION, COMMIT, REPO))
        self.github = FakeGitHub()
        self.draft = release.Draft(REPO, VERSION, COMMIT, run=self.github, pause=0)

    def remote(self) -> dict[str, bytes]:
        return {n: a["data"] for n, a in self.github.releases[0]["assets"].items()}

    def local(self) -> dict[str, bytes]:
        return {p.name: p.read_bytes() for p in self.dist.iterdir()}

    def assert_untouched(self, message: str) -> None:
        before = json.dumps(self.github.releases, default=repr)
        with self.assertRaisesRegex(release.ReleaseError, message):
            self.draft.reconcile(self.dist, self.notes)
        self.assertEqual(before, json.dumps(self.github.releases, default=repr))

    def test_a_release_has_eleven_assets(self) -> None:
        self.assertEqual(len(release.all_assets(VERSION)), 11)
        release.check_complete(VERSION, self.dist)

    def test_an_incomplete_or_foreign_asset_set_is_refused(self) -> None:
        (self.dist / "extra.txt").write_text("x")
        with self.assertRaisesRegex(release.ReleaseError, "unexpected files.*extra.txt"):
            release.check_complete(VERSION, self.dist)
        (self.dist / "extra.txt").unlink()
        sbom = self.dist / f"ferrum-bastion-linux-x86_64-{VERSION}.cdx.json"
        sbom.write_text("changed after signing")
        with self.assertRaisesRegex(release.ReleaseError, "does not list exactly"):
            release.check_complete(VERSION, self.dist)
        sbom.unlink()
        with self.assertRaisesRegex(release.ReleaseError, "missing assets.*linux-x86_64"):
            release.check_complete(VERSION, self.dist)

    def test_first_run_creates_a_draft_and_verifies_the_download(self) -> None:
        self.assertEqual(sorted(self.draft.reconcile(self.dist, self.notes)), release.all_assets(VERSION))
        self.assertEqual(self.remote(), self.local())
        self.assertTrue(self.github.releases[0]["draft"])
        self.draft.verify()
        cosign = next(c for c in self.github.calls if c[0] == "cosign")
        self.assertIn(f"https://github.com/{REPO}/.github/workflows/release.yml@refs/tags/v{VERSION}", cosign)
        attested = [Path(c[3]).name for c in self.github.calls if c[1:3] == ["attestation", "verify"]]
        self.assertEqual(attested, release.archives(VERSION))

    def test_a_rerun_completes_an_interrupted_upload(self) -> None:
        self.github.fail_upload_of = f"ferrum-bastion-macos-x86_64-{VERSION}.tar.gz"
        with self.assertRaisesRegex(release.ReleaseError, "connection reset"):
            self.draft.reconcile(self.dist, self.notes)
        self.github.fail_upload_of = None
        kept = {n: a["id"] for n, a in self.github.releases[0]["assets"].items() if a["state"] == "uploaded"}
        self.assertTrue(kept)

        uploaded = self.draft.reconcile(self.dist, self.notes)
        self.assertEqual(self.remote(), self.local())
        self.assertEqual(len(self.github.releases), 1)
        self.assertFalse(set(uploaded) & set(kept))
        self.assertEqual(self.draft.reconcile(self.dist, self.notes), [])

    def test_a_rebuilt_file_replaces_the_uploaded_one(self) -> None:
        self.draft.reconcile(self.dist, self.notes)
        (self.dist / release.SIGNATURE).write_text('{"new": 1}')
        self.assertEqual(self.draft.reconcile(self.dist, self.notes), [release.SIGNATURE])
        self.assertEqual(self.remote(), self.local())

    def test_other_releases_are_never_changed(self) -> None:
        ours = release.commit_marker(COMMIT)
        self.github.add_release(draft=False, body=ours)
        self.assert_untouched("already published")
        self.github.releases.clear()
        self.github.add_release(body=release.commit_marker("b" * 40))
        self.assert_untouched("was not made from commit")
        self.github.releases.clear()
        foreign = self.github.add_release(body=ours)
        self.github.put(foreign, "notes-from-a-person.txt", b"x")
        self.assert_untouched("notes-from-a-person.txt")
        self.github.releases.clear()
        self.github.add_release(body=ours)
        self.github.add_release(body=ours)
        self.assert_untouched("2 releases use tag")

    def test_a_moved_tag_stops_before_anything_is_created(self) -> None:
        self.github.tag_commit = "c" * 40
        self.assert_untouched("points at c+")
        self.assertEqual(self.github.releases, [])

    def test_a_corrupt_upload_is_reported(self) -> None:
        original = self.github.put

        def corrupt(rel: dict, name: str, data: bytes, state: str = "uploaded") -> None:
            original(rel, name, data + b"!" if name == release.SUMS else data, state)

        self.github.put = corrupt
        with self.assertRaisesRegex(release.ReleaseError, "do not match the build.*SHA256SUMS"):
            self.draft.reconcile(self.dist, self.notes)

    def test_notes_carry_the_version_and_the_commit(self) -> None:
        text = self.notes.read_text()
        self.assertIn(f"\nVERSION={VERSION}\n", text)
        self.assertNotIn("VERSION=1.4.0", text)
        self.assertIn(release.commit_marker(COMMIT), text)
        self.assertNotRegex(text, r"\]\((?!https://)", "a relative link does not work in release notes")


if __name__ == "__main__":
    unittest.main()
