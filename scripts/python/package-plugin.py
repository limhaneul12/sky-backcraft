#!/usr/bin/env python3
"""Build a private, self-contained Codex marketplace from Backcraft workflows."""

import argparse
import hashlib
import json
import re
import os
import shutil
import tempfile
from pathlib import Path
from urllib.parse import urlsplit
from zipfile import ZIP_DEFLATED, ZipFile

from dist_outputs import CANONICAL_DIST, PLUGIN_NAME, publish_outputs, validate_output_directory


ROOT = Path(__file__).resolve().parents[2]
SKILL_ROOT = ROOT / "skill_backcraft"
SKILLS = (
    "backcraft-connect",
    "backcraft-experiment",
    "backcraft-research",
    "backcraft-results",
    "backcraft-maintenance",
)
LINK = re.compile(r"\[[^\]]*\]\(([^)]+)\)")
# Shared reference folder beside the skills, not a skill: no SKILL.md, never in SKILLS.
CLI_GUIDE = SKILL_ROOT / "cli_skill_guide"
CLI_MANUAL = CLI_GUIDE / "CLI.md"


def in_reference_boundary(target):
    """Operational docs and the CLI skill guide (CLI.md, <tool>.md, linked schema) are the only packaged references."""
    return target.is_relative_to(ROOT / "docs") or target.is_relative_to(CLI_GUIDE)


def render_marketplace_readme(marketplace: Path, mcp_url: str) -> str:
    """Render plugin-marketplace/README.md with exact 10-P0 OAuth and window contracts."""
    return f"""# Sky Backcraft local plugin marketplace

4 skills + 1 connection guide skill + the existing OAuth MCP bundled as one plugin.
Personal local package. It contains private operational material, so do not upload or distribute it publicly.
It does not contain API keys, .env, user DBs, ledgers, private Harness or auto-run hooks.

Register the marketplace and install the plugin with the official Codex CLI:

```sh
codex plugin marketplace add '{marketplace}'
codex plugin add sky-backcraft@sky-backcraft-local
codex plugin list --available --marketplace sky-backcraft-local --json
```

A local folder needs no Git ref or sparse path. Installing Sky Backcraft from 'Sky Backcraft Local'
registers the skills and MCP settings together. Connecting still requires the existing
OAuth authentication. The backend is the server the existing macOS app runs.
The plugin does not start a separate DB owner/server.

Configured MCP: `{mcp_url}`. OAuth is negotiated through the server's discovery metadata.
For the operator approval code use 'OAuth 로그인 코드 복사' in the app menu,
and enter it only on the approval page. Do not store keys, codes or tokens in chat or the package.
Host install, OAuth completion and an authenticated tool call must each be verified.
The package build receipt proves only file validation; check the separate verification receipt for the actual connection result.

On a server with the financial MCP setting on, every valid OAuth request (`mcp`, `mcp trading:read` or
`mcp trading:read trading:control`) resolves to full control (`SCOPED_OAUTH_TRADING_READ_AND_CONTROL`) once the owner
approves, and completing PKCE enables the managed send switch; refresh rotation never does. Approve a connection only
when full control is intended.
A new server starts with order sending OFF; a server with financial MCP off lists only `realtime_status` on MCP (research and results run through the `backcraft` CLI). Installing the package
alone does not start a login or orders. `MOCK` automation start is retired (real-time paper trading uses CLI
`paper_session_write`/`paper_review_query`).
For the contract of `start`/`pause`/`resume`/`stop`/`set_window`, strategy adoption approvals
(`automation_adoption_write`), account/strategy capital allocations (`automation_capital_write`),
bounded `period_review`, `trade_episodes`, `daily_settlement`, server-owner `daily_debrief_receipt`,
real fill records, and loss basis see the [trading MCP guide](plugins/sky-backcraft/references/docs/mcp_guide/live-trading-mcp.md).
Building the package does not mean replacing a running server, adding OAuth permission or enabling live trading.

Regenerate: `python3 scripts/python/package-plugin.py --mcp-url {mcp_url}`
The default output is `dist/SkyBackcraft-plugin-marketplace.zip`, replaced on the next build.
"""


