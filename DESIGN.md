---
name: Sky Backcraft v3 Quant Observer Workstation
description: A calm, dark-first Tauri v2 + React 19 / TypeScript macOS workstation designed as a pure read-first observer and fail-closed safety switchboard for AI-authored strategies, real-time WS+REST paper trading, and LIVE Upbit operations.
colors:
  background: "light-dark(#f5f6f8, #141517)"
  sidebar: "light-dark(#eceef2, #181a1e)"
  surface: "light-dark(#f8f9fb, #1a1c20)"
  card: "light-dark(#ffffff, #1f2227)"
  elevated: "light-dark(#f1f3f6, #252930)"
  hairline: "light-dark(#d8dce3, #2c313a)"
  border-control: "light-dark(#737c8a, #707a8a)"
  text-primary: "light-dark(#17191d, #ebedf0)"
  text-secondary: "light-dark(#4f5664, #969da8)"
  meta: "light-dark(#5f6775, #8a919d)"
  accent: "light-dark(#2563eb, #4f8ff7)"
  ok: "light-dark(#146e42, #4cc38a)"
  warn: "light-dark(#8a5200, #e5a93c)"
  error: "light-dark(#b32417, #ef6b6b)"
  unknown: "light-dark(#6d3fd1, #a87ffb)"
  direction-up: "light-dark(#c62828, #ff6b6b)"
  direction-down: "light-dark(#1d4ed8, #6ea8ff)"
typography:
  sans:
    fontFamily: '-apple-system, BlinkMacSystemFont, "SF Pro Text", "Pretendard", "Apple SD Gothic Neo", "Segoe UI", sans-serif'
    fontSize: "13px"
    lineHeight: "20px"
    fontWeight: 400
  title:
    fontFamily: '-apple-system, BlinkMacSystemFont, "SF Pro Text", "Pretendard", "Apple SD Gothic Neo", "Segoe UI", sans-serif'
    fontSize: "20px"
    lineHeight: "28px"
    fontWeight: 600
  caption:
    fontFamily: '-apple-system, BlinkMacSystemFont, "SF Pro Text", "Pretendard", "Apple SD Gothic Neo", "Segoe UI", sans-serif'
    fontSize: "12px"
    lineHeight: "16px"
    fontWeight: 400
  numeric:
    fontFamily: 'ui-monospace, "SF Mono", SFMono-Regular, Menlo, Monaco, Consolas, monospace'
    fontSize: "13px"
    lineHeight: "20px"
    fontWeight: 500
    fontFeature: "tabular-nums"
  numeric-large:
    fontFamily: 'ui-monospace, "SF Mono", SFMono-Regular, Menlo, Monaco, Consolas, monospace'
    fontSize: "20px"
    lineHeight: "28px"
    fontWeight: 600
    fontFeature: "tabular-nums"
rounded:
  control: "4px"
  panel: "6px"
  modal: "10px"
spacing:
  xs: "4px"
  sm: "8px"
  md: "12px"
  lg: "16px"
  xl: "24px"
  xxl: "32px"
components:
  panel:
    backgroundColor: "{colors.card}"
    borderColor: "{colors.hairline}"
    textColor: "{colors.text-primary}"
    rounded: "{rounded.panel}"
    padding: "12px"
  metric:
    backgroundColor: "{colors.card}"
    borderColor: "{colors.hairline}"
    textColor: "{colors.text-primary}"
    typography: "{typography.numeric-large}"
    rounded: "{rounded.panel}"
    padding: "12px"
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

Tokens are defined once in `desktop/ui/src/index.css` as CSS custom properties (`:root[data-theme="dark" | "light"]`) and adapt between dark (default) and light themes. `src/lib/tokens.contrast.test.ts` reads that file and fails when a foreground/background pair drops below its floor, so the numbers below are enforced, not aspirational.

### Neutral Surfaces

- **App Background** (`--background` `#141517` / `#f5f6f8`): shell frame and chart wells.
- **Activity Rail** (`--sidebar` `#181a1e` / `#eceef2`): left navigation rail.
- **Workspace Surface** (`--content` `#1a1c20` / `#f8f9fb`): main observer canvas.
- **Card / Panel** (`--card` `#1f2227` / `#ffffff`): strategy cards, KPI strips, session panels.
- **Elevated Surface** (`--elevated` `#252930` / `#f1f3f6`): popovers, modals, sticky table headers, selected-row base.
- **Hairline** (`--border`, alias `--hairline`, `#2c313a` / `#d8dce3`): decorative 1px dividers only. It is about 1.2:1 against the card by design; it never marks the edge of something you can operate.
- **Control Border** (`--border-control` `#707a8a` / `#737c8a`): the boundary of every input, select, date picker, checkbox and segmented control. At least 3:1 against card, background and elevated surfaces (WCAG 1.4.11). Applied through the `.control-field` class.

### Text

