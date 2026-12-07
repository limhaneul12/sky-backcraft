---
name: Sky Backcraft v3 Quant Observer Workstation
description: A calm, dark-first Tauri v2 + React 19 / TypeScript macOS workstation designed as a pure read-first observer and fail-closed safety switchboard for AI-authored strategies, real-time WS+REST paper trading, and LIVE Upbit operations.
colors:
  background: "light-dark(#f5f6f8, #141517)"
  sidebar: "light-dark(#eceef2, #181a1e)"
  surface: "light-dark(#f8f9fb, #1a1c20)"
  card: "light-dark(#ffffff, #1f2227)"
  elevated: "light-dark(#f1f3f6, #252930)"
  border: "light-dark(#d8dce3, #2c313a)"
  text-primary: "light-dark(#17191d, #ebedf0)"
  text-secondary: "light-dark(#4f5664, #969da8)"
  accent: "light-dark(#2563eb, #4f8ff7)"
  positive: "light-dark(#146e42, #7ad9a3)"
  negative: "light-dark(#b32417, #ffaba1)"
  warning: "light-dark(#a16207, #e5a93c)"
typography:
  sans:
    fontFamily: '-apple-system, BlinkMacSystemFont, "SF Pro Text", "Pretendard", "Apple SD Gothic Neo", "Segoe UI", sans-serif'
    fontSize: "13px"
    fontWeight: 400
  title:
    fontFamily: '-apple-system, BlinkMacSystemFont, "SF Pro Text", "Pretendard", "Apple SD Gothic Neo", "Segoe UI", sans-serif'
    fontSize: "18px"
    fontWeight: 600
  numeric:
    fontFamily: 'ui-monospace, "SF Mono", SFMono-Regular, Menlo, Monaco, Consolas, monospace'
    fontSize: "13px"
    fontWeight: 500
    fontFeature: "tabular-nums"
rounded:
  control: "4px"
  panel: "6px"
spacing:
  xs: "4px"
  sm: "8px"
  control: "10px"
  panel: "14px"
  page: "16px"
components:
  panel:
    backgroundColor: "{colors.card}"
    borderColor: "{colors.border}"
    textColor: "{colors.text-primary}"
    rounded: "{rounded.panel}"
    padding: "14px"
  metric:
    backgroundColor: "{colors.card}"
    borderColor: "{colors.border}"
    textColor: "{colors.text-primary}"
    typography: "{typography.numeric}"
    rounded: "{rounded.panel}"
    padding: "8px 10px"
---

# Design System: Sky Backcraft v3 Quant Observer Workstation

## Overview

**Creative North Star: "Calm Observer + Fail-Closed Safety Switchboard"**

Sky Backcraft v3 is a macOS desktop workstation built with **Tauri v2** (`desktop/src-tauri`) and **React 19 / TypeScript** (`desktop/ui`). It enforces a clean division of labor:

- **AI Agents (MCP)** own data collection, policy authoring/revision, historical backtests/walk-forward suites, and starting paper/live sessions.
- **The Human Desktop Workstation** is a pure read-first observer and safety switchboard. It removes all manual authoring, candle-collection, experiment-launcher, session-creation, and 2-step delete-token ceremony forms so operators can read strategy behavior in plain Korean, inspect exact Decimal performance, verify real-time WebSocket ↔ REST continuity, and pull safety switches immediately.

Visual hierarchy reflects the **3-stage strategy pipeline** without ever blending boundaries:

1. **AI Strategy Authoring** → summarized in plain Korean (`전략 · 백테스트`)
2. **Stage 2-A Historical Backtest** → immutable replay KPIs, synchronized charts, and virtualized ledgers (`전략 · 백테스트`)
3. **Stage 2-B Real-Time Paper Trading** → live Upbit WebSocket feed with automatic causal REST backfill on disconnect/restart (`모의투자`)
4. **Stage 3 Live Trading** → `LIVE`-only Upbit real account balances, sessions, debrief, and fail-closed safety controls (`실투자`; redundant `MOCK` automation mode is retired)

**Key characteristics:**