def write_json(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mcp-url", required=True, help="Existing OAuth-protected MCP URL")
    parser.add_argument("--output", type=Path, default=ROOT / "dist/SkyBackcraft-plugin-marketplace.zip")
    parser.add_argument("--evidence", type=Path, default=ROOT / ".omx/evidence/plugin-package")
    args = parser.parse_args()
    if args.output.is_symlink():
        parser.error("Plugin output cannot be a symlink")
    destination = args.output.resolve()
    if destination.is_relative_to(CANONICAL_DIST):
        if destination != CANONICAL_DIST / PLUGIN_NAME:
            parser.error("Write the latest plugin directly to dist/SkyBackcraft-plugin-marketplace.zip")
        validate_output_directory(args.output.parent)
    if args.evidence.resolve().is_relative_to(CANONICAL_DIST):
        parser.error("Keep packaging evidence outside dist")
    parsed = urlsplit(args.mcp_url)
    if (parsed.scheme != "https" or not parsed.hostname or parsed.username
            or parsed.password or parsed.query or parsed.fragment):
        parser.error("Use the existing HTTPS MCP URL without credentials/query/fragment")

    marketplace = ROOT / "plugin-marketplace"
    plugin = marketplace / "plugins/sky-backcraft"
    outputs = set()
    source_hashes = {}

    def write(path, body):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(body)
        outputs.add(path)

    def json_output(path, value):
        write_json(path, value)
        outputs.add(path)

    references = {ROOT / "docs/mcp_guide/live-trading-mcp.md", ROOT / "docs/mcp_guide/realtime-feeds.md",
                  ROOT / "docs/mcp_guide/recorded-decisions-and-input-lifetime-2026-10-24.md", CLI_MANUAL}
    # The whole CLI manual ships, not only the pages a skill links; schema files ship when linked.
    references.update(CLI_GUIDE.glob("*.md"))
    for name in SKILLS:
        source = SKILL_ROOT / name / "SKILL.md"
        body = source.read_text()
        source_hashes[str(source.relative_to(ROOT))] = hashlib.sha256(source.read_bytes()).hexdigest()
        for link in LINK.findall(body):
            if link.startswith(("../../", "../cli_skill_guide/")):  # ../<skill>/ links stay in skills/
                target = (source.parent / link.split("#", 1)[0]).resolve()
                if not in_reference_boundary(target) and target != ROOT / "scripts/python/download-export.py":
                    raise ValueError(f"Unexpected support-file boundary: {link}")
                references.add(target)
        body = body.replace("../../docs/", "../../references/docs/")
        body = body.replace("../../scripts/", "../../references/scripts/")
        # References keep their repository layout under references/, so docs links into the guide resolve unchanged.
        body = body.replace("](../cli_skill_guide/", "](../../references/skill_backcraft/cli_skill_guide/")
        write(plugin / "skills" / name / "SKILL.md", body)
        ui = source.parent / "agents/openai.yaml"
        if ui.is_file():
            write(plugin / "skills" / name / "agents/openai.yaml", ui.read_text())
        # MCP-tool references travel with their skill; they link only within skills/.
        references_dir = source.parent / "references"
        if references_dir.is_dir():
            for reference in sorted(references_dir.glob("*.md")):
                if reference.is_symlink() or not reference.is_file():
                    raise ValueError(f"Missing/non-regular skill reference: {reference}")
                source_hashes[str(reference.relative_to(ROOT))] = hashlib.sha256(reference.read_bytes()).hexdigest()
                write(plugin / "skills" / name / "references" / reference.name, reference.read_text())

    # Include only the operational reference closure (docs and the CLI manual, which keep their
    # repository-relative layout under references/), never Harnesses or runtime data.
    pending = list(references)
    seen = set()
    while pending:
        source = pending.pop()
        if source in seen:
            continue
        if not source.is_file() or source.is_symlink():
            raise ValueError(f"Missing/non-regular packaged reference: {source}")
        if len(seen) >= 160 or source.stat().st_size > 2_000_000:
            raise ValueError("Operational reference closure exceeds package bounds")
        seen.add(source)
        body = source.read_text()
        relative = source.relative_to(ROOT)
        write(plugin / "references" / relative, body)
        source_hashes[str(relative)] = hashlib.sha256(source.read_bytes()).hexdigest()
        if source.suffix == ".md":
            for link in LINK.findall(body):
                if "://" in link or link.startswith("#"):
                    continue
                target = (source.parent / link.split("#", 1)[0]).resolve()
                if not in_reference_boundary(target):
                    raise ValueError(f"Operational documentation leaves docs boundary: {source}: {link}")
                pending.append(target)

    interface = {
        "displayName": "Sky Backcraft",
        "shortDescription": "Research, live trading, review",
        "longDescription": "Skills for strategy research and review (run through the backcraft CLI) plus the Sky Backcraft MCP for live trading control and fill ledgers. Owner approval grants full trading control for any valid OAuth scope.",
        "developerName": "Sky Backcraft",
        "category": "Productivity",
        "defaultPrompt": "Check the Sky Backcraft connection, then carry out the requested strategy research or result analysis.",
    }
    assert len(interface["shortDescription"]) <= 30
    json_output(plugin / "plugin.json", {
        "$schema": "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json",
        "name": "sky-backcraft", "version": "0.2.1",
        "description": "Sky Backcraft skills and existing authenticated MCP connection.",
        "author": {"name": "Sky Backcraft"},
        "extensions": {"com.openai": {"interface": interface}},
    })
    json_output(plugin / "mcp.json", {
        "$schema": "https://agent-plugins.org/schemas/1.0.0/mcp.schema.json",
        "mcpServers": {"sky-backcraft": {
            "type": "streamable-http", "url": args.mcp_url,
        }},
    })
    # Older supported Codex clients use this compatibility overlay.
    json_output(plugin / ".codex-plugin/plugin.json", {
        "name": "sky-backcraft", "version": "0.2.1",
        "description": "Sky Backcraft skills and existing authenticated MCP connection.",
        "author": {"name": "Sky Backcraft"},
        "skills": "./skills/", "mcpServers": "./.mcp.json", "interface": interface,
    })
    json_output(plugin / ".mcp.json", {
        "mcpServers": {"sky-backcraft": {"url": args.mcp_url}},
    })
    json_output(marketplace / ".agents/plugins/marketplace.json", {
        "name": "sky-backcraft-local",
        "interface": {"displayName": "Sky Backcraft Local"},
        "plugins": [{
            "name": "sky-backcraft",
            "source": {"source": "local", "path": "./plugins/sky-backcraft"},
            "policy": {"installation": "AVAILABLE", "authentication": "ON_INSTALL"},
            "category": "Productivity",
        }],
    })
    write(marketplace / "README.md", render_marketplace_readme(marketplace, args.mcp_url))
    for path in sorted(outputs):
        if path.suffix == ".json":
            json.loads(path.read_text())
        skill_reference = path.suffix == ".md" and path.parent.name == "references" \
            and path.parent.parent.parent == plugin / "skills"
        cli_manual = path.suffix == ".md" and path.is_relative_to(plugin / "references/skill_backcraft/cli_skill_guide")
        if path.name == "SKILL.md" or skill_reference or cli_manual:
            body = path.read_text()
            if path.name == "SKILL.md":
                assert body.startswith("---\n") and "\ndescription:" in body
            for link in LINK.findall(body):
                if "://" not in link and not link.startswith("#"):
                    target = (path.parent / link.split("#", 1)[0]).resolve()
                    if not target.is_relative_to(plugin) or not target.is_file():
                        raise ValueError(f"Broken skill reference: {path}: {link}")
    destination.parent.mkdir(parents=True, exist_ok=True)
    # Close and CRC-check the archive before replacing the last good package.
    with tempfile.TemporaryDirectory(prefix="sky-backcraft-plugin-") as temporary:
        staged = Path(temporary) / PLUGIN_NAME
        with ZipFile(staged, "w", ZIP_DEFLATED) as archive:
            for path in sorted(outputs):
                archive.write(path, Path(marketplace.name) / path.relative_to(marketplace))
        with ZipFile(staged) as archive:
            if archive.testzip() is not None:
                raise ValueError("Plugin ZIP CRC validation failed")
        if destination.parent == CANONICAL_DIST:
            publish_outputs(destination.parent, {PLUGIN_NAME: staged})
        else:
            # Stage on the destination filesystem for an atomic replacement.
            with tempfile.TemporaryDirectory(prefix=".sky-backcraft-plugin-", dir=destination.parent) as publication:
                ready = Path(publication) / destination.name
                shutil.copy2(staged, ready)
                os.replace(ready, destination)
    evidence = args.evidence.resolve()
    write_json(evidence / "package-receipt.json", {
        "archive": str(destination), "sha256": hashlib.sha256(destination.read_bytes()).hexdigest(),
        "marketplace_root": str(marketplace), "skill_count": len(SKILLS),
        "source_hashes": source_hashes,
        "packaged_files": [str(p.relative_to(marketplace)) for p in sorted(outputs)],
        "validation": "JSON/frontmatter/contained skill, skill-reference and CLI-manual link closure PASS",
        "host_install_and_oauth": "NOT_RUN", "real_exchange_effects": "NOT_RUN",
    })
    print(json.dumps({"archive": str(destination), "files": len(outputs), "skills": len(SKILLS)}))


if __name__ == "__main__":
    main()
