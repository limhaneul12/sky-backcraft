"""Deterministic contract-parity guard across skill trees, docs, and Rust MCP exposure."""

from importlib.util import module_from_spec, spec_from_file_location
import json
from pathlib import Path
import re
import sys
import unittest


REPOSITORY = Path(__file__).resolve().parents[3]
SKILL_NAMES = (
    "backcraft-connect",
    "backcraft-experiment",
    "backcraft-maintenance",
    "backcraft-research",
    "backcraft-results",
)
MIRRORED_DOCS = (
    "mcp_guide/live-trading-mcp.md",
    "operator/operator-guide.md",
    "mcp_guide/realtime-feeds.md",
    "operator/data-dictionary.md",
    "operator/json-review.md",
)

SKILL_BACKCRAFT_ROOT = REPOSITORY / "skill_backcraft"
AGENTS_SKILLS_ROOT = REPOSITORY / ".agents/skills"
MARKETPLACE_ROOT = REPOSITORY / "plugin-marketplace"
PLUGIN_ROOT = MARKETPLACE_ROOT / "plugins/sky-backcraft"
PLUGIN_SKILLS_ROOT = PLUGIN_ROOT / "skills"
PLUGIN_DOCS_ROOT = PLUGIN_ROOT / "references/docs"
DOCS_ROOT = REPOSITORY / "docs"
MCP_RUST_SOURCE = REPOSITORY / "crates/backcraft-interface/src/mcp.rs"
LANE_RUST_SOURCE = REPOSITORY / "crates/backcraft-interface/src/mcp/cli_exposure_tests.rs"
# Shared reference folder beside the skills (not a skill): the CLI.md index, <tool>.md pages, schema/.
CLI_PAGES_ROOT = SKILL_BACKCRAFT_ROOT / "cli_skill_guide"
CLI_MANUAL = CLI_PAGES_ROOT / "CLI.md"
PACKAGE_PLUGIN_SCRIPT = REPOSITORY / "scripts/python/package-plugin.py"

MARKDOWN_LINK_RE = re.compile(r"\[[^\]]*\]\(([^)]+)\)")
CLI_ONLY_ARRAY_RE = re.compile(
    r"const\s+CLI_ONLY_TOOL_NAMES:\s*&\[&str\]\s*=\s*&\[(?P<body>[^\]]+)\];",
    re.DOTALL,
)
CLI_PAGE_LINK_RE = re.compile(r"\]\(\.\./cli_skill_guide/([a-z0-9_]+)\.md(?:#[^)]*)?\)")
BACKCRAFT_CALL_RE = re.compile(r"backcraft call ([a-z0-9_]+)")
MCP_LABEL_RE = re.compile(r"\bMCP\s+`([a-z0-9_]+)`")
STALE_PRE_10P0_PATTERNS = (
    re.compile(r"Even when a client asks\s+for omitted scope,\s*`mcp`,\s*or\s*`mcp trading:read`", re.IGNORECASE),
    re.compile(r"Even if the client\s+requests only\s*`mcp`,\s*the approval screen", re.IGNORECASE),
    re.compile(r"client's\s+`mcp`\s+request still\s+leads to the full financial consent", re.IGNORECASE),
)
STALE_MOCK_START_RE = re.compile(
    r"automation_session_write[^\n]{0,120}(?:mode\s*[:=]\s*[\"']?MOCK[\"']?)",
    re.IGNORECASE,
)


def _normalize_skill_links(text: str, *, docs_prefix: str, scripts_prefix: str, guide_prefix: str) -> str:
    """Normalize only intentional depth-dependent doc/script/CLI-skill-guide relative link prefixes."""
    return (
        text.replace(f"]({guide_prefix}", "](<GUIDE>/")
        .replace(f"]({docs_prefix}", "](<DOCS>/")
        .replace(f"]({scripts_prefix}", "](<SCRIPTS>/")
    )


