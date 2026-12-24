# Sky Backcraft Desktop Workstation (v3)

<!-- impeccable:product-schema 1 -->

## Platform

macOS desktop and menu bar workstation built with **Tauri v2** (`desktop/src-tauri`) and **React 19 / TypeScript** (`desktop/ui`), communicating over an isolated loopback `--desktop-port` listener with the bundled single-authority Rust `backcraft` backend.

## Users

The primary user is a local quant-research operator who delegates data collection, strategy authoring, backtesting, and session launches to an AI agent over MCP, and uses the macOS desktop workstation as a read-first operational observer and fail-closed safety switchboard without needing a terminal.

## Product Purpose & v3 Division of Responsibility

Sky Backcraft separates **agentic authoring/execution** from **human observation and risk control** so that historical backtests, real-time virtual paper sessions, live exchange reads, and real-money order authorization can never be confused:

- **AI Agent (MCP)**: Owns Upbit candle data collection and schedules (`collect_data`, `collection_schedule`), immutable strategy (`Policy`) authoring and revision (`policy_write`), historical backtests, shared-portfolio and walk-forward suites (`preflight_backtest`, `plan_backtest`, `run_backtests`, `portfolio_backtest`, `research_suite`), and starting paper or live sessions (`paper_session_write`, `automation_session_write`).
- **Human Desktop Workstation (`Tauri v2 + React 19 / TypeScript`)**: Pure read-first observer + safety switchboard. Exposes **zero** manual policy authoring, candle collection, experiment/session launcher, or 2-step delete-token forms, and keeps the raw JSON/hash inspector collapsed by default (`⌘I` on demand).

## 3-Stage Strategy Pipeline

1. **Stage 1 — AI Strategy Authoring**: The AI agent creates or revises immutable `Policy` definitions (finite `RULES` JSON DSL with multi-timeframe `source_interval` indicators and `ENTRY_QUOTA` condition labels) via `policy_write`. Every revision is content-addressed and immutable.
2. **Stage 2-A — Historical Backtest**: The AI agent freezes experiment plans and runs causal historical simulations (`BACKTEST`, `PORTFOLIO_BACKTEST`, `RESEARCH_SUITE` walk-forward and cost sweeps) against immutable Upbit KRW spot datasets (up to `200,000` dataset rows, `100,000` events/model, `400,000` events/run) with exact Decimal accounting and independent fact-ledger verification.
3. **Stage 2-B — Real-Time Paper Trading (`paper_session_write`)**: Unified virtual forward testing driven by a live Upbit public WebSocket feed (`VIRTUAL / SIMULATED`, independent per-market virtual accounts with SQLite checkpoint persistence). Whenever the WebSocket disconnects or the process restarts, the Rust runtime automatically backfills the exact missed candle span via the Upbit REST API in strict causal order (recording verified `ProviderAbsenceSpan` proofs without fabricating prices) and seamlessly resumes live WebSocket streaming.
4. **Stage 3 — Live Trading (`automation_session_write`, `LIVE` only)**: Real Upbit account execution strictly gated behind frozen policy revisions, finalized candles, venue-shaped account sizing, account-wide risk reservations, UTC `00:00:00Z` verified day-baseline rollover, private WebSocket (`myOrder`/`myAsset`) + REST reconciliation, global `LIVE SEND` (default OFF on every boot), and `E-STOP`. Redundant `MOCK` automation mode creation is retired from MCP and the desktop UI; historical stopped `MOCK` rows in SQLite remain readable for roll-forward compatibility.

## 4-Tab Desktop Workstation

1. **`전략 · 백테스트` (`strategy`)** — AI research observer:
   - Left strategy roster backed by `GET /desktop/ui/policies-overview`: human strategy names, origin badge (`AI/사용자`), plain-Korean indicator/rule summaries (`indicators_summary`, `rules_summary`), reference status, backtest counts, and active paper/live session badges.
   - Historical backtest detail backed by `POST /desktop/ui/run-chart-bundle`: exact Decimal KPI strip (cumulative return, MDD, net PnL, total fees, fills/episodes, win rate), synchronized multi-pane candle/overlay/equity/drawdown charts with confirmed fill markers, virtualized fills/orders/episodes/signals ledger, exact-Decimal CSV export, and 1-click delete (`POST /desktop/ui/resource-delete`) & unreferenced strategy/backtest cleanup (`POST /desktop/ui/storage-prune`).
2. **`모의투자` (`paper`)** — Real-time WS + REST gap-recovery paper monitor:
   - Top plain-Korean WebSocket ↔ REST continuity banner showing live reception cadence, active disconnect REST catch-up progress (`provider_recovery_progress`), and recent reconnect recovery log (`recent_reconnects`).
   - Session roster keyed by human strategy names, per-market virtual account cards (`VIRTUAL / SIMULATED` badge, valuation, realized/unrealized PnL, holdings, drawdown, fill count, latest finalized bar & live tick timestamps), and confirmed pause/resume/stop of the selected session (delete and batch cleanup are in `설정`).
3. **`실투자` (`live`)** — Real Upbit account & `LIVE`-only operations:
   - Read-only Upbit real account balances (KRW and coin holdings, masked by default with one-click reveal toggle) and open/closed orders alongside `LIVE`-only strategy sessions (`MOCK` retired).
   - KST daily debrief (strictly separating session-attributed PnL/fees from total account equity movement, including late-received fills and Alexandria receipt verification status), 33-bar market regime & risk/`ENTRY_QUOTA` gauges, plain-Korean saved decision reasons (`decision_analysis_query`), owned open-order cancellation, confirmed pause/resume/stop of the selected session, and global `LIVE SEND` (default OFF) & `E-STOP` controls.