- **Primary** `--foreground` (`#ebedf0` / `#17191d`), **Secondary** `--muted-foreground` (`#969da8` / `#4f5664`), **Meta** `--meta` (`#8a919d` / `#5f6775`) for timestamps, captions and units. All three are at least 4.5:1 on card, elevated and background surfaces. `--subtle-foreground` is a deprecated alias of `--meta`. On a state tint, secondary text uses `--foreground` or `--muted-foreground`, never `--meta`.

### State (never direction)

State colours describe the system, not the market. Each state has a unique shape and a Korean label; the hue only reinforces them, because ok and warn differ in hue and barely in luminance.

- **Ok** `--ok` (`#4cc38a` / `#146e42`), **Warn** `--warn` (`#e5a93c` / `#8a5200`), **Error** `--error` (`#ef6b6b` / `#b32417`) with `--error-text` for text, **Unknown** `--unknown` (`#a87ffb` / `#6d3fd1`), **Info text** `--info-text`.
- **State tints** (`--ok-tint`, `--warn-tint`, `--err-tint`, `--info-tint`, `--unknown-tint`): about 14% surfaces for rows and badges.
- **Solid fills** are rare: `--fault-solid` for the single fault headline (never more than two per screen), `--estop` for the emergency-stop control, `--live-solid` with `--live-edge` for the live-sending chip and its change strip.

### Direction (price, PnL, candles)

`--dir-up` and `--dir-down` are separate tokens from state. The product follows the Korean market convention: red is up, blue is down (`#ff6b6b` / `#c62828` up, `#6ea8ff` / `#1d4ed8` down). Direction is always printed with a sign and an arrow (`↑` `↓`, never the status shapes), so colour is redundant. Red as a state (error, E-STOP) is a different token with a different shape. `MoneyValue colored`, the return and drawdown figures and the chart all use these tokens. `--pnl-pos` and `--pnl-neg` remain defined but no component reads them.

### Primary and Authority

- **Primary Accent** (`--primary` `#4f8ff7` / `#2563eb`): active tab indicator, selected rows, the 2px keyboard focus ring (`--focus`) and the primary chart series. It never implies profit or live authorization.
- **Live Authority** and **Emergency Stop** are reserved for global live-sending and E-STOP controls (`--live-solid` `#92400e` with white text, `--estop` `#b32417` with white text), each also differing by border shape, not only by hue.

**The Evidence Before Color Rule.** Color reinforces a state; it never replaces the plain-Korean label, exact sign, data source, or authorization boundary.

## Typography

- **UI & Korean Copy**: `-apple-system, BlinkMacSystemFont, "SF Pro Text", "Pretendard", "Apple SD Gothic Neo", "Segoe UI", sans-serif` with OpenType legible numerals (`cv02`, `cv03`, `cv04`, `cv11`). Pretendard is listed but not bundled; the effective face on macOS is Apple SD Gothic Neo and SF.
- **Financial Numbers, Timestamps & IDs (`.num`)**: `ui-monospace, "SF Mono", SFMono-Regular, Menlo, Monaco, Consolas, monospace` with `font-variant-numeric: tabular-nums`.

One scale, exposed as Tailwind utilities (`text-caption`, `text-body`, `text-section`, `text-title`, `text-display`) and `.num-lg`:

| Role | Size / line | Weight | Use |
|---|---|---|---|
| `text-display` | 28 / 36 | 600 | reserved for an empty-state hero; not used in the app today |
| `text-title` | 20 / 28 | 600 | workspace and run header |
| `text-section` | 14 / 20 | 600 | panel headings |
| `text-body` | 13 / 20 | 400 | default text and table cells (Korean needs 13 or more) |
| `text-caption` | 12 / 16 | 400 | metadata, units, the evidence line. 12px is the floor: 9, 10 and 11px sizes are retired |
| `.num` | 13 / 20 mono | 500 | every figure, timestamp and id |
| `.num-lg` | 20 / 28 mono | 600 | position block and KPI figures |

Long immutable IDs and hashes never crowd primary cards; human strategy names lead, while truncated IDs stay muted and full provenance lives in the on-demand `⌘I` inspector.

**The Number Integrity Rule.** Display formatting may round for rapid scanning via `decimal.js`, while tooltips, detail drawers, and RFC-4180 CSV exports preserve the exact server Decimal strings.

## Layout & Shell Architecture

The Tauri v2 main window opens at **1440×900** with a **1200×780** minimum size (`desktop/src-tauri/tauri.conf.json`) and closes to the macOS menu-bar tray so the background `spot-lab` server continues running until explicitly quit.

### Shell Zones

1. **Top Authority & Safety Rail**:
   - Workspace context label, `⌘K` Command Palette trigger, dark/light theme toggle, then the status chips in order of risk: default-ON Balance Privacy Mask (`••••••`) toggle, realtime connection chip, global **`LIVE SEND`** modal switch (default OFF) and **`E-STOP`** modal trigger, and the **`⌘I`** toggle for the on-demand detail inspector.
   - A full-width strip sits under the rail only when something changes or fails: for the first 60 seconds after live sending turns on (a one-time announcement; afterwards the chip alone carries the armed state), for an emergency-stop latch, for expired authentication and for a stale control read. The normal armed state is therefore quiet and a real fault is the loudest thing on screen. When the last known state of live sending is ON and the control read fails or goes stale, the chip keeps the ON identity with its age ("실주문 전송 켜짐 · 마지막 확인 N초 전 · 조회 실패") and the strip returns in the Fault register saying the state is unverified and was last known ON; a switch that was never read stays "미확인" and is never shown as OFF.
