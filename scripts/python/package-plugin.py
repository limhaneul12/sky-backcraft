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
    "backcraft-experiment",
    "backcraft-research",
    "backcraft-results",
    "backcraft-maintenance",
)
LINK = re.compile(r"\[[^\]]*\]\(([^)]+)\)")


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

    references = {ROOT / "docs/live-trading-mcp.md", ROOT / "docs/realtime-feeds.md",
                  ROOT / "docs/recorded-decisions-and-input-lifetime-2026-10-24.md"}
    for name in SKILLS:
        source = SKILL_ROOT / name / "SKILL.md"
        body = source.read_text()
        source_hashes[str(source.relative_to(ROOT))] = hashlib.sha256(source.read_bytes()).hexdigest()
        for link in LINK.findall(body):
            if link.startswith("../../"):
                target = (source.parent / link.split("#", 1)[0]).resolve()
                if not target.is_relative_to(ROOT / "docs") and target != ROOT / "scripts/python/download-export.py":
                    raise ValueError(f"Unexpected support-file boundary: {link}")
                references.add(target)
        body = body.replace("../../docs/", "../../references/docs/")
        body = body.replace("../../scripts/", "../../references/scripts/")
        write(plugin / "skills" / name / "SKILL.md", body)
        ui = source.parent / "agents/openai.yaml"
        if ui.is_file():
            write(plugin / "skills" / name / "agents/openai.yaml", ui.read_text())
        # Per-tool CLI references travel with their skill; they link only within skills/.
        for reference in sorted((source.parent / "references").glob("*.md")):
            if reference.is_symlink() or not reference.is_file():
                raise ValueError(f"Missing/non-regular skill reference: {reference}")
            source_hashes[str(reference.relative_to(ROOT))] = hashlib.sha256(reference.read_bytes()).hexdigest()
            write(plugin / "skills" / name / "references" / reference.name, reference.read_text())

    # Include only the operational reference closure, never Harnesses or runtime data.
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
                if not target.is_relative_to(ROOT / "docs"):
                    raise ValueError(f"Operational documentation leaves docs boundary: {link}")
                pending.append(target)

    interface = {
        "displayName": "Sky Backcraft",
        "shortDescription": "Research, live trading, review",
        "longDescription": "Connects strategy research, backtests, live trading control, fill ledgers and review to the Sky Backcraft MCP. On trading OAuth owner approval, applies trading permission and order-sending allowance.",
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
    write(plugin / "skills/backcraft-connect/SKILL.md", """---
name: backcraft-connect
description: Check the Sky Backcraft plugin's MCP connection and the capabilities it actually provides. Use for connection errors, authentication, and telling paper from live trading.
---

# Sky Backcraft connection check

Query the installed plugin's actual MCP tools and schemas, then read `lab_status`.
OAuth login uses the host's connection screen. Do not enter or store API keys, tokens or auth files
in chat or plugin files. Report an auth failure as an auth failure; do not bypass it by
disabling auth or switching to a public/desktop endpoint.
Check this connection's permission with `lab_status.scope.private_api`. The server's
`live_trading_enabled=true` does not mean this connection has trading permission.
`SCOPED_OAUTH_TRADING_READ_AND_CONTROL` is a connection approved up to trading control,
`SCOPED_OAUTH_TRADING_READ` is read only, `UNAVAILABLE_ON_THIS_EXPOSURE` is no trading access.
If an OAuth tool with insufficient permission returns a re-approval challenge, explicitly request
`mcp trading:read trading:control` on the host's connection screen and get owner approval.
Refreshing an existing research token alone does not grant trading permission. Do not treat a
successful connection in another chat/host as approval of the current ChatGPT connection.
`unauthorized_client` is a client registration error, distinct from insufficient token permission.
Ask the operator to restore that ChatGPT app's public client_id and exact callback registration.
Do not auto-register an unknown ID or substitute a Desktop token.
The GUI's send ON/OFF applies immediately; no separate settings save is needed. After actual network/auth
settings change and a restart, sending is OFF until a new trading OAuth approval. Completing a new approval
applies trading permission and send allowance together. Automatic token refresh does not turn back on sending the user turned off.

A tool name being listed is not call permission or live executability.
Distinguish the general MCP research path from the native app's private Upbit path.
External Evidence registration through MCP is retired and not provided. Do not report paper (`paper_session_write`) or past ended `MOCK` history responses as real accounts/orders. A server connected to the operator's `--trading-mcp --live-order-control` setting and the shared send gate
applies, for both Codex and ChatGPT, with one new OAuth owner approval,
`mcp trading:read trading:control` and live order-send allowance together. Even if the client
requests only `mcp`, the approval screen and the actually issued token state the full trading permission.
Only on a new login whose owner code and PKCE verification completed does the server open the same `live_order_control`
gate. No extra ON call is needed. OAuth with the financial MCP setting off is research-only.
Installation or login preparation alone grants no permission; the owner approves directly on the approval
screen that shows financial and send allowance. Do not change an existing research token's permission arbitrarily.

Use `live_order_control` only when explicitly asked to turn live orders ON/OFF.
First read from status the actual mode, feature availability, boot_epoch, sequence, current ON/OFF and the
separate order-approval state. enable needs the current expected_epoch/expected_sequence,
a new request_id and the exact confirmation `ENABLE_LIVE_ORDER_SENDING`.
disable also uses the current identity/sequence; confirm with a new status after the typed receipt.
On a lost response, check by request lookup with the same request_id; do not replay an ON receipt from a
past boot. Do not report unknown, timeout or failure as OFF or ON success.
ON is not session start/resume or emergency-stop release. OFF locally rejects live unsent decisions and pending requests and
releases their reservations, but does not cancel already-sent orders or liquidate holdings.
Operational verification is read-only; realtime paper verification runs in `paper_session_write` (Upbit WebSocket + automatic REST backfill on disconnect). **Never start `MOCK` mode in `automation_session_write`** (`MOCK` automation mode is retired and `automation_session_write` is real-account `LIVE` only).

A request to start a live strategy puts into `automation_session_write` the exact policy_ref (policy/revision/digest), market, decision_interval,
explicit `LIVE` mode and the full risk (including the optional position hard stop `hard_stop_loss_bps`). Set per-order, daily order amount, max asset exposure,
loss limits and order-count and freshness limits to the user's intent; do not recommend numbers arbitrarily
or fill missing defaults. Cross-check the frozen policy and risk in the get response.
Session start/resume, send ON and order control require explicit confirmation per single action;
do not accept bulk approval such as "yes to all". Position reduction/liquidation (`ask`),
pause (`pause`), stop (`stop`) and emergency stop (`EmergencyStop`) are not blocked by the daily loss limit or
new-entry count limit (Exit-Never-Blocked). In `upbit_order_preview`, for a limit
buy (`limit` `bid`), giving `stop_price` and `max_loss_krw` instead of `volume` deterministically computes an
8-decimal coin volume reflecting round-trip fees (5 bps × 2), tick size and minimum stop distance (15 bps).

With permission, use `automation_session_write` start/pause/resume/stop and
`trading_control`. Pause and stop block new orders; they do not mean automatic selling or
cancelling existing orders. Keep `request_id` and sequence; if a response is
unclear, do a durable readback with `automation_session_query`. Raw order
execute/test/cancel and manual baseline changes are not included in OAuth control permission.

The desktop app (Tauri v2 + React 19) is a read-first monitoring and safety switchboard with 4 tabs (`전략 · 백테스트`, `모의투자`, `실투자`, `서버 · 시스템`).
AI agents (MCP and the `backcraft` CLI) handle strategy authoring, backtest runs and paper/live session start; the desktop app provides monitoring, pause/resume/stop, cancelling owned open orders, `LIVE SEND` (default OFF) and `E-STOP`.
`LIVE` start/resume is submitted after confirming the selected frozen strategy and risk limits and does not change the send switch automatically. Button enablement follows the latest server capabilities.

For real records check `upbit_orders_closed`, `upbit_order_get` and the per-session ledger's
source and mode. For loss limits check the basis of `effective_loss`;
`activation_loss_limit_krw` is an explicitly chosen cumulative loss limit since start,
instead of the midnight basis. Do not reset the basis by restart, resume or a new session.
For the detailed contract read the [trading control and history guide](../../references/docs/live-trading-mcp.md).

For review use `automation_session_query` decisions/decision/performance.
Read source candles, indicators, reasons and policy trace as stored; do not recompute with current prices.
Receive live CSV and performance files via private export_manifest/export_read after verifying the snapshot and
file/chunk SHA-256. Do not look for these files with research artifact_query, and in replies (in the user's
language) do not present paper results as live performance. Preserve null/reason for unconfirmed initial holding cost, fills and valuation,
and do not turn cash in/outflows into P&L or account capital into strategy capital.

First check the actual action schemas of `paper_session_query` and read-only `paper_review_query` (`decision`/`audit_rules`/`audit_indicators`/`compare_contract`/`shadow`/`counterfactual`).
Start manual review with `paper_session_query(action="review_events")`,
pin as_of_sequence and follow the after_sequence cursor, then read the selected decision with `paper_review_query`.
For current state or bounded verification read `request` by configuration.request_id and cross-check session_id,
policy_ref and session.sequence/cutoff. The existing `paper_session_query` list/get/events can trigger polling and
reconciliation, so do not use them as a fallback for pure reads.
If a new action is absent, distinguish the scope of existing Request/policy reads from the need for a server/schema update.
Do not create a new operational session because something is missing from the schema. Do not present a past run or paused collector as active paper.
Session creation and control follow the user's requested scope and the actual `paper_session_write`
schema. If a tool falls under "Tools run through the CLI" below, call it with `backcraft call`, not MCP. Use `realtime_status` for realtime collection/feed state,
`policy_delete_query`/`policy_delete_write` for policy delete inventory/audit, and
`result_query(action="equity_chart")` for downsampled chart curves. Keep request identity/sequence and durable readback when the outcome is unknown.

For simple experiments read ../backcraft-experiment/SKILL.md, for sweeps/walk-forward
../backcraft-research/SKILL.md, for results ../backcraft-results/SKILL.md,
for storage management ../backcraft-maintenance/SKILL.md.

## Tools run through the CLI

`policy_write`, `research_suite`, `preflight_backtest`, `plan_backtest`, `storage_maintenance`,
`portfolio_backtest`, `paper_review_query`, `paper_session_write`, `resource_hard_delete`,
`resource_delete_preview`, `collection_schedule` are not in this connection's MCP list
(`lab_status.cli_only_tools`). Run them in a shell on the server's computer with
`backcraft call <tool> --request <file | ->`; read schemas with
`backcraft tool-schema <tool> --action <name>`. The data root is `--data-root`, else a non-empty `BACKCRAFT_DATA_ROOT`, else `data` if a server runs there (`data/.cli-endpoint.json` exists), else the desktop app's root `~/Library/Application Support/Sky Backcraft/research` if its server runs, so the desktop app needs no flag or variable.
Success is stdout JSON with exit code 0;
a tool error is stderr JSON with exit code 1. Per-tool examples are in each skill's
`references/cli-<tool>.md`. Without a shell, give the command and request JSON to the user or operator and
ask them to paste the result. Do not pretend to have run it or substitute another MCP tool.

- If `backcraft` is not on `PATH`, the desktop app's copy is `~/Applications/Sky Backcraft.app/Contents/MacOS/backcraft`.

## Realtime market data and account connection check

If the installed server's tool list has `realtime_status`, read the actual connection state and per-market
readiness. If the tool is not exposed, check whether the plugin tool list was refreshed and
state that it is not provided. Keep it distinct from `lab_status` transport/capabilities.

Active realtime paper (`paper_session_write`) and `LIVE` live automation (`automation_session_write`) share one Rust public WebSocket and subscribe
myOrder/myAsset together on one private connection. With no active market subscription, public
connection IDLE/0 is normal. private READY means REST initial reconciliation and stream recovery are ready;
it does not mean live orders ON or strategy RUNNING.

REST handles initial history, closed-candle reconciliation, gap recovery and order sending; SSE delivers only
permission-appropriate state snapshot/invalidation. Do not keep streaming raw market data to GPT or
replace the strategy engine with repeated GPT calls. Past research keeps using immutable datasets.
A forming candle, Pong or connection count alone does not prove decision readiness or a fill.

After re-auth or restart, read live_order_control status and trading_control status
each anew. Perform only the ON/Resume the user explicitly requested, with the current epoch/sequence and
a new request_id; if the response is unclear, look up the durable receipt/state.
If already ON from a new OAuth approval, do not repeat enable. Global Resume does not
create a new session or resume stopped sessions or collection schedules. Do not send real orders, cancels or
transfers for testing.

Connection, recovery and SSE capacity contracts follow the [realtime feed guide](../../references/docs/realtime-feeds.md).

## Updating an existing connection and stored decision reasons

Plugin skill update, server deployment, host tool-list refresh and OAuth re-auth are separate steps.
Keep the existing Primary connection, App ID and MCP URL, and refresh the tool list in the host.
Request re-auth only on an actual auth error. The owner checks the auth approval screen
directly. A restart can turn sending OFF and a new financial OAuth approval can turn it ON, so
do not repeat re-auth, enable or Resume to verify reads.

For buy/no-buy reasons read `recorded_decision` from `paper_review_query(action="decision",selection=...)` (CLI `backcraft call`) or
`automation_session_query(action="decision",session_id,intent_id)`.
Distinguish condition values at the time, TRUE/FALSE/UNKNOWN/NOT_EVALUATED,
strategy direction, post-constraint direction and orders/fills. If `recorded_decision` is absent or the original
trace was not recorded, report NOT_CAPTURED. Do not fabricate past reasons by recomputing current
indicators or by LLM review. Distinguish waiting for data readiness from waiting for post-evaluation admission by the stored
DECISION_DEFERRED preparation/admission_deferral facts.

Check source_digest in operational responses. Even with a new skill, an old server may lack new fields or
events; do not report a plugin update as server migration or deployment complete.
For detailed scope follow the [recorded decisions and input protection contract](../../references/docs/recorded-decisions-and-input-lifetime-2026-10-24.md).
""")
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
    write(marketplace / "README.md", f"""# Sky Backcraft local plugin marketplace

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

Configured MCP: `{args.mcp_url}`. OAuth is negotiated through the server's discovery metadata.
For the operator approval code use 'OAuth 로그인 코드 복사' in the app menu,
and enter it only on the approval page. Do not store keys, codes or tokens in chat or the package.
Host install, OAuth completion and an authenticated tool call must each be verified.
The package build receipt proves only file validation; check the separate verification receipt for the actual connection result.

On a server with the financial MCP setting on, approving a new OAuth login applies, for both Codex and ChatGPT,
account read and strategy control permission together with live order-send allowance. The approval screen shows the full
trading permission and send allowance. A new server is OFF until approval, and no extra ON action is
needed. A server with financial MCP off is research-only. Installing the package alone does not start a login or
orders.
For the contract of start/pause/resume/stop, real fill records and loss basis see the
[trading MCP guide](plugins/sky-backcraft/references/docs/live-trading-mcp.md).
Building the package does not mean replacing a running server, adding OAuth permission or enabling live trading.

Regenerate: `python3 scripts/python/package-plugin.py --mcp-url {args.mcp_url}`
The default output is `dist/SkyBackcraft-plugin-marketplace.zip`, replaced on the next build.
""")
    for path in sorted(outputs):
        if path.suffix == ".json":
            json.loads(path.read_text())
        skill_reference = path.suffix == ".md" and path.parent.name == "references" \
            and path.parent.parent.parent == plugin / "skills"
        if path.name == "SKILL.md" or skill_reference:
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
        "marketplace_root": str(marketplace), "skill_count": 5,
        "source_hashes": source_hashes,
        "packaged_files": [str(p.relative_to(marketplace)) for p in sorted(outputs)],
        "validation": "JSON/frontmatter/contained skill and skill-reference link closure PASS",
        "host_install_and_oauth": "NOT_RUN", "real_exchange_effects": "NOT_RUN",
    })
    print(json.dumps({"archive": str(destination), "files": len(outputs), "skills": 5}))


if __name__ == "__main__":
    main()
