import json
import shutil
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path


REPOSITORY = Path(__file__).resolve().parents[3]
CLI_ONLY_TOOLS = (
    "policy_write", "research_suite", "preflight_backtest", "plan_backtest",
    "storage_maintenance", "portfolio_backtest", "paper_review_query",
    "paper_session_write", "resource_hard_delete", "resource_delete_preview",
    "collection_schedule",
)


class PackagePluginTest(unittest.TestCase):
    def test_skills_and_cli_references_are_packaged_with_contained_links(self):
        with tempfile.TemporaryDirectory(prefix="package-plugin-test-") as temporary:
            root = Path(temporary)
            (root / "scripts").mkdir()
            shutil.copytree(REPOSITORY / "scripts/python", root / "scripts/python",
                            ignore=shutil.ignore_patterns("__pycache__", "tests"))
            shutil.copytree(REPOSITORY / "skill_backcraft", root / "skill_backcraft")
            shutil.copytree(REPOSITORY / "docs", root / "docs")
            archive = root / "out/plugin.zip"
            subprocess.run(
                [sys.executable, "-B", str(root / "scripts/python/package-plugin.py"),
                 "--mcp-url", "https://example.invalid/mcp",
                 "--output", str(archive), "--evidence", str(root / "evidence")],
                cwd=root, check=True, capture_output=True, text=True,
            )
            with zipfile.ZipFile(archive) as packaged:
                names = set(packaged.namelist())
                connect = packaged.read(
                    "plugin-marketplace/plugins/sky-backcraft/skills/backcraft-connect/SKILL.md").decode()
            skills = "plugin-marketplace/plugins/sky-backcraft/skills"
            for tool in CLI_ONLY_TOOLS:
                matches = [name for name in names if name.startswith(skills)
                           and name.endswith(f"/references/cli-{tool}.md")]
                self.assertEqual(len(matches), 1, tool)
                self.assertIn(f"`{tool}`", connect)
            self.assertIn("backcraft call <tool>", connect)
            self.assertNotIn("`evaluations`", connect)
            receipt = json.loads((root / "evidence/package-receipt.json").read_text())
            self.assertTrue(all(not key.startswith(".agents/") for key in receipt["source_hashes"]))


if __name__ == "__main__":
    unittest.main()