2. **Left Activity Bar (4 Clean Tabs)**:
   - Collapsible (`176px` expanded / `56px` icon rail); expanded at every window width by default, and the user's explicit choice is remembered. Icons are `lucide-react` (1.5px stroke) and badges show live active counts:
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
   - Persistent compact status strip using the same connectivity vocabulary as the rail chip (`실시간 수신 중`, `계좌 연결됨`, control confirmation age); expands into the slide-up connection drawer showing, per feed (`시세`, `계좌`), the state in Korean, `received_event_count`, `events_last_60s`, `disconnect_count`, `last_reconnect_duration_ms`, `total_downtime_ms`, the `recent_reconnects` timeline in KST, per-subscription readiness, and the account-connection restart. Throughput is drawn as one lane per feed from that feed's own history; a bar is red only when that feed's own bucket was disconnected, so a healthy market feed is never painted as a fault by the account feed. Only when neither feed reports a history does the drawer fall back to a single merged series, labelled as merged and drawn in the attention colour.

## Space, Rows, Elevation & Shapes

- **Space** is a 4px grid: 4, 8, 12, 16, 24, 32. Panels pad 12 (dense) or 16. Table rows are one height per table: 32px dense (`--row-dense`) or 40px comfortable (`--row-comfortable`).
- **Radius**: 4px for controls and chips, 6px for panels, 10px for modals. Pills are not used.
- **Elevation** is tone, not shadow: `--background` → `--content` → `--card` → `--elevated`, separated by a 1px hairline. Only modals and popovers carry a shadow (`--shadow-modal`: `0 12px 32px rgba(0,0,0,.45)` dark, `0 8px 24px rgba(23,25,29,.14)` light). Decorative gradients, glassmorphism and glow are avoided.
- **Selection** never relies on a background step alone: a selected row also draws a 3px `--primary` bar on its left edge (`.row-marked`).
- **Motion** is short and optional: 120ms for hover and focus, 180ms for panel and tab changes (`--motion-fast`, `--motion-panel`). Nothing loops, pulses or blinks.

## Status Language

The screen is a ranked signal: three registers of loudness, so the normal state is quiet and a real fault is the only loud thing.

| Register | Look | Used for |
|---|---|---|
| Ambient | glyph and label, no fill | normal, off, in progress, live sending on |
| Attention | state tint and a 3px left bar | stale last-known value, blocked admission, unknown, a warning |
| Fault | solid fill (`--fault-solid`), at most two on screen | a failed dependency; E-STOP uses its own solid |

A fail-closed block is not a fault: it is the system working, so it is shown as Attention. Every state has a shape that no other state shares, drawn by `StatusGlyph` and `StatusBadge`, and a Korean label that is always present:

| State | Shape | Colour | Label |
|---|---|---|---|
| 정상 | ● | `--ok` | 정상 |
| 꺼짐 · 대기 | ○ | muted | 꺼짐 · 대기 |
| 진행 중 | ◔ | `--primary` | 진행 중 |
| 지연 (last known) | ◌ | `--warn` | 지연 · 마지막 값 N분 전 |
| 주의 | ▲ | `--warn` | 주의 |
| 차단됨 (safe) | ⊘ | `--warn` | 신규 진입 차단 |
| 미확인 | ? | `--unknown` | 미확인 |
| 장애 | ◆ | `--error` | 장애 |
| 긴급 정지 | ■ | `--estop` | 긴급 정지 |
| 실주문 전송 켜짐 | ▶ | `--live-solid` chip | 실주문 전송 켜짐 |

## Conventions