def _parse_rust_cli_only_tools() -> tuple[str, ...]:
    """Read authoritative CLI_ONLY_TOOL_NAMES directly from Rust MCP source."""
    source = MCP_RUST_SOURCE.read_text(encoding="utf-8")
    match = CLI_ONLY_ARRAY_RE.search(source)
    if match is None:
        raise AssertionError("CLI_ONLY_TOOL_NAMES not found in crates/backcraft-interface/src/mcp.rs")
    return tuple(re.findall(r'"([a-z0-9_]+)"', match.group("body")))


def _parse_rust_lane(const_name: str) -> frozenset[str]:
    """Read a literal lane list (MCP_TOOLS, CLI_TOOLS) from the Rust exposure tests."""
    source = LANE_RUST_SOURCE.read_text(encoding="utf-8")
    match = re.search(rf"const\s+{const_name}:\s*&\[&str\]\s*=\s*&\[(?P<body>[^\]]+)\];", source)
    if match is None:
        raise AssertionError(f"{const_name} not found in {LANE_RUST_SOURCE.relative_to(REPOSITORY)}")
    return frozenset(re.findall(r'"([a-z0-9_]+)"', match.group("body")))


def _relative_markdown_links(markdown_path: Path) -> list[str]:
    """Return local relative link targets from a markdown file."""
    links: list[str] = []
    for target in MARKDOWN_LINK_RE.findall(markdown_path.read_text(encoding="utf-8")):
        if "://" in target or target.startswith("#"):
            continue
        links.append(target.split("#", 1)[0])
    return links


def _assert_set_window_invariants(test_case: unittest.TestCase, text: str, label: str) -> None:
    """Assert complete set_window boundary, timestamp, stop-loss, and expiry contract."""
    lower = text.lower()
    test_case.assertIn("set_window", text, label)
    test_case.assertIn("active_from", text, label)
    test_case.assertIn("active_until", text, label)
    test_case.assertIn("hard_stop_loss_bps", text, label)
    test_case.assertIn("OUTSIDE_ACTIVE_WINDOW", text, label)
    test_case.assertRegex(lower, r"replaces\s+\*{0,2}both", label)
    test_case.assertRegex(lower, r"whole-second\s+utc", label)
    test_case.assertIn("active_from < active_until", text, label)
    test_case.assertIn("active_until > now", text, label)
    test_case.assertRegex(lower, r"never\s+force-sold", label)
    test_case.assertRegex(lower, r"risk-reducing\s+exits", label)


def _assert_read_only_oauth_invariants(test_case: unittest.TestCase, text: str, label: str) -> None:
    """Assert the owner-approval contract: any valid scope resolves to full control; refresh never opens the send switch."""
    lower = text.lower()
    test_case.assertIn("mcp trading:read", text, label)
    test_case.assertIn("SCOPED_OAUTH_TRADING_READ_AND_CONTROL", text, label)
    test_case.assertRegex(lower, r"(?:every|any)\s+valid", label)
    test_case.assertRegex(lower, r"refresh", label)
    for stale in STALE_PRE_10P0_PATTERNS:
        test_case.assertIsNone(stale.search(text), f"{label} contains stale pre-10-P0 claim: {stale.pattern}")


def _load_package_plugin_module():
    """Import scripts/python/package-plugin.py without running its CLI entrypoint."""
    scripts_dir = str(PACKAGE_PLUGIN_SCRIPT.parent)
    if scripts_dir not in sys.path:
        sys.path.insert(0, scripts_dir)
    spec = spec_from_file_location("sky_backcraft_package_plugin", PACKAGE_PLUGIN_SCRIPT)
    if spec is None or spec.loader is None:
        raise AssertionError(f"cannot load module spec from {PACKAGE_PLUGIN_SCRIPT}")
    module = module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _assert_no_mock_start_recipe(test_case: unittest.TestCase, text: str, label: str) -> None:
    """Assert no automation_session_write MOCK start example remains."""
    test_case.assertIsNone(
        STALE_MOCK_START_RE.search(text),
        f"{label} contains stale automation_session_write MOCK start recipe",
    )


