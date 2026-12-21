import json
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path


REPOSITORY = Path(__file__).resolve().parents[3]
CLI_ONLY_TOOLS = (
    "collection_schedule", "daily_debrief_receipt", "paper_review_query",
    "paper_session_write", "plan_backtest", "policy_write",
    "portfolio_backtest", "preflight_backtest", "research_suite",
    "resource_delete_preview", "resource_hard_delete", "storage_maintenance",
)


def supply_test_references(root):
    """Use the real private docs when provisioned, otherwise a portable fixture."""
    docs = REPOSITORY / "docs"
    if docs.is_dir() and any(p.name not in {"research-automation.md", ".DS_Store"} for p in docs.iterdir()):
        shutil.copytree(docs, root / "docs")
        return

    # Only operational docs are private. The real skills, CLI skill guide (tracked
    # under skill_backcraft/), scripts, link rewriting and ZIP checks must run even in a clean checkout.
    targets = {
        "live-trading-mcp.md", "realtime-feeds.md",
        "recorded-decisions-and-input-lifetime-2026-10-24.md",
    }
    for skill in (root / "skill_backcraft").glob("*/SKILL.md"):
        targets.update(re.findall(r"\]\(\.\./\.\./docs/([^)#]+)", skill.read_text()))
    for relative in targets:
        target = (root / "docs" / relative).resolve()
        if not target.is_relative_to(root.resolve() / "docs"):
            raise ValueError("fixture reference escapes docs")
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text("{}\n" if target.suffix == ".json" else "# Fixture\n")


class PackagePluginTest(unittest.TestCase):
    def test_skills_and_cli_manual_are_packaged_with_contained_links(self):
        with tempfile.TemporaryDirectory(prefix="package-plugin-test-") as temporary:
            root = Path(temporary)
            (root / "scripts").mkdir()
            shutil.copytree(REPOSITORY / "scripts/python", root / "scripts/python",
                            ignore=shutil.ignore_patterns("__pycache__", "tests"))
            shutil.copytree(REPOSITORY / "skill_backcraft", root / "skill_backcraft")
            supply_test_references(root)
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
            plugin = "plugin-marketplace/plugins/sky-backcraft"
            skills = f"{plugin}/skills"
            guide = f"{plugin}/references/skill_backcraft/cli_skill_guide"
            self.assertIn(f"{guide}/CLI.md", names)
            for tool in CLI_ONLY_TOOLS:
                self.assertIn(f"{guide}/{tool}.md", names)
                self.assertIn(f"{guide}/schema/tools/{tool}.json", names)
                self.assertIn(f"`{tool}`", connect)
            self.assertFalse([name for name in names if "/references/cli-" in name])
            # The guide is a shared reference folder, never a skill.
            self.assertFalse([name for name in names if name.startswith(f"{skills}/cli_skill_guide/")])
            self.assertIn("](../../references/skill_backcraft/cli_skill_guide/CLI.md)", connect)
            self.assertNotIn("](../cli_skill_guide/", connect)
            self.assertIn("backcraft call <tool>", connect)
            self.assertNotIn("`evaluations`", connect)
            self.assertIn(f"{skills}/backcraft-connect/agents/openai.yaml", names)
            receipt = json.loads((root / "evidence/package-receipt.json").read_text())
            self.assertEqual(receipt["skill_count"], 5)
            self.assertTrue(all(not key.startswith(".agents/") for key in receipt["source_hashes"]))


if __name__ == "__main__":
    unittest.main()