- **Time** is Korea Standard Time everywhere. `formatClock` (Intl, `Asia/Seoul`, 24-hour cycle) prints `MM-DD HH:mm:ss`; detail views add the year (`2026-12-10 00:00:00 KST`). UTC and the received clock appear on hover and in the evidence inspector. Relative age ("3초 전") is only shown beside an absolute time once it is older than a minute.
- **Numbers**: KRW as integers with thousands separators and the unit once in the header or label; exact decimal strings for price and quantity; percentages signed with two decimals and an arrow; masked amounts as a fixed-width placeholder with the sign and percentage still visible. Unknown renders as `—` with the title "미수신"; zero renders as `0`. Numerals are right-aligned in tabular figures.
- **Tables** use one row height each (32px dense by default), a sticky header, hairline rows without zebra, a unit in the header, and row expansion for evidence instead of a modal.
- **Evidence line clocks**: a clock a screen declares as required (live ops: 마지막 확정 봉, 잔고 관측, 수신) always renders and reads "기록 없음" when the projection has no value; only a clock the screen did not declare is omitted.
- **Read states** go through one primitive, `QueryState`: loading shows a skeleton and "조회 중" and never the empty copy; an error shows ◆, the cause, the raw message as a secondary detail, a retry button and the next automatic retry; an error that still holds data shows the data under an Attention strip with its age; empty says what the area is, why it is empty and the next step. An error is never rendered as empty or as "clean".
- **Provenance** travels with every result: `EvidenceLine` is one caption of run, model, policy and revision plus the observed and received clocks in KST.
- **Confirmation tiers**: reads need none; reversible actions (pause, resume) act inline; irreversible local actions (delete a paper session, prune and compact storage, revoke every grant, delete a schedule) use `ConfirmDialog`, which states what, how many and that it cannot be undone, names its button for the outcome ("세션 3건 삭제"), focuses cancel first and cancels on Escape; market-affecting actions (live sending, E-STOP, stopping a live session) keep their server-snapshot dialogs. The E-STOP dialog is the one irreversible action with no undo in this version: it opens with the consequence as the first thing read (cannot be undone, all LIVE trading on this data stays stopped including exits and stop-losses, the app does not exit positions), lists the held LIVE positions from the session list (unreadable or unknown ones are said so, never shown as none), takes no typed input, puts initial focus on cancel and needs one explicit confirm. **T3** is above T2 and is used once, for acknowledging an external deposit or withdrawal on a LIVE account (see Live ops): an action that changes the loss reference the safety limits are measured from and cannot be undone.

## The 4 Workspaces

### 1. `전략 · 백테스트` (`strategy`)

- **Pure AI Research Observer** — zero policy AST builders, JSON editors, candle collection forms, or backtest launchers.
- **Left Strategy Roster (`AI 등록 전략`)**: search and origin filters, the `"전체 백테스트 보기"` switch, `미참조 전략·백테스트 정리` and, for unreferenced `USER` policies, `삭제`. Each strategy card shows the human strategy name, plain-Korean indicator and rule summaries, backtest count and active paper/live counts. Every delete opens a T2 confirmation that names what goes and how many; the run delete lives in a `⋯` menu next to `CSV 내보내기`, not beside it. Counts read "—" until the list has loaded.
- **Read states**: policies, runs and the result bundle each use the shared read-state primitive. A failed read shows "불러오지 못했습니다" with retry and the raw message, never "등록된 전략이 없습니다" or "백테스트 결과가 아직 없습니다"; a failed refresh keeps the last values under an attention strip.
- **Main Backtest Viewer**: run and model selectors, `CSV 내보내기` (exact Decimal), a 6-card KPI strip (return and drawdown in the direction register with arrow and sign, net PnL, fees, fills/episodes, win rate; `num-lg` figures), then two caption rows. The evidence row names run, model, `policy@revision`, plan, input digest, run time and received time (KST). The assumptions row shows initial capital and the cost attribution unit; fee rate, slippage model, fill assumption and data period are not in the result projection yet (backend request B6) and read "—" instead of being guessed.
- **Chart (the centrepiece)**: price, equity and drawdown panes with a shared time axis. Axis labels are KST (a date at day boundaries, the clock inside a day; the crosshair prints the full KST instant), price ticks carry thousands separators and the pane titles say 원, the grid is horizontal hairlines only, candles, markers and the drawdown fill use `--dir-up` and `--dir-down` read from the theme, and one legend above the panes names up/buy, down/sell, EMA 20 and EMA 60. Axis text is 12px. The three panes share one padded time window by timestamp and one price-scale width so they stay aligned; the window is sized to the available height so no pane is cut off; the last value is printed in the pane header (decimal string) instead of an axis tag, and ticks within the outer 4% of the window print nothing so no label is clipped. Under privacy the equity axis and header are masked. TradingView's licence (Apache 2.0 with a requirement to name the product creator and link to tradingview.com) is met by one small notice under the chart, with the library's per-pane logo turned off. The notice is the library's own header text word for word ("TradingView Lightweight Charts™ Copyright (c) 2026 TradingView, Inc.") and the URL is printed as visible, selectable text, so it does not depend on a link opening inside the desktop webview.
- **Ledger**: `@tanstack/react-virtual` tabs (`체결 내역`, `주문`, `에피소드`, `시그널 · 차단 사유`) with KST times.

### 2. `모의투자` (`paper`)

- **Unified Real-Time WS + REST Gap-Recovery Observer** — zero manual paper-session creation or shadow-replay forms, and no `CAS #` or cryptic internal verification codes on cards.
- **One feed line** under the header translates `RealtimeFeedStatus` and `provider_recovery_progress` into plain Korean: normal flow `"실시간 Upbit WebSocket 수신 중 · 마지막 수신 N.N초 전 · 최근 1분 M건 유입"`, disconnect backfill with the scanned page count, and a failed read as `"시세 연결 상태를 확인하지 못했습니다"` (never "조회 중" forever). Recent catch-ups are listed under the session as `"단절 복구 완료: HH:MM 끊김 (…) → REST 확정봉 보충 후 실시간 WS 재개"`.
- **Read states**: the overview uses the shared read-state primitive. A failed read shows the failure with retry in the roster and the main pane and never "no sessions"; a failed refresh keeps the last session under an attention strip.
- **Roster and market table**: resolved strategy names with the truncated id as muted subtitle, `VIRTUAL / SIMULATED` labelling, an evidence line (session, `policy@revision`, start and last decision in KST, received clock), and one row per market (state, virtual equity with its direction-coloured return, realized and unrealized PnL, holdings, drawdown, fills, last finalized candle in KST, last realtime receipt) so figures line up. Routine controls are `일시정지`, `재개`, `종료`. Destructive actions are not beside them: `세션 삭제…` is in the session `⋯` menu, and `진행 중 세션 전체 종료` and `종료된 세션 전체 삭제` are in the roster-footer `⋯` menu. Each opens a T2 confirmation that names the count and that the action cannot be undone.