4. **`서버 · 시스템` (`system`)** — Runtime, security, connectivity & storage control:
   - Loopback MCP server lifecycle (`start`/`stop`/`restart`, loopback port and Trading MCP toggle, `.mcp-endpoint.json` / `backcraft mcp-stdio --role read|control` connection guide, bounded log viewer).
   - Global WebSocket health telemetry drawer & metrics (`received_event_count`, `events_last_60s`, `disconnect_count`, `last_reconnect_duration_ms`, `total_downtime_ms`, `recent_reconnects`, subscription readiness, Private WS restart).
   - Collected dataset & periodic collection schedule observer (with pause/resume/1-click delete & unreferenced cleanup) and SQLite `8 GiB` quota gauge (`16 GiB` data-root cap) with online backup, WAL checkpoint, and 1-click SQLite prune + `VACUUM` compaction.

## Product Truth and Safety Invariants

- **Immutable Provenance & Exact Decimals**: `run_id`, `model_id`, policy revision, dataset, evaluation window, market, capital mode, cost assumption, and ledger state travel together through every view and CSV export. Economic values originate as Decimal strings; unknown or unavailable values are never silently converted to `0`, and results from different markets, windows, costs, or capital modes are never averaged into a synthetic curve.
- **Explicit Authority Separation**: Historical backtest (`RESEARCH`), real-time paper (`VIRTUAL / SIMULATED`), live account observation (`LIVE READ`), and live order transmission (`LIVE SEND`) are distinct states. Connectivity green or ledger verification PASS never grants trading authority or implies investment quality.
- **Fail-Closed Live Controls**: Managed order sending (`LIVE SEND`) always boots OFF, is never saved as an ON preference, and **can only be enabled by the owner on the Desktop app** (`live_order_control(action="enable")` is refused off-Desktop) with explicit confirmation (`ENABLE_LIVE_ORDER_SENDING`) and current boot epoch/sequence. Disabling (Desktop or MCP `control`) drains admitted sends and locally rejects proven unsent requests without canceling exchange orders or liquidating assets. `E-STOP` requires a fresh authenticated 30s server snapshot and explicitly blocks new order admission only.
- **No Ad-Hoc Manual Trading**: The desktop workstation provides no ad-hoc order submission, transfer, withdrawal, or asset liquidation path. Within `실투자`, only owned `LIVE` open-order cancellation and session/global safety stops are permitted.
- **Fail-Closed 1-Click Cleanup**: Server-side 1-click deletion (`POST /desktop/ui/resource-delete`) validates references before deleting; run-referenced policies, active paper/live session references, and active-job inputs fail closed with `409 CONFLICT` and exact blockers.
- **Loopback-Only Process Hardening**: All HTTP listeners bind strictly to `127.0.0.1` (no public domain, Cloudflare Tunnel, or browser OAuth server). Trading MCP publishes an atomic `0600` `<data-root>/.mcp-endpoint.json` with rotating per-process `read_token` (`LOCAL_TRADING_READ`) and `control_token` (`LOCAL_TRADING_READ_AND_CONTROL`) bridged via `backcraft mcp-stdio --role read|control`. Local `/mcp` without `--trading-mcp` lists `realtime_status` only. Upbit credential files require Unix `0600` permissions.
- **MCP Surface Hygiene**: `EvidenceSnapshot` authoring (`evidence_register`) and `automation_session_write(mode="MOCK")` are retired (internal SQLite schemas/readers remain intact for historical roll-forward compatibility).
- **Out-of-Scope Legacy Data**: Run research notes are outside product scope; any pre-existing `run-notes.json` is left untouched without reading, migrating, overwriting, or deleting it.

## Stack and Ownership

- **Desktop Host (`desktop/src-tauri`)**: Standalone Tauri v2 Rust workspace (`SkyBackcraft` binary) owning the `backcraft` child-process lifecycle (`SIGTERM` graceful shutdown), ephemeral loopback `--desktop-port` bootstrap, memory-only 64-hex `SERVICE_DESKTOP_ACCESS_TOKEN`, single `<base>/research` data root, `0600` `config.json`, 2 MiB rotating logs, menu-bar tray integration, and headless `--self-test` verification.
- **Desktop Frontend (`desktop/ui`)**: React 19 + TypeScript + Vite + Tailwind CSS + `lightweight-charts` + `@tanstack/react-query` / `@tanstack/react-virtual` + `decimal.js` communicating over authenticated loopback `/desktop/mcp`, `/desktop/ui/*`, and `/desktop/realtime/events` SSE.
- **Backend Authority (`crates/backcraft-cli`, wire contracts in `crates/backcraft-contracts`, public market data in `crates/backcraft-market`, simulation and policy evaluation in `crates/backcraft-engine`, frozen-input research and portfolio simulation in `crates/backcraft-research`, reviews, exports, export replay and accounting verification in `crates/backcraft-reporting`, paper sessions and their checkpoints in `crates/backcraft-paper`)**: Rust `backcraft` remains the single authority for MCP tools, SQLite storage (2-tier priority `DatabaseOwner`, `PRAGMA synchronous = FULL`), Upbit public/private WebSocket + REST clients, causal backtest/paper/live engines, control receipts, and independent verification.