- Crisp 1px hairline borders, dark-first precision studio palette with full light-theme parity via CSS custom properties (`:root[data-theme="dark" | "light"]`).
- Consistent 1.5px stroke SVG iconography (`lucide-react`; zero emoji icons).
- Plain-Korean human-readable strategy cards, continuity banners, and decision explanations first; raw JSON, SHA-256 digests, and technical provenance stay out of the way in an **on-demand collapsed inspector** (`⌘I`).
- Strict `decimal.js` financial formatting with `tabular-nums` monospace alignment; missing or unavailable data is labeled explicitly and never coerced to `0`.
- Honest loading, empty, offline/disconnected, recovering, stale, and confirmed-zero states.

## Colors

Tokens are defined in `desktop/ui/src/index.css` and adapt cleanly between dark (default) and light themes.

### Neutral Surfaces

- **App Background** (`#141517` dark / `#f5f6f8` light): shell frame and chart wells.
- **Activity Rail** (`#181a1e` dark / `#eceef2` light): left 4-tab navigation rail.
- **Workspace Surface** (`#1a1c20` dark / `#f8f9fb` light): main observer canvas.
- **Card / Panel** (`#1f2227` dark / `#ffffff` light): strategy cards, KPI strips, session panels, and modals.
- **Elevated Surface** (`#252930` dark / `#f1f3f6` light): hover states, sticky table headers, and segmented tabs.
- **Hairline Border** (`#2c313a` / `#3c424f` dark; `#d8dce3` / `#bcc3cf` light): 1px structural separation.
- **Text Hierarchy**: Primary (`#ebedf0` / `#17191d`), Muted (`#969da8` / `#4f5664`), Subtle (`#6e7684` / `#747d8c`).

### Semantic & Authority Colors

- **Primary Accent** (`#4f8ff7` dark / `#2563eb` light): active tab indicator, selected rows/cards, keyboard focus ring (`2px` outline), and primary chart series. Never implies profit or live authorization.
- **Verified Positive / PnL Gain** (`#7ad9a3` dark / `#146e42` light): positive financial figures paired with `+` or explicit text, and healthy WebSocket `READY` state (`#4cc38a` / `#146e42`).
- **Verified Negative / PnL Loss** (`#ffaba1` dark / `#b32417` light): negative financial figures paired with `-` or explicit status, and error states (`#ef6b6b` / `#b32417`).
- **Warning / Recovery** (`#e5a93c` dark / `#a16207` light): WebSocket disconnect / REST candle catch-up (`RECOVERING`), stale reads, and reconciliation alerts.
- **Live Authority Highlight** (`#92400e` bg / `#fbbf24` edge) and **Emergency Stop** (`#b32417` bg / `#ffffff` text): reserved exclusively for global `LIVE SEND` active state and `E-STOP` safety controls.

**The Evidence Before Color Rule.** Color reinforces a state; it never replaces the plain-Korean label, exact sign, data source, or authorization boundary.

## Typography

- **UI & Korean Copy**: `-apple-system, BlinkMacSystemFont, "SF Pro Text", "Pretendard", "Apple SD Gothic Neo", "Segoe UI", sans-serif` with OpenType legible numerals (`cv02`, `cv03`, `cv04`, `cv11`).
- **Financial Numbers, Timestamps & IDs (`.num`)**: `ui-monospace, "SF Mono", SFMono-Regular, Menlo, Monaco, Consolas, monospace` with `font-variant-numeric: tabular-nums`.
- **Hierarchy**: Workspace headers `16–18px` semibold, panel headers `13–14px` semibold, body & table cells `12–13px`, compact metadata & badges `11px`. Long immutable IDs and hashes never crowd primary cards; human strategy names lead, while truncated IDs stay muted and full provenance lives in the on-demand `⌘I` inspector.

**The Number Integrity Rule.** Display formatting may round for rapid scanning via `decimal.js`, while tooltips, detail drawers, and RFC-4180 CSV exports preserve the exact server Decimal strings.

## Layout & Shell Architecture

The Tauri v2 main window opens at **1440×900** with a **1200×780** minimum size (`desktop/src-tauri/tauri.conf.json`) and closes to the macOS menu-bar tray so the background `spot-lab` server continues running until explicitly quit.

### Shell Zones