### 3. `실투자` (`live`)

- **`LIVE`-Only Upbit Real-Account Observer & Switchboard** — `MOCK` filters/rosters, manual session creation wizards, and manual baseline input forms are completely removed.
- **Real Upbit Account Surface**: balances (KRW & coins, average buy price, masked as `••••••` by default), open orders, closed orders, and reconciliation trigger.
- **`LIVE` Session Monitor & Debrief**: active/paused/stopped `LIVE` sessions, 4-card operational gate strip (33-bar market regime, risk & `ENTRY_QUOTA` usage gauges, UTC `00:00:00Z` day-baseline status, Private WS readiness), KST daily debrief (separating session-attributed PnL from total account equity movement, late-received fills, and Alexandria receipt status), plain-Korean decision reasoning (`decision_analysis_query`), owned open-order cancel, and session `일시정지 / 재개 / 종료`.

- **One read state**: the roster and the main pane share one status from the single bundle read. Loading shows skeletons, a failed read shows the failure with retry in both places and never "no sessions", and a failed refresh keeps the last known session under an attention strip.
- **Evidence line** under the session header: session id, `policy_id@revision_id`, last finalized candle, balance observation, server observation and received clocks, all KST with UTC on hover. The run model is not in the projection yet (backend request B5), so it is not printed.
- **Cause ladder** replaces the flat reason list in the readiness headline. Raw admission codes are grouped (two codes for one condition share a row), ranked root cause first (emergency stop; send switch, trading control and grant; account-flow mismatch; restart read-back; order and balance reconciliation; stale feed or candle gap; risk limits; session and policy state), equal ranks keeping the backend order; codes with different next steps keep separate rows (one row per recovery reason) so a step is never taken from the wrong code; and the first three causes are always shown, root first, each with its one-line next step and its raw code as copyable secondary text. Only the remainder sits behind an "외 N건" button that says how many are left (no button when there are three or fewer). An unknown code is printed as itself, never as "기타 사유": it ranks right after the emergency stop and the send/control/grant causes, is never collapsed behind "외 N건", and reads "알 수 없는 차단 사유 · 서버 로그를 확인하세요" with its raw code. The deposit fence (`LIVE_ACCOUNT_FLOW_UNRECONCILED`, `LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION`) reads "계좌 잔고가 장부와 다릅니다" and, when the optional `account_risk.external_account_flow` block is present, adds the unexplained difference as three labelled facts (amount, currencies, whether it can be acknowledged, and the blocked reasons when it cannot), the amount masked under privacy; the reconciliation tab shows acknowledged deposits and withdrawals as separate figures. The ladder table is client-side until the backend ships the reason catalogue (B1) and reconciliation fields (B4).
- **Remedies are typed and checked against the backend**: every sentence that maps a server code to a next step is a `Remedy` (`lib/liveops/remedy.ts`): a kind (`none`, `refresh`, `wait-server`, `operator:resume-session`, `operator:resume-trading-control`, `operator:acknowledge-flow`, `operator:server-setting`, `operator:new-session`, `exchange-manual`) plus a description of the condition, and the text is rendered from the two, so a reworded description cannot change the step. A market-affecting kind is used only where that step is what clears the code, which was read in the Rust emitter. The emergency stop is permanent in this version (no production path clears the latch, and every order send is refused while it is set, exits and stop-losses included, open exchange orders are not cancelled), so its text says there is no way to clear it, that nothing is sent meanwhile, and that a held position is handled at the exchange; it never implies a place where the latch can be lifted. A restart never leaves trading control running, so restart recovery names trading control as a condition (start or resume, in the "거래 제어" block of the live-ops screen) and is not a wait; a session that was paused stays paused when its reason clears. The server start-up policy (`LIVE_TRADING_DISABLED`) is never answered with the send switch: the text says where the setting lives (server flag `--live-order-control`, passed by the packaged app only with OAuth and "Trading MCP 노출" on, effective after a restart) without telling the operator to enable it. A new session on the same account and market takes over the position the app recorded and applies its own stop setting; it is offered only where it can start. A coin-quantity difference is never answered with an acknowledgement or a wait. Where the clearing step is unknown the sentence is a neutral description with the raw code. `lib/liveops/remedies.test.ts` is structural: it pins the kind per code in tables, fails when a code in a source registry or a Rust block or recovery enum has no row, and fails when a market-affecting kind appears outside a table.

