# SPDX-License-Identifier: MIT
# See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

"""Contract checks for the Python-to-Rust plugin porting skill."""

from __future__ import annotations

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SKILL_DIR = ROOT / "optional-skills/software-development/python-to-rust-plugin-port"
SKILL = SKILL_DIR / "SKILL.md"
TEMPLATE = SKILL_DIR / "references/rust-plugin-template.rs"
CHECKLIST = SKILL_DIR / "references/porting-checklist.md"
DOCS = ROOT / "website/docs/user-guide/skills/optional/software-development/software-development-python-to-rust-plugin-port.md"


class PythonToRustPluginPortSkillTests(unittest.TestCase):
    def test_skill_contract_and_supporting_files(self) -> None:
        text = SKILL.read_text(encoding="utf-8")
        self.assertTrue(text.startswith("---\n"))
        frontmatter, body = text[4:].split("\n---\n", 1)
        self.assertTrue(body.strip())
        for field in ("name", "description", "version", "author", "license", "platforms"):
            self.assertRegex(frontmatter, rf"(?m)^{field}:")
        name = re.search(r"(?m)^name:\s*([^\s]+)\s*$", frontmatter)
        self.assertIsNotNone(name)
        self.assertEqual(name.group(1), SKILL_DIR.name)
        description = re.search(r'(?m)^description:\s*"([^"]+)"\s*$', frontmatter)
        self.assertIsNotNone(description)
        self.assertLessEqual(len(description.group(1)), 60)
        self.assertTrue(description.group(1).endswith("."))
        self.assertTrue(TEMPLATE.is_file())
        self.assertTrue(CHECKLIST.is_file())
        template = TEMPLATE.read_text(encoding="utf-8")
        self.assertIn("impl Plugin for ExamplePlugin", template)
        self.assertIn("impl ToolHandler for ExampleTool", template)
        self.assertIn("pub fn example_plugin_manager() -> PluginManager", template)
        self.assertIn("ToolError::InvalidParams", template)

    def test_generated_docs_are_discoverable(self) -> None:
        self.assertTrue(DOCS.is_file())
        docs = DOCS.read_text(encoding="utf-8")
        self.assertIn("python-to-rust-plugin-port", docs)
        catalog = (ROOT / "website/docs/reference/optional-skills-catalog.md").read_text(
            encoding="utf-8"
        )
        self.assertIn("python-to-rust-plugin-port", catalog)


if __name__ == "__main__":
    unittest.main()