1. **Top Authority & Safety Rail**:
   - Workspace context label, `⌘K` Command Palette trigger, dark/light theme toggle, default-ON Balance Privacy Mask (`••••••`) toggle, real-time WS status indicator, global **`LIVE SEND`** modal switch (default OFF), **`E-STOP`** modal trigger, and **`⌘I`** toggle for the on-demand detail inspector.
2. **Left Activity Bar (4 Clean Tabs)**:
   - Collapsible (`176px` expanded / `56px` icon rail) with `lucide-react` 1.5px stroke icons and live active badges:
     1. **`전략 · 백테스트`** (`strategy`)
     2. **`모의투자`** (`paper`) — badge shows active real-time paper session count
     3. **`실투자`** (`live`) — badge shows active `LIVE`-only session count (or reconciliation warning)
     4. **`서버 · 시스템`** (`system`)
   - Compact footer displays active `실투자 (LIVE)` count, active `모의투자` count, and the `8 GiB` SQLite quota bar (clicking jumps to `서버 · 시스템`).
3. **Center Observer Canvas**:
   - Dedicated to the active tab with clean split panes, high-legibility KPIs, synchronized charts, and 1-click safe cleanup controls.
4. **On-Demand Raw Detail Inspector (`상세 원문 보기`, `⌘I`)**:
   - **Collapsed by default (`inspectorOpen = false`) at all viewport widths.** Opens only when the user presses `⌘I` or clicks an explicit inspect button to view raw JSON, immutable IDs, SHA-256 digests, or detailed condition mappings.
5. **Bottom Telemetry Footer + Slide-Up WebSocket Health Monitor Drawer**:
   - Persistent compact status strip summarizing Public Market WS, Private Account WS, and loopback SSE health; expands into the slide-up telemetry drawer showing `received_event_count`, `events_last_60s`, 30-bucket throughput bars, `disconnect_count`, `last_reconnect_duration_ms`, `total_downtime_ms`, `recent_reconnects` timeline, per-subscription readiness, and Private WS restart.

## Elevation, Depth & Shapes

The workstation is flat and layered by tone rather than shadow. One-pixel hairline borders (`--border`, `--border-strong`), subtle tonal steps (`--background` → `--surface` → `--card` → `--elevated`), and restrained `4–6px` border radii maintain analytical density. Decorative gradients, glassmorphism, neon glows, and oversized pill badges are avoided. Only foreground safety modals (`LIVE SEND`, `E-STOP`, `⌘K`) and slide-up drawers use transient backdrop separation.

## The 4 Workspaces

### 1. `전략 · 백테스트` (`strategy`)

- **Pure AI Research Observer** — zero policy AST builders, JSON editors, candle collection forms, or backtest launchers.
- **Left Strategy Roster (`AI 등록 전략`)**: search and origin filters (`전체`, `내 전략(USER)`, `기본 내장`), `"전체 백테스트 보기"` switch, and a 1-click **`미참조 전략·백테스트 정리`** button. Each strategy card shows the human strategy name, plain-Korean indicator/rule summary chips (`indicators_summary`, `rules_summary`), backtest count, active paper/live session counts, and a 1-click `삭제` button for unreferenced `USER` policies (`POST /desktop/ui/resource-delete`).
- **Main Backtest Viewer**: run and model selector, `CSV 내보내기` (exact Decimal), `선택 백테스트 삭제`, 6-card exact Decimal KPI strip (cumulative return, MDD, net PnL, total fees, fills/episodes, win rate), synchronized TradingView `lightweight-charts` multi-pane candlestick + indicator + confirmed-fill marker + equity/drawdown chart, and a `@tanstack/react-virtual` ledger (`체결 내역`, `주문`, `에피소드`, `시그널 · 차단 사유`).

### 2. `모의투자` (`paper`)

