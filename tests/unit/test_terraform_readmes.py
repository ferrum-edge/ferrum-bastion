"""Every Terraform module and blueprint has a README that names all its inputs and outputs, and every
blueprint README lists the operator permissions the threat model (T10) points to."""
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DIRECTORIES = sorted({
    path.parent
    for pattern in ("terraform/modules/*/*/*.tf", "terraform/blueprints/*/*.tf")
    for path in ROOT.glob(pattern)
})


def declared(directory):
    names = set()
    for path in directory.glob("*.tf"):
        text = path.read_text(encoding="utf-8")
        names.update(re.findall(r'^(?:variable|output) "(\w+)"', text, re.MULTILINE))
    return names


def documented(directory):
    """Names in the first column of the README's tables; one row may hold several."""
    names = set()
    for line in (directory / "README.md").read_text(encoding="utf-8").splitlines():
        if line.startswith("| `"):
            names.update(re.findall(r"`(\w+)`", line.split("|")[1]))
    return names


class TerraformReadmeTests(unittest.TestCase):
    def test_directories_are_found(self):
        self.assertIn(ROOT / "terraform/modules/common/edge-cloud-init", DIRECTORIES)
        self.assertIn(ROOT / "terraform/blueprints/aws-vm-fleet", DIRECTORIES)
        # This module declares its inputs and outputs in main.tf.
        self.assertIn(ROOT / "terraform/modules/aws/dns", DIRECTORIES)
        self.assertIn("zone_id", declared(ROOT / "terraform/modules/aws/dns"))

    def test_readme_names_every_input_and_output(self):
        for directory in DIRECTORIES:
            with self.subTest(directory=str(directory.relative_to(ROOT))):
                self.assertTrue((directory / "README.md").is_file(), "README.md is missing")
                self.assertEqual([], sorted(declared(directory) - documented(directory)))

    def test_blueprints_list_operator_permissions(self):
        for directory in DIRECTORIES:
            if directory.parent.name != "blueprints":
                continue
            with self.subTest(directory=str(directory.relative_to(ROOT))):
                text = (directory / "README.md").read_text(encoding="utf-8")
                self.assertIn("\n## Operator permissions\n", text)


if __name__ == "__main__":
    unittest.main()