class SkillContractSyncTests(unittest.TestCase):
    """Verify skill trees, mirrored docs, and Rust exposure invariants stay synchronized."""

    def test_canonical_skills_cover_rust_cli_only_tools_and_safety_invariants(self) -> None:
        cli_only_tools = _parse_rust_cli_only_tools()
        self.assertGreater(len(cli_only_tools), 0)
        mcp_lane = _parse_rust_lane("MCP_TOOLS")
        cli_lane = _parse_rust_lane("CLI_TOOLS")
        self.assertEqual(len(mcp_lane), 14)
        self.assertFalse(mcp_lane & cli_lane, "MCP and CLI lanes must be disjoint")
        self.assertTrue(set(cli_only_tools) <= cli_lane)
        self.assertTrue(CLI_MANUAL.is_file(), "skill_backcraft/cli_skill_guide/CLI.md is the tracked CLI user manual")

        linked_cli_pages: set[str] = set()
        for skill in SKILL_NAMES:
            skill_dir = SKILL_BACKCRAFT_ROOT / skill
            skill_md = skill_dir / "SKILL.md"
            self.assertTrue(skill_md.is_file(), f"missing {skill_md}")
            body = skill_md.read_text(encoding="utf-8")

            # Universal capability, CLI separation, secret-free handoff, and idempotency checks.
            self.assertIn("lab_status", body, skill)
            self.assertIn("backcraft tools", body, skill)
            self.assertIn("backcraft tool-schema", body, skill)
            self.assertIn("backcraft call", body, skill)
            self.assertIn("request_id", body, skill)
            self.assertRegex(
                body.lower(),
                r"never.{0,30}include\s+trading\s+tokens,\s+upbit\s+api\s+keys,\s+or\s+owner\s+approval\s+codes",
                skill,
            )
            _assert_no_mock_start_recipe(self, body, f"skill_backcraft/{skill}/SKILL.md")

            # CLI detail lives in cli_skill_guide/<tool>.md; skill references hold only MCP-tool pages.
            references_dir = skill_dir / "references"
            if references_dir.is_dir():
                for ref_file in references_dir.iterdir():
                    if ref_file.name == ".DS_Store":
                        continue
                    self.assertRegex(ref_file.name, r"^mcp-[a-z0-9_]+\.md$", str(ref_file))
                    tool_name = ref_file.stem.removeprefix("mcp-")
                    self.assertIn(tool_name, mcp_lane, f"{ref_file} documents a non-MCP tool")
                    _assert_no_mock_start_recipe(
                        self,
                        ref_file.read_text(encoding="utf-8"),
                        str(ref_file.relative_to(REPOSITORY)),
                    )

            # Every linked CLI page is a CLI-lane tool with an existing cli_skill_guide/<tool>.md page.
            for tool_name in CLI_PAGE_LINK_RE.findall(body):
                self.assertIn(tool_name, cli_lane, f"{skill} links cli_skill_guide/{tool_name}.md for a non-CLI tool")
                self.assertTrue(
                    (CLI_PAGES_ROOT / f"{tool_name}.md").is_file(), f"{skill}: missing cli_skill_guide/{tool_name}.md")
                linked_cli_pages.add(tool_name)
            # A skill never presents a CLI-lane tool as an MCP tool, or the reverse.
            for tool_name in BACKCRAFT_CALL_RE.findall(body):
                self.assertNotIn(tool_name, mcp_lane, f"{skill} runs MCP tool {tool_name} through the CLI")
            for tool_name in MCP_LABEL_RE.findall(body):
                self.assertNotIn(tool_name, cli_lane, f"{skill} presents CLI tool {tool_name} as MCP")

            # Validate link targets inside skill_backcraft (docs links checked when docs/ is present; the Docker CI context excludes it).
            for target in _relative_markdown_links(skill_md):
                resolved = (skill_md.parent / target).resolve()
                if target.startswith("../../docs/") and not (DOCS_ROOT / "mcp_guide/live-trading-mcp.md").is_file():
                    continue
                self.assertTrue(resolved.is_file(), f"broken link in {skill_md}: {target}")

        missing = set(cli_only_tools) - linked_cli_pages
        self.assertFalse(
            missing, f"authoring/maintenance tools without a linked cli_skill_guide/<tool>.md page: {sorted(missing)}")

        # Skill-specific contracts: backcraft-connect + Stages A-D (01-10) across all 5 canonical skills.
        connect_body = (SKILL_BACKCRAFT_ROOT / "backcraft-connect/SKILL.md").read_text(encoding="utf-8")
        _assert_read_only_oauth_invariants(self, connect_body, "backcraft-connect")
        _assert_set_window_invariants(self, connect_body, "backcraft-connect")
        for tool in cli_only_tools:
            self.assertIn(f"`{tool}`", connect_body, f"backcraft-connect missing CLI-only tool {tool}")
        for required_token in (
            "realtime_status.caller.private_api",
            "FEED_GAP",
            "PROVIDER_GAP",
            "protection_availability",
            "protection_watch.py",
            "receipt_sequence",
            'automation_session_query(action="period_review")',
            'automation_session_query(action="trade_episodes")',
            'automation_session_query(action="daily_settlement")',
            "UNKNOWN_INTRABAR_RESOLUTION",
            "ALEXANDRIA_RECEIPT_PRE_V31_DIGEST_BOUNDARY",
            "automation_adoption_write",
            "automation_capital_write",
            "ENFORCE_LIVE_APPROVAL",
            "APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED",
            "unattributed_legacy_session",
            "execution_constraints",
        ):
            self.assertIn(required_token, connect_body, f"backcraft-connect missing {required_token}")

        experiment_body = (SKILL_BACKCRAFT_ROOT / "backcraft-experiment/SKILL.md").read_text(encoding="utf-8")
        _assert_read_only_oauth_invariants(self, experiment_body, "backcraft-experiment")
        _assert_set_window_invariants(self, experiment_body, "backcraft-experiment")
        self.assertIn("paper_session_write", experiment_body)
        self.assertIn("paper_review_query", experiment_body)
        self.assertIn("FEED_GAP", experiment_body)
        self.assertIn("PROVIDER_GAP", experiment_body)
        self.assertIn("protection_availability", experiment_body)
        self.assertIn("protection_watch.py", experiment_body)
        self.assertIn("receipt_sequence", experiment_body)
        self.assertIn("automation_adoption_write", experiment_body)
        self.assertIn("automation_capital_write", experiment_body)
        self.assertIn("ENFORCE_LIVE_APPROVAL", experiment_body)
        self.assertIn("APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED", experiment_body)

        research_body = (SKILL_BACKCRAFT_ROOT / "backcraft-research/SKILL.md").read_text(encoding="utf-8")
        self.assertIn("assumptions_provenance", research_body)
        self.assertIn("eliminated_candidates", research_body)
        self.assertIn("execution_constraints", research_body)

        results_body = (SKILL_BACKCRAFT_ROOT / "backcraft-results/SKILL.md").read_text(encoding="utf-8")
        _assert_read_only_oauth_invariants(self, results_body, "backcraft-results")
        _assert_set_window_invariants(self, results_body, "backcraft-results")
        self.assertIn('automation_session_query(action="period_review")', results_body)
        self.assertIn('automation_session_query(action="trade_episodes")', results_body)
        self.assertIn('automation_session_query(action="daily_settlement")', results_body)
        self.assertIn("UNKNOWN_INTRABAR_RESOLUTION", results_body)
        self.assertIn("ALEXANDRIA_RECEIPT_PRE_V31_DIGEST_BOUNDARY", results_body)
        self.assertIn("daily_debrief_receipt", results_body)
        self.assertIn("protection_availability", results_body)
        self.assertIn("protection_watch.py", results_body)
        self.assertIn("receipt_sequence", results_body)
        self.assertIn("FEED_GAP", results_body)
        self.assertIn("PROVIDER_GAP", results_body)
        self.assertIn("execution_constraints", results_body)
        self.assertIn("automation_adoption_write", results_body)
        self.assertIn("automation_capital_write", results_body)
        self.assertIn("approval_check", results_body)
        self.assertIn("session_capital", results_body)
        self.assertIn("unattributed_legacy_session", results_body)
        self.assertIn("50,000-fact", results_body)
        self.assertIn("32 MiB", results_body)

    def test_agents_skill_tree_matches_canonical_skill_backcraft(self) -> None:
        if not AGENTS_SKILLS_ROOT.is_dir():
            self.skipTest(".agents/skills is locally provisioned and excluded from clean checkouts")

        for skill in SKILL_NAMES:
            canonical_dir = SKILL_BACKCRAFT_ROOT / skill
            agents_dir = AGENTS_SKILLS_ROOT / skill
            self.assertTrue(agents_dir.is_dir(), f"missing {agents_dir}")

            canonical_md = canonical_dir / "SKILL.md"
            agents_md = agents_dir / "SKILL.md"
            self.assertTrue(agents_md.is_file(), f"missing {agents_md}")

            self.assertEqual(
                _normalize_skill_links(
                    canonical_md.read_text(encoding="utf-8"),
                    docs_prefix="../../docs/",
                    scripts_prefix="../../scripts/",
                    guide_prefix="../cli_skill_guide/",
                ),
                _normalize_skill_links(
                    agents_md.read_text(encoding="utf-8"),
                    docs_prefix="../../../docs/",
                    scripts_prefix="../../../scripts/",
                    guide_prefix="../../../skill_backcraft/cli_skill_guide/",
                ),
                f".agents/skills/{skill}/SKILL.md drifted from skill_backcraft/{skill}/SKILL.md",
            )

            # Subfiles (openai.yaml and references/*.md) must be byte-for-byte identical.
            canonical_subs = sorted(
                p.relative_to(canonical_dir).as_posix()
                for p in canonical_dir.rglob("*")
                if p.is_file() and p.name not in {"SKILL.md", ".DS_Store"}
            )
            agents_subs = sorted(
                p.relative_to(agents_dir).as_posix()
                for p in agents_dir.rglob("*")
                if p.is_file() and p.name not in {"SKILL.md", ".DS_Store"}
            )
            self.assertEqual(canonical_subs, agents_subs, f"subfile list mismatch in {skill}")
            for rel in canonical_subs:
                self.assertEqual(
                    (canonical_dir / rel).read_bytes(),
                    (agents_dir / rel).read_bytes(),
                    f".agents/skills/{skill}/{rel} drifted from skill_backcraft/{skill}/{rel}",
                )

            # Every relative link in .agents/skills must resolve to a real file.
            for md in agents_dir.rglob("*.md"):
                for target in _relative_markdown_links(md):
                    resolved = (md.parent / target).resolve()
                    self.assertTrue(resolved.is_file(), f"broken link in {md}: {target}")

    def test_plugin_marketplace_skills_and_connect_match_canonical_contract(self) -> None:
        if not PLUGIN_ROOT.is_dir():
            self.skipTest("plugin-marketplace is locally provisioned and excluded from clean checkouts")

        for skill in SKILL_NAMES:
            canonical_dir = SKILL_BACKCRAFT_ROOT / skill
            plugin_dir = PLUGIN_SKILLS_ROOT / skill
            self.assertTrue(plugin_dir.is_dir(), f"missing {plugin_dir}")

            canonical_md = canonical_dir / "SKILL.md"
            plugin_md = plugin_dir / "SKILL.md"
            self.assertTrue(plugin_md.is_file(), f"missing {plugin_md}")

            self.assertEqual(
                _normalize_skill_links(
                    canonical_md.read_text(encoding="utf-8"),
                    docs_prefix="../../docs/",
                    scripts_prefix="../../scripts/",
                    guide_prefix="../cli_skill_guide/",
                ),
                _normalize_skill_links(
                    plugin_md.read_text(encoding="utf-8"),
                    docs_prefix="../../references/docs/",
                    scripts_prefix="../../references/scripts/",
                    guide_prefix="../../references/skill_backcraft/cli_skill_guide/",
                ),
                f"plugin-marketplace/{skill}/SKILL.md drifted from skill_backcraft/{skill}/SKILL.md",
            )

            canonical_subs = sorted(
                p.relative_to(canonical_dir).as_posix()
                for p in canonical_dir.rglob("*")
                if p.is_file() and p.name not in {"SKILL.md", ".DS_Store"}
            )
            plugin_subs = sorted(
                p.relative_to(plugin_dir).as_posix()
                for p in plugin_dir.rglob("*")
                if p.is_file() and p.name not in {"SKILL.md", ".DS_Store"}
            )
            self.assertEqual(canonical_subs, plugin_subs, f"subfile list mismatch in plugin {skill}")
            for rel in canonical_subs:
                self.assertEqual(
                    (canonical_dir / rel).read_bytes(),
                    (plugin_dir / rel).read_bytes(),
                    f"plugin-marketplace/{skill}/{rel} drifted from skill_backcraft/{skill}/{rel}",
                )

            for md in plugin_dir.rglob("*.md"):
                for target in _relative_markdown_links(md):
                    resolved = (md.parent / target).resolve()
                    self.assertTrue(resolved.is_relative_to(PLUGIN_ROOT.resolve()), f"link escapes plugin: {md} -> {target}")
                    self.assertTrue(resolved.is_file(), f"broken link in {md}: {target}")

    def test_operational_docs_and_marketplace_mirrors_stay_identical_and_accurate(self) -> None:
        live_doc = DOCS_ROOT / "mcp_guide/live-trading-mcp.md"
        if not live_doc.is_file():
            self.skipTest("docs/ is excluded from the Docker CI context")

        live_body = live_doc.read_text(encoding="utf-8")
        _assert_read_only_oauth_invariants(self, live_body, "docs/mcp_guide/live-trading-mcp.md")
        _assert_set_window_invariants(self, live_body, "docs/mcp_guide/live-trading-mcp.md")
        _assert_no_mock_start_recipe(self, live_body, "docs/mcp_guide/live-trading-mcp.md")
        self.assertIn("period_review", live_body)
        self.assertIn("trade_episodes", live_body)
        self.assertIn("daily_settlement", live_body)
        self.assertIn("daily_debrief_receipt", live_body)
        self.assertIn("UNKNOWN_INTRABAR_RESOLUTION", live_body)
        self.assertIn("ALEXANDRIA_RECEIPT_PRE_V31_DIGEST_BOUNDARY", live_body)
        self.assertIn("automation_adoption_write", live_body)
        self.assertIn("automation_capital_write", live_body)
        self.assertIn("ENFORCE_LIVE_APPROVAL", live_body)
        self.assertIn("APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED", live_body)
        self.assertIn("unattributed_legacy_session", live_body)
        self.assertIn("paper_session_write", live_body)
        self.assertIn("paper_review_query", live_body)

        operator_doc = DOCS_ROOT / "operator/operator-guide.md"
        self.assertTrue(operator_doc.is_file())
        operator_body = operator_doc.read_text(encoding="utf-8")
        self.assertIn("lab_status.cli_only_tools", operator_body)
        self.assertIn("daily_debrief_receipt", operator_body)
        self.assertIn("automation_adoption_write", operator_body)
        self.assertIn("automation_capital_write", operator_body)
        self.assertNotIn("--public-no-auth", operator_body)
        self.assertNotIn("\n- `evidence_register`\n", operator_body)

        strategy_doc = DOCS_ROOT / "operator/strategy-automation.md"
        if strategy_doc.is_file():
            strategy_body = strategy_doc.read_text(encoding="utf-8")
            self.assertIn("SCOPED_OAUTH_TRADING_READ", strategy_body)
            self.assertIn("set_window", strategy_body)
            self.assertIn("OUTSIDE_ACTIVE_WINDOW", strategy_body)
            self.assertIn("trade_episodes", strategy_body)
            self.assertIn("daily_settlement", strategy_body)
            self.assertIn("daily_debrief_receipt", strategy_body)
            self.assertIn("automation_adoption_write", strategy_body)
            self.assertIn("automation_capital_write", strategy_body)
            self.assertIn("paper_session_write", strategy_body)
            _assert_no_mock_start_recipe(self, strategy_body, "docs/operator/strategy-automation.md")

        if PLUGIN_DOCS_ROOT.is_dir():
            for doc_name in MIRRORED_DOCS:
                source = DOCS_ROOT / doc_name
                mirror = PLUGIN_DOCS_ROOT / doc_name
                if source.is_file() and mirror.is_file():
                    self.assertEqual(
                        source.read_bytes(),
                        mirror.read_bytes(),
                        f"plugin-marketplace/references/docs/{doc_name} drifted from docs/{doc_name}",
                    )

    def test_package_plugin_templates_match_connect_and_marketplace_readme(self) -> None:
        package_plugin = _load_package_plugin_module()
        self.assertEqual(
            set(package_plugin.SKILLS),
            set(SKILL_NAMES),
            "package-plugin.py SKILLS must match all 5 canonical skills including backcraft-connect",
        )
        self.assertFalse(
            hasattr(package_plugin, "BACKCRAFT_CONNECT_SKILL_MD"),
            "package-plugin.py must source backcraft-connect from skill_backcraft/ instead of duplicating it",
        )
        readme_template: str = package_plugin.render_marketplace_readme(
            Path("/example/plugin-marketplace"),
            "https://example.invalid/mcp",
        )

        _assert_read_only_oauth_invariants(self, readme_template, "package-plugin.py:README.md")
        _assert_no_mock_start_recipe(self, readme_template, "package-plugin.py:README.md")
        self.assertIn("set_window", readme_template)
        self.assertIn("period_review", readme_template)
        self.assertIn("trade_episodes", readme_template)
        self.assertIn("daily_settlement", readme_template)
        self.assertIn("daily_debrief_receipt", readme_template)
        self.assertIn("automation_adoption_write", readme_template)
        self.assertIn("automation_capital_write", readme_template)
        self.assertIn("paper_session_write", readme_template)
        self.assertIn("paper_review_query", readme_template)

        # When local plugin-marketplace is provisioned, enforce exact parity with generated outputs.
        if PLUGIN_ROOT.is_dir():
            readme_path = MARKETPLACE_ROOT / "README.md"
            mcp_json_path = PLUGIN_ROOT / "mcp.json"
            self.assertTrue(readme_path.is_file(), f"missing {readme_path}")
            self.assertTrue(mcp_json_path.is_file(), f"missing {mcp_json_path}")
            mcp_url = json.loads(mcp_json_path.read_text(encoding="utf-8"))["mcpServers"]["sky-backcraft"]["url"]
            expected_readme = package_plugin.render_marketplace_readme(MARKETPLACE_ROOT.resolve(), mcp_url)
            self.assertEqual(
                readme_path.read_text(encoding="utf-8"),
                expected_readme,
                "plugin-marketplace/README.md drifted from package-plugin.py",
            )


if __name__ == "__main__":
    unittest.main()