- **Unified Real-Time WS + REST Gap-Recovery Observer** — zero manual paper-session creation or shadow-replay forms, and no `CAS #` or cryptic internal verification codes on cards.
- **Top WS ↔ REST Continuity Banner**: translates `RealtimeFeedStatus` and `provider_recovery_progress` into plain Korean:
  - Normal live flow: `"실시간 Upbit WebSocket 수신 중 · 마지막 수신 N.N초 전 · 최근 1분 M건 유입"`.
  - Disconnect backfill: `"연결 단절 감지 → 끊긴 시간 구간 REST 캔들 보충 중 (스캔 X/Y 페이지) · 보충 완료 즉시 실시간 WS로 이어집니다"`.
  - Recent catch-up chips from `recent_reconnects`: `"단절 복구 완료: HH:MM 끊김 (duration 소요) → REST 확정봉 보충 후 실시간 WS 재개"`.
- **Session Roster & Virtual Market Cards**: displays resolved human strategy names (with truncated ID only as muted subtitle), prominent `VIRTUAL / SIMULATED` labeling, per-market candle interval, WS/REST readiness badge, virtual equity, realized/unrealized PnL, holdings, drawdown, fill count, and timestamps. Controls are strictly operational: `일시정지`, `재개`, `종료`, 1-click `삭제`, `전체 일괄 종료`, and `종료 세션 일괄 삭제`.

### 3. `실투자` (`live`)

- **`LIVE`-Only Upbit Real-Account Observer & Switchboard** — `MOCK` filters/rosters, manual session creation wizards, and manual baseline input forms are completely removed.
- **Real Upbit Account Surface**: balances (KRW & coins, average buy price, masked as `••••••` by default), open orders, closed orders, and reconciliation trigger.
- **`LIVE` Session Monitor & Debrief**: active/paused/stopped `LIVE` sessions, 4-card operational gate strip (33-bar market regime, risk & `ENTRY_QUOTA` usage gauges, UTC `00:00:00Z` day-baseline status, Private WS readiness), KST daily debrief (separating session-attributed PnL from total account equity movement, late-received fills, and Alexandria receipt status), plain-Korean decision reasoning (`decision_analysis_query`), owned open-order cancel, and session `일시정지 / 재개 / 종료`.

### 4. `서버 · 시스템` (`system`)

- **Runtime & Tunnel Panel**: Tauri host lifecycle (`시작`, `재시작`, `중지`), public domain, local port, auth mode, trading-MCP exposure settings, bounded backend log tail, and in-memory OAuth owner login code copy.
- **OAuth Clients Panel**: lists connected clients and active/persisted grant counts (`/desktop/ui/oauth-grants`) with per-client revoke and 1-click **`전체 회수 · 목록 비우기`** (`/desktop/ui/oauth-revoke`).
- **Storage Health (`8 GiB` SQLite Quota) Panel**: effective DB + WAL usage gauge against the `8 GiB` SQLite cap, growth-rate sampling, online backup, WAL checkpoint, and 1-click **`SQLite 일괄 정리 + VACUUM 압축`** (`/desktop/ui/storage-prune`).
- **Datasets & Schedules Observer Panel**: replaces manual 2-step delete-token forms with a read-first inventory of collected datasets and periodic collection schedules, offering schedule `일시중지 / 재개 / 삭제` and 1-click cleanup of inactive schedules and unreferenced datasets.

## Do's and Don'ts

### Do

- **Do** keep exact policy, run, model, revision, dataset, market, window, cost, and capital identity intact across views and CSV exports.
- **Do** lead with human-readable Korean strategy names, plain-Korean continuity/decision summaries, and `tabular-nums` Decimal values.
- **Do** keep the raw JSON/hash detail inspector collapsed by default (`⌘I`) and balance privacy masking ON by default.
- **Do** surface offline, recovering, stale, blocked, and confirmed-zero states honestly without fabricating numbers.
- **Do** keep `LIVE SEND` visibly separated, OFF after every boot, and paired with explicit confirmation and `E-STOP` new-admission-only copy.

### Don't

- **Don't** add manual policy authoring, candle collection, backtest/session creation, or 2-step delete-token forms back into the desktop observer UI.
- **Don't** surface retired `MOCK` automation creation or `evidence_register` workflows in the workstation.
- **Don't** average or merge curves from different policies, markets, evaluation windows, cost assumptions, or capital modes.
- **Don't** coerce missing/unavailable Decimal values to `0` or export display-rounded numbers as CSV source data.
- **Don't** expose ad-hoc exchange order submission, transfers, withdrawals, or asset liquidation in the desktop GUI.