- **One statement of a cause**: the ladder states why entry is blocked; the position line states the position only. The evidence line prints a declared clock the projection did not supply as "기록 없음" and carries the age of the last finalized candle; the clock is stated once, in KST, and never as a second stamp beside it.
- **Held position that is not evaluated**: a held position while the session is PAUSED or NEEDS_RECONCILIATION is announced in the Fault register (error tint and bar, an alert, "포지션 보유 중 · … 상태에서는 손절이 작동하지 않습니다 · 재개하거나 포지션을 정리하세요"), because such a session is not evaluated and nothing watches the stop-loss.
- **Acknowledging an external deposit or withdrawal (T3)**: offered only for a LIVE session, from the account-flow row of the cause ladder and from the reconciliation tab, and only while `external_account_flow.unexplained.acknowledgeable` is exactly true (a missing field is not a yes) and the read is fresh (the projection no older than two polls, 30 s, and the account read no older than the session's own `max_balance_age_seconds`). A session with no usable balance bound is not offered at all: freshness cannot be judged, so it fails closed. A blocked difference shows its `blocked_reasons` in Korean with the raw code secondary and no button; an old read shows its age and "새로 불러온 뒤 인정" instead of the button. The dialog states the direction in words (입금 / 출금) and the signed amount, which stays `••••••` until an explicit "금액 보기" even when privacy is on (never in a title, aria label or tooltip); it shows the adjusted reference now (server value) and after (one exact decimal addition on the two strings, labelled as computed here, shown only when the projection gave a reference); it lists the LIVE sessions on the account that the server records on (running, paused, needs reconciliation) with what the server does to each: running pauses, a session held for this account flow becomes paused, a session held for another reason keeps its state and reason, a paused one stays paused, and the real result is shown only from the response; and it says it cannot be undone. The operator types the amount: only digits are accepted (one decimal point only when the server amount has a fraction), anything else is rejected with a visible reason and never cleaned into a match, and the text is compared as an exact string with the server's `delta_krw` without its sign. A withdrawal adds a second statement checkbox, "이 금액은 내가 직접 출금한 것이며, 앱 밖에서의 매매 손실이 아닙니다", because a loss made outside the app looks exactly like a withdrawal. Focus starts on cancel, Enter does not confirm, and the confirm button names the outcome ("입금 300,000원 인정"). One request per dialog open: a fresh `request_id`, the session's sequence and the amount from the projection it was opened with, and at the moment of sending the live projection is checked again against them (same session, sequence and amount, offer still ready); if it moved, nothing is sent and the screen says nothing was sent. What the screen claims after an answer follows what is known: only a recognised pre-commit refusal says the session and reference are unchanged, with Korean text and the raw code; the server's `OUTCOME_UNKNOWN`, a transport failure and a response without a receipt are an unknown outcome (the code shown, the same `request_id` retried); any other server error shows its raw `error_code` and says only that the outcome is unconfirmed; a JSON-RPC invalid-params error ends the flow with its code (its message only while the amount is visible). The backend's free-text fix hint is never shown, because it embeds the message and can carry amounts. A refusal is terminal for its id and offers "새로 불러오고 닫기" only when a refresh can fix it; `LIVE_TRADING_DISABLED` is the process-level execution policy fixed when the server starts, so its text says it changes only with how the server is started and never points at the send switch (the cause ladder and the block-code labels keep the same distinction: `TRANSMISSION_BLOCKED` is the runtime switch, `LIVE_TRADING_DISABLED` is the server's start-up policy). The result is the server's and comes first (the standing warning banner is shown only before an answer): applied or replayed, each affected session as `previous → current` with whether it holds a position, and a Fault-register warning with per-session "재개" when a position is held; 재개 asks again in its own T2 dialog, is sent only with the sequence of a roster read that has just succeeded and only for a session that read shows paused, and a failed resume says whether the server refused (with its code) or the outcome is unknown. Nothing resumes by itself and there is no optimistic state: the ladder row disappears on the next read.
- **Trading-control permit ("거래 제어" block, T3 for start and resume, T2 for pause)**: a block under the readiness gate and its cause ladder (and, because it is account-wide, also in the empty state with no LIVE session and when the bundle read failed, where it keeps its own status read; the empty-state copy points to it), and the step that `operator:resume-trading-control` points to (admission blocked, trading control paused, live grant inactive, restart recovery). It shows the state, the sequence, the server's observed clock and how long ago it was received, and one row per action (시작 from 대기, 재개 from 일시정지, 일시정지 from 정상 가동) with why it is or is not offered. The status response carries no permitted-actions field, so availability mirrors the server's transition table (`lib/liveops/tradingControl.ts`, pinned for every state against every action in `tradingControl.test.ts`) and fails closed: nothing is offered with the emergency latch set (the text says there is no way to clear it here), with the server policy off (`DISABLED_BY_CONFIG`, naming `--live-order-control`), from a stale, failed or still-loading read, with an expired login, for start and resume from a session list that is old, failed or loading (the review is built from it; pause does not need it), from a state this build does not know, or for an action the server would refuse from the state shown. When nothing is offered for one reason, it is said once. While the policy is off the server hides the stored state behind "설정으로 비활성화", and the block says the stored state is not shown. The order-sending switch is not a condition, because the server does not check it. The permit never creates a session, never changes the send switch and never clears the latch, and the dialog says so. The review opens with the consequence: the LIVE sessions that are RUNNING and will be able to send orders the moment admission is permitted (from the session list read for this purpose, labelled "읽은 목록 기준" with its age and the server's counts; it says what the list shows, that it can be incomplete or changed, that it is cut off when the server counts more sessions than it returned, and that any RUNNING LIVE session can send once admission is permitted, and never states "none running" as a fact; an unreadable list says the effect is unknown), whether the send switch is on, off or not known, and that the server policy is on. Pause says sessions stay as they are, no new, exit or stop-loss order is approved, and held positions (quantity masked under privacy) have no stop-loss management while paused. Focus starts on cancel, Enter on the dialog sends nothing, and there is one request per open: a fresh `request_id`, the sequence of the status read the operator was looking at, and at the moment of sending the read is checked again (the action is still offered on the same state and sequence); if it moved nothing is sent and the screen says so. The desktop transport sends no approval token (the desktop attestation is the approval, as for the emergency stop). The answer is read from the response: a receipt naming this request and action with `ACKNOWLEDGED` shows two facts apart: this request's receipt (its own resulting sequence) and the current snapshot (state, sequence, observed clock); a replay returns the stored receipt with the CURRENT snapshot, so when they differ the headline is the current state, the request outcome is a secondary line ("이 요청은 받아들여졌지만 그 뒤 상태가 바뀌었습니다"), and no sentence says admission is permitted unless the current snapshot is RUNNING; a `DENIED` receipt is a normal response with the sequence unchanged, shown as the Korean reason with the raw `denied_code`; a response without this request's receipt is "결과를 확인하지 못했습니다", never success. An unknown outcome is never resent by itself and the dialog cannot be dismissed by Escape, the backdrop or the close icon while it is unknown (the request id would be lost); only the explicit "닫기 (결과 미확인)" closes it, and it says what that gives up: "지금 상태 새로 읽기" shows the current state and sequence while the uncertainty stays on screen, and only the explicit "같은 요청으로 다시 시도" reuses the same `request_id` and original sequence, which the server answers from its stored receipt. After a start or resume the operator verifies the receipt and the "정상 가동" state before starting a LIVE session.
- **A missing read is never worded as off, clear or none (live sending, latch, positions)**: the live-ops header badge has five states from `lib/liveops/sendState.ts`: 긴급 정지 발동, ON, OFF, 미확인 (with the reason, naming the shell read and this screen's read separately, and a last known value with its age) and 불일치. The bundle gives one answer, `live_send_state` (`ON`, `OFF` or `UNKNOWN`, with `source`, `observed_at_utc` and, for unknown, a `reason` code); the roster rows, the gate cell and the badge all follow it, and the plain `live_send_enabled` is never read (false for both OFF and unknown). `UNKNOWN`, a state this build does not know, and a bundle from an older server with no answer (typed optional at the contract boundary only) all read 미확인. The evidence line beside the badge names the source and its clock ("LIVE_ORDER_CONTROL · 12-10 12:00:00 KST 관측"); a value from `SESSION_READINESS` is shown in the Attention register as inferred from the session and not a control read. 불일치 is now only the shell's own control read (the top chip, polled separately) against the bundle's answer, because they are taken at different times or from different reads: right after a change one of them is simply older, so a difference first reads "전송 상태 확인 중" in the ambient register while both are read again (once, at the moment it is first seen, bounded by one poll interval), and only a difference that survives a read taken after it was first seen says "전송 상태 불일치" in the Attention register with both values and both ages ("상단 켜짐 (3초 전) · 이 화면 꺼짐 (3초 전)", ages from the control's own `observed_at_utc` when it gave one), choosing neither. The latch is the OR of both reads. Every roster row and the session header word the switch from this same resolved state, never from the server's pre-worded `mode_label` or `combined_label`: the mode (LIVE or MOCK) comes from the typed session mode and the send part from the state (ON, OFF, 미확인 for unknown or disputed, 확인 중 while re-reading), so a row cannot say OFF while the badge says ON. After any change to the send switch or trading control (the send-switch dialog including an unknown outcome and a receipt read-back, the emergency stop including a failure, the trading-control permit, a session pause, resume or stop, an account-flow acknowledgement) the control statuses, the session list and the live-ops bundle are re-read together (`invalidateControlReads`). The position-management banner uses the reconciled value: for a held LIVE position an unknown switch or admission state is an at-risk reason, never a quiet "managed". The roster says "실거래 세션이 더 있습니다. 진행 중인 세션을 먼저, 100개까지만 표시합니다." in the Attention register when `roster_truncated` is true and shows its count as "100+", and that the server did not say whether the list is whole when it is absent. The live-send modal says "확인 중" or "조회 실패" until its read answers, offers neither direction, and marks a value kept after a failed refresh as the last known one. The emergency-stop dialog says "none held" only for a session list whose counts say it is whole. `components/unknown-display.test.tsx` renders each affected component with the read missing (including an `UNKNOWN` answer and an older server) and fails if "전송 OFF", "꺼짐", "포지션 없음" or "정상" appear.
- **Position protection card** under the management banner while a position is held, an inset card (its own surface, not aligned to the gate grid): average fill (with the strategy reference price beneath), stop trigger with its armed state, liquidation estimate, the account's base balance, and unrealised PnL, each figure in `num-lg`. Prices are printed digit for digit and masked under privacy; a price the projection did not carry is "—", never zero. Session-attributed quantity, mark price and PnL are not in the projection (backend request B3), so PnL shows "—" and the quantity is labelled as the account balance.
- **Direction values** (`DirectionValue`): a gain or loss uses the direction tokens (red up, blue down) with an arrow and a sign; under privacy the amount is masked and the percent stays.
- **Rule rows** in the decision detail show the verdict with its backend tone as a glyph (an unmet rule is never red). Structured current value and distance to trigger wait on backend request B7; the one comparison column prints the backend's own text meanwhile.

- **Blotter tabs** use the shared table conventions (body 13px rows, caption headers that never wrap, KST clocks). Orders show amount, executed quantity with trade count, fee (exact, never rounded to whole won) and the order id as selectable text; the cancel rule is one body-size sentence above the table instead of an 11px footnote, and a row only says "취소 불가". An order's limit and average fill price are not in the order projection. The daily review lists every figure it could not compute by name, each with its raw code as secondary text; a code the app does not know is printed as itself and flagged. The reconciliation tab shows the debrief's balance reconciliation for the review date: a missing result reads "확인 불가", never a match, and the time of the last reconciliation waits on backend request B4.

### 4. `서버 · 시스템` (`system`)

- **Runtime & Tunnel Panel**: Tauri host lifecycle (`시작`, `재시작`, `중지`), public domain, local port, auth mode, trading-MCP exposure settings, bounded backend log tail, and in-memory OAuth owner login code copy.
- **Anchor navigation**: a row of buttons under the header scrolls to each panel (`서버 · 터널`, `OAuth 클라이언트`, `저장소`, `데이터셋 · 수집 스케줄`); every panel is a labelled section.
- **Read states**: each list (OAuth clients, storage usage, datasets, schedules) uses the shared read-state primitive. A failed read shows "불러오지 못했습니다" with retry and the raw message; the OAuth list never says "깨끗함" or "없습니다" for a read that failed, and counts read "—" until loaded.
- **OAuth Clients Panel**: lists connected clients and grant counts with per-client `회수 · 삭제`, `토큰만 끊기` (reversible, direct) and `전체 회수 · 목록 비우기`.
- **Storage Health Panel**: effective DB + WAL gauge against the `8 GiB` cap, growth sampling, online backup, WAL checkpoint, `물리 압축 (VACUUM)` and `SQLite 일괄 정리 + 물리 압축`. Maintenance actions are outline buttons, never primary, and each opens its T2 dialog; the panel leads with state. Storage figures carry a Korean name with the technical name secondary (주 DB Main DB, 쓰기 로그 WAL, …); transport and runtime chips are Korean with the raw enum in the hover text; real identifiers and scopes stay verbatim in mono.
- **Datasets & Schedules Panel**: dataset inventory and collection schedules with `일시중지 / 재개` direct and every delete or prune confirmed.
- **Confirmations (T2)**: prune-all with VACUUM, revoke-all, per-client revoke and delete, schedule delete, inactive-schedule prune, dataset delete and unreferenced-dataset prune each open a dialog that names the outcome and the count and says it cannot be undone. Where the count cannot be known before running (prune-all touches jobs, schedule history and stopped sessions) the dialog says so; a dry-run preview waits on backend request B8.

## Do's and Don'ts

### Do

- **Do** keep exact policy, run, model, revision, dataset, market, window, cost, and capital identity intact across views and CSV exports.
- **Do** lead with human-readable Korean strategy names, plain-Korean continuity/decision summaries, and `tabular-nums` Decimal values.
- **Do** keep the raw JSON/hash detail inspector collapsed by default (`⌘I`) and balance privacy masking ON by default.
- **Do** surface offline, recovering, stale, blocked, and confirmed-zero states honestly without fabricating numbers.
- **Do** keep `LIVE SEND` visibly separated, OFF after every boot, and paired with explicit confirmation; `E-STOP` copy says it cannot be undone in this version and that no order, exits included, is sent while it is set.

### Don't

- **Don't** add manual policy authoring, candle collection, backtest/session creation, or 2-step delete-token forms back into the desktop observer UI.
- **Don't** surface retired `MOCK` automation creation or `evidence_register` workflows in the workstation.
- **Don't** average or merge curves from different policies, markets, evaluation windows, cost assumptions, or capital modes.
- **Don't** coerce missing/unavailable Decimal values to `0` or export display-rounded numbers as CSV source data.
- **Don't** expose ad-hoc exchange order submission, transfers, withdrawals, or asset liquidation in the desktop GUI.
