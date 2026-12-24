---
name: Sky Backcraft v3 Quant Observer Workstation
description: A Tauri v2 + React 19 / TypeScript macOS supervisor desk drawn as a record-catalogue sleeve (matte ground, hairline ink, square corners) for AI-authored strategies, real-time WS+REST paper trading, and LIVE Upbit operations. Read-first and fail-closed.
colors:
  background: "light-dark(#f2f2ee, #0b0b0c)"
  sidebar: "light-dark(#f2f2ee, #0b0b0c)"
  surface: "light-dark(#f2f2ee, #0b0b0c)"
  card: "light-dark(#f2f2ee, #0b0b0c)"
  elevated: "light-dark(#fbfbf8, #18181a)"
  hairline: "light-dark(#d3d3cc, #2a2a2b)"
  border-control: "light-dark(#73736d, #7c7c78)"
  text-primary: "light-dark(#0b0b0c, #f2f2ee)"
  text-secondary: "light-dark(#4c4c48, #a3a39d)"
  meta: "light-dark(#5e5e59, #8f8f89)"
  accent: "light-dark(#0b0b0c, #f2f2ee)"
  ok: "light-dark(#146e42, #4cc38a)"
  warn: "light-dark(#8a5200, #e5a93c)"
  error: "light-dark(#b32417, #ef6b6b)"
  unknown: "light-dark(#6d3fd1, #a87ffb)"
  direction-up: "light-dark(#c62828, #ff6b6b)"
  direction-down: "light-dark(#1d4ed8, #6ea8ff)"
  book-paper: "light-dark(#0a7c8c, #27c3d9)"
typography:
  sans:
    fontFamily: '-apple-system, BlinkMacSystemFont, "SF Pro Text", "Apple SD Gothic Neo", "Segoe UI", sans-serif'
    fontSize: "14px"
    lineHeight: "22px"
    fontWeight: 400
  title:
    fontFamily: '-apple-system, BlinkMacSystemFont, "SF Pro Text", "Apple SD Gothic Neo", "Segoe UI", sans-serif'
    fontSize: "22px"
    lineHeight: "30px"
    fontWeight: 600
  caption:
    fontFamily: '-apple-system, BlinkMacSystemFont, "SF Pro Text", "Apple SD Gothic Neo", "Segoe UI", sans-serif'
    fontSize: "13px"
    lineHeight: "18px"
    fontWeight: 400
  numeric:
    fontFamily: '"Archivo", -apple-system, "Apple SD Gothic Neo", sans-serif'
    fontSize: "14px"
    lineHeight: "22px"
    fontWeight: 500
    fontFeature: "tabular-nums"
  numeric-large:
    fontFamily: '"Archivo", -apple-system, "Apple SD Gothic Neo", sans-serif'
    fontSize: "22px"
    lineHeight: "30px"
    fontWeight: 600
    fontFeature: "tabular-nums"
  figure:
    fontFamily: '"Archivo", -apple-system, "Apple SD Gothic Neo", sans-serif'
    fontSize: "60px"
    lineHeight: "64px"
    fontWeight: 500
    fontFeature: "tabular-nums"
rounded:
  control: "0px"
  panel: "0px"
  modal: "0px"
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

- **Primary** `--foreground` (`#ebedf0` / `#17191d`), **Secondary** `--muted-foreground` (`#969da8` / `#4f5664`), **Meta** `--meta` (`#8a919d` / `#5f6775`) for timestamps, captions and units. All three are at least 4.5:1 on card, elevated and background surfaces. On a state tint, secondary text uses `--foreground` or `--muted-foreground`, never `--meta`.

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

The Tauri v2 main window opens at **1440×900** with a **1200×780** minimum size (`desktop/src-tauri/tauri.conf.json`) and closes to the macOS menu-bar tray so the background `backcraft` server continues running until explicitly quit.

### Shell Zones

1. **Top Authority & Safety Rail**:
   - Workspace context label, `⌘K` Command Palette trigger, dark/light theme toggle, then the status chips in order of risk: default-ON Balance Privacy Mask (`••••••`) toggle, realtime connection chip, global **`LIVE SEND`** modal switch (default OFF) and **`E-STOP`** modal trigger, and the **`⌘I`** toggle for the on-demand detail inspector.
   - A full-width strip sits under the rail only when something changes or fails: for the first 60 seconds after live sending turns on (a one-time announcement; afterwards the chip alone carries the armed state), for an emergency-stop latch, for expired authentication and for a stale control read. A control read is stale when its last answer is older than 20 s, even while a new read is still in flight: a hung read never keeps the rail "재검증 중" (the same bound as the `실거래` bundle read). The normal armed state is therefore quiet and a real fault is the loudest thing on screen. When the last known state of live sending is ON and the control read fails or goes stale, the chip keeps the ON identity with its age ("실주문 전송 켜짐 · 갱신 N초 전", plus "· 조회 실패" only when the read failed) and the strip returns in the Fault register saying the state is unverified and was last known ON; a switch that was never read stays "미확인" and is never shown as OFF.
2. **Left Activity Bar (6 Workspaces, supervisor desk)**: `홈` (`now`), `실거래` (`activity`), `계좌` (`account`), `연구` (`research`), then after a divider `연결` (`connection`) and `설정` (`settings`). Collapsible (`176px` / `56px`); icons are `lucide-react`. The only badge is `◆N` on `지금` for LIVE sessions that need reconciliation. The old per-count footer and SQLite quota bar are gone.
3. **Center Observer Canvas**:
   - Dedicated to the active tab with clean split panes, high-legibility KPIs, synchronized charts, and 1-click safe cleanup controls.
4. **On-Demand Raw Detail Inspector (`상세 원문 보기`, `⌘I`)**:
   - **Collapsed by default (`inspectorOpen = false`) at all viewport widths.** Opens only when the user presses `⌘I` or clicks an explicit inspect button to view raw JSON, immutable IDs, SHA-256 digests, or detailed condition mappings.
5. **Bottom Telemetry Footer and the `웹소켓` Workspace**:
   - Persistent compact status strip using the same connectivity vocabulary as the rail chip (`실시간 수신 중`, `계좌 연결됨`, control confirmation age); clicking it opens the `웹소켓` workspace, which shows, per feed (`시세`, `계좌`), the state in Korean, `received_event_count`, `events_last_60s`, `disconnect_count`, `last_reconnect_duration_ms`, `total_downtime_ms`, the `recent_reconnects` timeline in KST, per-subscription readiness, and the account-connection restart. Throughput is drawn as one lane per feed from that feed's own history; a bar is red only when that feed's own bucket was disconnected, so a healthy market feed is never painted as a fault by the account feed. Only when neither feed reports a history does the workspace fall back to a single merged series, labelled as merged and drawn in the attention colour.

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
| 갱신 N분 전 (last known) | ◌ | `--warn` | 갱신 N분 전 |
| 주의 | ▲ | `--warn` | 주의 |
| 차단됨 (safe) | ⊘ | `--warn` | 신규 진입 차단 |
| 미확인 | ? | `--unknown` | 미확인 |
| 장애 | ◆ | `--error` | 장애 |
| 긴급 정지 | ■ | `--estop` | 긴급 정지 |
| 실주문 전송 켜짐 | ▶ | `--live-solid` chip | 실주문 전송 켜짐 |

## Conventions

- **Time** is Korea Standard Time everywhere. `formatClock` (Intl, `Asia/Seoul`, 24-hour cycle) prints `MM-DD HH:mm:ss`; detail views add the year (`2026-12-10 00:00:00 KST`). UTC and the received clock appear on hover and in the evidence inspector. Relative age ("3초 전") is only shown beside an absolute time once it is older than a minute.
- **Numbers**: KRW as integers with thousands separators and the unit once in the header or label; exact decimal strings for price and quantity; percentages signed with two decimals and an arrow; masked amounts as a fixed-width placeholder with the sign and percentage still visible. Unknown renders as `—` with the title "미수신"; zero renders as `0`. Numerals are right-aligned in tabular figures.
- **Register** is 경어체 in the 합니다체 form everywhere in the desktop UI: sentences end in ~습니다 / ~ㅂ니다 / ~습니까, an imperative is ~십시오 (never 해요체 ~세요/~해요/~죠/~네요, never 반말 ~다), and labels, buttons and badges stay short nouns or verb stems ('저장', '재시도'). A vitest scan (`src/lib/korean-register.test.ts`) enforces the forbidden endings.
- **Tables** use one row height each (32px dense by default), a sticky header, hairline rows without zebra, a unit in the header, and row expansion for evidence instead of a modal.
- **Evidence line clocks**: a clock a screen declares as required (live ops: 마지막 확정 봉, 잔고 관측, 수신) always renders and reads "기록 없음" when the projection has no value; only a clock the screen did not declare is omitted.
- **Read states** go through one primitive, `QueryState`: loading shows a skeleton and "조회 중" and never the empty copy; an error shows ◆, the cause, the raw message as a secondary detail, a retry button and the next automatic retry; an error that still holds data shows the data under an Attention strip with its age; empty says what the area is, why it is empty and the next step. An error is never rendered as empty or as "clean".
- **Provenance** travels with every result: `EvidenceLine` is one caption of run, model, policy and revision plus the observed and received clocks in KST.
- **Confirmation tiers**: reads need none; a reversible setting (a collection schedule's pause and resume) acts inline; irreversible local actions (delete a paper session, prune and compact storage, revoke every grant, delete a schedule) use `ConfirmDialog`, which states what, how many and that it cannot be undone, names its button for the outcome ("세션 3건 삭제"), focuses cancel first and cancels on Escape; market-affecting actions (live sending, E-STOP) keep their server-snapshot dialogs; pausing, resuming or stopping a session, LIVE or paper, always asks through `SessionControlDialog`. The E-STOP dialog is the one irreversible action with no undo in this version: it opens with the consequence as the first thing read (cannot be undone, all LIVE trading on this data stays stopped including exits and stop-losses, the app does not exit positions), lists the held LIVE positions from the session list (unreadable or unknown ones are said so, never shown as none), takes no typed input, puts initial focus on cancel and needs one explicit confirm. **T3** is above T2 and is used once, for acknowledging an external deposit or withdrawal on a LIVE account (see Live ops): an action that changes the loss reference the safety limits are measured from and cannot be undone.

## Catalogue Sleeve (decision 2026-12-19)

The owner chose this look from a five-way decision page after rejecting the first supervisor-desk build as ugly: no graph, flat grey boxes, dead space, small text. It replaces the visual values of **Colors**, **Typography** and **Shapes** above wherever they differ; the status language, the safety conventions and the Supervisor Desk rule below are unchanged. `desktop/ui/src/index.css` is the source of truth for every value.

- **World**: a record-catalogue sleeve. Matte ground, one plot in hairline ink, every figure coded and labelled. It lends type, palette, density and one signature move; layout, navigation and controls stay standard.
- **Ground and ink**: dark is `#0b0b0c` ground with `#f2f2ee` ink; light is the designed inversion, `#f2f2ee` paper with `#0b0b0c` ink, not an automatic flip. `--background`, `--sidebar`, `--content` and `--card` are the same colour: regions are separated by a 1px hairline (`--border`), never by a grey fill. Only `--elevated` (menus, tooltips, modals) is a step lighter.
- **No decorative chroma**: `--primary` is the ink itself. Colour appears only where it already means something: red up and blue down (`--dir-*`), state colours, amber for live sending, red for the emergency stop, and `--book-paper` (cyan) as the paper book's code next to `--live-edge` (amber) for the live book. A colour block always has a text label beside it.
- **Corners**: square. Every radius token and Tailwind radius is 0; only status dots stay round.
- **Type**: the scale is one step larger than before: caption 13/18, body 14/22, section 16/22, title 22/30, display 34/40, and `text-figure` 60/64 for the one hero figure of a screen. 13px is the floor for metadata; Korean sentences and labels on the home screen are 14px or more. Figures and Latin codes use the self-hosted Archivo (`public/fonts`, variable weight and width, OFL): `.num` at normal width, `.figure` extended to 125% at weight 500 for the hero figure, which steps down in size as the amount gets longer; Korean text stays on the platform face and is never wide-tracked.
- **Amounts are visible on open** (owner decision). The rail toggle still masks every KRW amount; tests that exercise masking start from `initialBalanceMasked`.
- **Home (`홈`, workspace id `now`)** is the main dashboard. Order: the mode line as the page heading (tinted only when the owner is needed, with a link to the owner items when there are any); the money view; then the frozen human-zone blocks (내가 할 일, 실거래 승인), the two books and the session table.
- **Money view** (`NowHero`): three ruled columns. Left: today's paper profit and loss as the hero figure, the window total, paper equity, then the paper and live books as two labelled lists. Live and paper are never added together. Centre: the day curves. Right: the AI's last six fills (side, market, KRW amount moved, time and unit price) with a button that opens that paper session's candle chart in 연구 > 모의투자. The curve read refreshes once per 5-minute bucket. A book with no closed trade and no running session is one sentence, and the detailed books sit behind "장부 자세히".
- **Day curves** (`PnlWaveform`, the signature move, home only): one line per KST day from `POST /desktop/ui/pnl-waveform`, oldest at the top, newest at the bottom in full-weight ink. All days share one vertical scale and reach at most 0.85 of a row toward a neighbour, so a day never ends on another day's rule. Nothing is filled, so a loss hanging under its baseline is never hidden by another day. Rows are the days that have data: a missing day has no row, and a day without fills is labelled "거래 없음" and draws only its rule. Each row prints its date and result as text (the table view), fills sit on the curve as red buy and blue sell dots, and hover gives day, time and value.
- **Session screens keep the real chart** (owner instruction): live and paper sessions show candles with buy and sell markers, never the day curves.
- **Not built yet**: a live-account equity figure for the idle state (no read exists without a private Upbit call) and a cross-session feed of AI decisions with reasons.

## Supervisor Desk (decision 2026-12-18)

The desk replaces the per-feature workspaces. A person does four things: know, release, check, stop. The AI runs the account and the strategy lifecycle over MCP/CLI; the screens read.

**Rule**: if the AI can do it over MCP, the UI has no button for it and shows only the read-out. A control stays only when it is desktop-only, CLI-only or a human decision. Never invent a write: the public market feed has no restart route, so its panel says "자동 재연결" and has no button.

**Human zone (the only buttons)**: emergency stop and its **clear**, the live-send switch, trading-control resume/pause, account-feed restart, account sync (`계좌 동기화`), position release, owned-order cancel, outflow acknowledgement, and everything in `설정` (Upbit key, data root, AI connection revoke, storage backup/prune/compact, resource delete, collection schedule pause/resume, paper stop-all). Also a person's, by owner decision 2026-12-22: pause, resume and stop of one session (below). Removed from the UI because the AI does them: LIVE and paper session start, order reconcile, inflow acknowledgement.

**Screens**
- `홈` (was `지금`): one mode sentence (`mode.ts`, pure), the owner's to-do list (server `next_action.who`, E-stop clear, send switch off while running), `실거래 승인` (send switch and trading control), the two P&L books, sessions (active first, ended folded).
- `실거래` (`activity`): server status band, session chart with BUY/SELL markers (`POST /desktop/ui/session-chart`), "AI가 한 일" timeline (identical decisions fold into `판단 유지 × N`), orders, collapsed daily review. Evidence opens in the `⌘I` inspector.
- `계좌`: cash, capital and limits, holdings (unknown is "확인 중", never 0), external flows, sync, position release.
- `연구`: `전략 · 백테스트` and `모의투자` tabs, read-only, paper chart with fill markers and trade stats.
- `연결`: public and private feed side by side, readiness, reconnect history, account-feed restart.
- `설정`: Upbit key, data root, AI connection, local server and tunnel, storage and backup, collection schedules, cleanup.

Faults rise and normal is quiet: the strip under the rail shows only a change or a failure; the live-send strip announces for 60 seconds and then the top chip carries it.

**Session pause, resume, stop (owner decision 2026-12-22, an exception to the rule above).** One row for the selected session, never in the roster rows, the command palette or across desks: on `실거래` directly under the status band, on `모의투자` in the session summary card. It shows `세션 일시정지…` or `세션 재개…` by state, and `세션 종료…`; an ended session has no row, and when the band carries `세션 재개…` the row does not repeat it.
- An action the server would refuse is disabled with its reason beside it. LIVE reads the server's `account_risk.capabilities` (plus the emergency latch and fresh balance and feed for a resume); paper follows the store's transitions, so a `RECOVERY_REQUIRED` session resumes only from `FEED_GAP`.
- Every action opens `SessionControlDialog` (`OperatorCommandDialog` without a reason field), which names the desk, strategy, market and session and says what the action does not do. At confirm the session is read again: the request carries that read's sequence, and nothing is sent if the read fails or the action is no longer accepted. An unknown outcome is retried only under the same `request_id`. The commands are `automation_session_write` and `paper_session_write`.

**How old a read is (owner decision 2026-12-22).** Freshness is worded as the time since the last successful read, never as a bare "오래됨" or "미갱신": a chip says "갱신 59초 전" (`refreshedAgo`) and a sentence says "갱신한 지 59초 지났습니다" (`sinceRefresh`), both in `components/ui/RelativeTime.tsx`. The warning tone and what an old read withholds are unchanged. A read that never succeeded has no age and says it could not be confirmed.

Session reads refresh on their own poll (LIVE 15 s, PAPER 30 s), on a feed-health change and after operator actions. The 5 s status heartbeat no longer triggers them: the status payload carries feed health only, and each refresh occupies the single storage thread.

**Live safety displays on `실거래` (decision 2026-12-22).** Two displays lost their screen when the old LiveOps workspace was removed. They now live on `실거래` (`ActivityWorkspace`), the only screen that reads the per-session bundle with its band and `dashboard`, and nowhere else:
- **Stop readiness**: `PositionProtectionCard` sits between the status band and "자세히". It shows `dashboard.protection_availability` through `protectionView` (READY, BLOCKED with every blocker in Korean, unknown). It is shown for a LIVE session when the server answers READY or BLOCKED. An unknown answer is shown unless the account is confirmed flat (a fresh zero balance). The server's "strategy holds nothing" is shown only while the account still holds the coin. An absent assessment or a failed or stale read is unknown or "마지막 관측값", never ready, off or zero. A placeholder read while a decision or date is picked keeps the card (the assessment depends on neither), and its own `observed_at` is still aged against the 20 s bound.
- **Band overlay**: `overlayBand` replaces the server sentence when this screen knows better. In order: the shell's emergency latch, an expired sign-in, a failed read (a first read that failed points at no last value), a stale read (no successful read for 20 s), a missing status, then send reads that disagree (RUNNING only). Its inputs come from the bundle query (`classifyControl` over `dataUpdatedAt`), `useControlSnapshot` and `resolveSend` with no settling wait. It is never calmer than the server sentence. The first read of a session shows no band rather than a false unknown.
- **Update 2026-12-22 (review fixes)**: a read still in flight past the 20 s bound counts as stale, its refresh is enabled again and cancels it, and the bundle read itself aborts after 20 s. Over a last status that was an alert or error tone, an unconfirmed band keeps `role="alert"` and the error tone and names that last status. The shell's fresh emergency latch also replaces a server `EMERGENCY_STOPPED` whose read failed, went stale or lost its sign-in. A server `RESUME` opens the session-resume confirmation, and is disabled with the same reason as the session controls when this screen would not send it.

**Order risk verdicts (decision 2026-12-22).** The desktop shows the server's entry-guard verdict (the stored refusal reason, in Korean, on the `실거래` timeline row) and never computes its own orderbook risk estimate: the order book panel shows market data only.
- The 5-second clock that ages the read is local to these two cards, so the chart and timeline do not re-render on each tick.
- Fixtures: `?ws=activity&data=hard&session=automation-run-eth-11` shows READY, `-xrp-12` shows BLOCKED and `-sol-13` shows unknown. `data=readfail` fails every bundle read after a session's first one, which takes the next 15 s poll.

Review without a server: `desktop/ui/fixtures.html` (`?scene=running|estop&ws=<id>&theme=`) renders the real app against canned reads (`src/fixtures/fakeClient.ts`). It is excluded from the production build.

The sections below (`Home`, `The Other Workspaces`) describe the earlier layout; where they disagree with this section, this section wins. Component-level rules (status language, units, unknown-is-not-zero) still hold.

## Home (`홈`)

- **A dashboard, not a definition list**: status first in one calm column. Under the header sits the 집계 notice, then two separate books, `실투자` (primary: wider column, `display` P&L figure, solid frame) and `모의투자`, side by side from `xl` and stacked below it. The two are never summed and no figure is shared between them.
- **Per book, top to bottom**: a single segmented session strip (실행 중 / 일시정지 / 확인 필요 / 그 외, each with its count in the legend); the P&L headline (net 실현 손익 large, signed with ↑/↓ in the direction register, 미실현 and 합계 quieter); then 거래 통계 with the sample size ("청산된 거래 N건") beside it and a muted "표본이 적어 참고용" chip under 30 closed trades.
- **Win count against win money** is the core idea and is one pair of 100%-stacked bars: `횟수 기준` (이김 ↑ red, 짐 ↓ blue, 본전 = grey, by count) and `금액 기준` (총이익 ↑ against 총손실 ↓, by KRW). One plain sentence under the pair says how they differ ("이긴 횟수는 적지만 번 금액이 잃은 금액보다 큽니다") and is omitted when an amount is unknown. Three KPI tiles (승률, 거래당 기대값, 평균 손익비) each carry a one-line hint and the sample size. 손익비 is a **bullet bar**, not a gauge: scale 0 to 3.0 on three neutral bands (1.0 미만 손실, 1.0–1.5 얇음, 1.5 초과 견고), a bar for the value and a full-height 1.0 break-even line, with the reading also printed as text. No radar, donut or invented equity curve: the projection has no time series.
- **Never colour alone**: every bar is one `role="img"` whose Korean `aria-label` states the numbers, and a legend repeats each value as text with a ↑ ↓ = mark. Widths ease over 200ms and the global reduced-motion rule makes them instant. Bars follow the privacy mask for amounts.
- **Unknown stays unknown**: a missing amount or ratio is "산출 불가" with its reason in Korean, never `0` and never an empty bar; a book with no closed trades says "아직 청산된 거래가 없습니다"; a failed trade fold ("거래 통계를 계산하지 못했습니다") is not called empty.
- **집계 notice in Korean**: the server's English notes and reason codes are translated by `overviewNotes.ts` into two lists, "집계에서 빠진 것" (Attention strip) and "참고" (quiet). A string the table does not know reads "알 수 없는 안내" (a code, "알 수 없는 사유"); the server's original text is shown only under the closed `자세히 · 서버 원문` disclosure.

## The Other Workspaces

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
- **Roster and market table**: resolved strategy names with the truncated id as muted subtitle, `VIRTUAL / SIMULATED` labelling, an evidence line (session, `policy@revision`, start and last decision in KST, received clock), and one row per market (state, virtual equity with its direction-coloured return, realized and unrealized PnL, holdings, drawdown, fills, last finalized candle in KST, last realtime receipt) so figures line up. The selected session's `세션 일시정지…`, `세션 재개…` and `세션 종료…` are in its summary card, each behind its confirmation. Deleting sessions and ending or clearing them all are in `설정` > `정리`, not beside them. Each opens a T2 confirmation that names the count and that the action cannot be undone.

### 3. `실투자` (`live`)

- **`LIVE`-Only Upbit Real-Account Observer & Switchboard** — `MOCK` filters/rosters, manual session creation wizards, and manual baseline input forms are completely removed.
- **Real Upbit Account Surface**: balances (KRW & coins, average buy price, masked as `••••••` when the privacy mask is on), open orders, closed orders, and reconciliation trigger.
- **`LIVE` Session Monitor & Debrief**: active/paused/stopped `LIVE` sessions, 4-card operational gate strip (33-bar market regime, risk & `ENTRY_QUOTA` usage gauges, UTC `00:00:00Z` day-baseline status, Private WS readiness), KST daily debrief (separating session-attributed PnL from total account equity movement, late-received fills, and Alexandria receipt status), plain-Korean decision reasoning (`decision_analysis_query`), owned open-order cancel, and session `일시정지 / 재개 / 종료`.

- **Status band (server-computed)**: the first thing under the session header answers "what state is this and what do I do now" in one card, and the sentence is the server's, not the desktop's: the bundle's `live_status` (the same `LiveStatusProjection` the AI reads through the `live_status` tool) carries the state, a plain-Korean headline and cause, an `alert` flag, the one next action and who can take it, and the desktop derives none of it. The title is `headline_ko`, the cause is `cause_ko`. There is **one primary button at most**, labelled by the server, mapped to an existing, separately confirmed flow (`RELEASE` the position-release dialog, whose quantity is the target session's own roster value because the sentence carries no amounts; `ACK` the account-flow acknowledgement, with its typed-amount confirmation unchanged; `REFRESH` a bundle re-read; `RESTART_ACCOUNT_FEED` only navigates to the 웹소켓 workspace, where the existing "계좌 연결 재시작" button with its fences and cooldown lives, and the band never sends the restart itself; `RESUME` the session-resume confirmation (`SessionControlDialog`)); `NONE` shows no button. A step the server does not enable stays visible and disabled with its `disabled_reason_ko` beside it; a step the server enables but this screen cannot open from what it has read (no roster quantity, no fresh acknowledgement offer, a different session) is disabled with a plain reason instead of a dead button. A caption "누가 할 수 있나요" names who can act: `NONE` 지금 할 일 없음, `AI` AI가 합니다, `AI_OR_OWNER` AI 또는 직접, `OWNER_DESKTOP` 직접 · 데스크톱에서만. Tone follows the state from one small table in the component (Attention register, never a solid fill) and a server `alert` (a held position nothing protects) is always the error tone and `role="alert"`; no raw wire code is ever printed in the band. A small client-only overlay may replace the band, in the same card, for what only this screen can know and without asking the server: the bundle is still loading or missing, the last read failed or went stale, the sign-in expired, the top chip and this screen disagree about live sending (which only withholds a calm RUNNING), or the shell has latched an emergency stop the server status does not yet say. Unknown reads offer a refresh and never a calm word.
- **Holdings facts**: the facts row shows exactly two holding numbers from `live_status.holdings`, each as the server sent it: "실제 보유 {symbol}" (the account balance including locked quantity) and "AI가 산 {symbol}" (the strategy's own quantity over the account's LIVE sessions on the market), with the real base asset code. A number the server could not read is "알 수 없음" in the unknown colour with the server's `unavailable_reason` beneath, never zero, and there is no subtraction or "directly bought" figure on screen. Both are masked under the privacy mask.
- **Details disclosure ("자세히")**: everything dense (readiness, rules, decision reasoning, order records, trading control) sits behind one closed disclosure that mounts nothing while closed. The server's `detail_codes` (raw reason codes and ids) are listed there as a plain list and nowhere else.
- **One read state**: the roster and the main pane share one status from the single bundle read. Loading shows skeletons, a failed read shows the failure with retry in both places and never "no sessions", and a failed refresh keeps the last known session under an attention strip.
- **Evidence line** under the session header: session id, `policy_id@revision_id`, last finalized candle, balance observation, server observation and received clocks, all KST with UTC on hover. The run model is not in the projection yet (backend request B5), so it is not printed.
- **Cause ladder** replaces the flat reason list in the readiness headline. Raw admission codes are grouped (two codes for one condition share a row), ranked root cause first (emergency stop; send switch, trading control and grant; account-flow mismatch; restart read-back; order and balance reconciliation; stale feed or candle gap; risk limits; session and policy state), equal ranks keeping the backend order; codes with different next steps keep separate rows (one row per recovery reason) so a step is never taken from the wrong code; and the first three causes are always shown, root first, each with its one-line next step and its raw code as copyable secondary text. Only the remainder sits behind an "외 N건" button that says how many are left (no button when there are three or fewer). An unknown code is printed as itself, never as "기타 사유": it ranks right after the emergency stop and the send/control/grant causes, is never collapsed behind "외 N건", and reads "알 수 없는 차단 사유 · 서버 로그를 확인하세요" with its raw code. The deposit fence (`LIVE_ACCOUNT_FLOW_UNRECONCILED`, `LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION`) reads "계좌 잔고가 장부와 다릅니다" and, when the optional `account_risk.external_account_flow` block is present, adds the unexplained difference as three labelled facts (amount, currencies, whether it can be acknowledged, and the blocked reasons when it cannot), the amount masked under privacy; the `계좌` screen shows acknowledged deposits and withdrawals as separate figures. The ladder table is client-side until the backend ships the reason catalogue (B1) and reconciliation fields (B4).
- **Remedies are typed and checked against the backend**: every sentence that maps a server code to a next step is a `Remedy` (`lib/liveops/remedy.ts`): a kind (`none`, `refresh`, `wait-server`, `operator:resume-session`, `operator:resume-trading-control`, `operator:acknowledge-flow`, `operator:server-setting`, `operator:new-session`, `exchange-manual`) plus a description of the condition, and the text is rendered from the two, so a reworded description cannot change the step. A market-affecting kind is used only where that step is what clears the code, which was read in the Rust emitter. The emergency stop is permanent in this version (no production path clears the latch, and every order send is refused while it is set, exits and stop-losses included, open exchange orders are not cancelled), so its text says there is no way to clear it, that nothing is sent meanwhile, and that a held position is handled at the exchange; it never implies a place where the latch can be lifted. A restart never leaves trading control running, so restart recovery names trading control as a condition (start or resume, in the "거래 제어" block of the live-ops screen) and is not a wait. The server start-up policy (`LIVE_TRADING_DISABLED`) is never answered with the send switch: the text says where the setting lives (server flag `--live-order-control`, passed by the packaged app only with OAuth and "Trading MCP 노출" on, effective after a restart) without telling the operator to enable it. `operator:new-session` reads "중지하십시오. 이 세션이 산 코인이 남아 있으면 먼저 업비트에서 팔거나 데스크톱에서 포지션 기록을 해제한 뒤 새 세션을 시작하십시오. 새 세션은 기존 포지션을 이어받지 않습니다" (then the server's start condition, as in `RemedyKind::NewSession` in `management.rs`): a LIVE session sells and stops only its own fills, a stopped session's coins have no stop, and the server refuses a new LIVE start on that market while a stopped session still holds coins (`LIVE_MARKET_HELD_BY_STOPPED_SESSION`). A held position whose session is STOPPED or FAULTED says so plainly ("중지된 세션이라 손절이 없습니다") and points to the existing "보유 기록 해제" action. A coin-quantity difference is never answered with an acknowledgement or a wait. Where the clearing step is unknown the sentence is a neutral description with the raw code. `lib/liveops/remedies.test.ts` is structural: it pins the kind per code in tables, fails when a code in a source registry or a Rust block or recovery enum has no row, and fails when a market-affecting kind appears outside a table.

- **One statement of a cause**: the ladder states why entry is blocked; the position line states the position only. The evidence line prints a declared clock the projection did not supply as "기록 없음" and carries the age of the last finalized candle; the clock is stated once, in KST, and never as a second stamp beside it.
- **Held position that is not evaluated**: a held position while the session is PAUSED or NEEDS_RECONCILIATION is announced in the Fault register (error tint and bar, an alert), because such a session makes no strategy decisions. What it says about the stop is the server's own answer, `protectiveStop` (`lib/liveops/position/derive.ts`, the TS port of `protective_stop_active` in `live_status_builder/management.rs`; fail closed): with no recovery reason (an explicit pause) or under the account-flow fence, holding with an armed stop and nothing else refusing the sell, the hard stop still runs and the line reads "… 상태에서도 강제 손절은 작동합니다 …"; in every other case (an order or restart read-back, an unconfirmed reason, a loss block the stop does not waive, a coin shortfall) it reads "… 상태에서는 손절이 작동하지 않습니다" with the restore step. STOPPED, FAULTED and BLOCKED_APPROVAL have no stop. To place no orders at all the owner uses Stop, the emergency latch or the live-order sending switch, never Pause.
- **A start that did not happen (`BLOCKED_APPROVAL`)**: nobody is waiting for an approval. A start attempted while trading control was not running leaves a stub that can only be stopped, so the state reads "시작되지 않음" (`labelOfSessionState`), the banner sentence "세션이 시작되지 않았습니다: 거래 제어가 실행 중이 아니어서 시작되지 않았습니다" with the step "새 세션을 시작하십시오", and the raw code stays under 자세히. The recovery reason is folded into that sentence rather than shown as a second recovery row. The cause ladder shows "미확정 주문 대조 필요" (`RECONCILIATION_REQUIRED`) only when the session has unresolved orders or its recovery reason is itself a read-back or the account-flow fence; the server sets that generic category for any recovery reason, so otherwise the row is replaced by the session's own recovery reason. `RECONCILIATION_REQUIRED` is labelled "주문·계좌 대조 필요" and only `UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED` keeps "미확정 주문 대조 필요". `STRATEGY_LOSS_LIMIT_REACHED` ("전략 손실 한도 도달"), `CAPITAL_ALLOCATION_NOT_VALID_FOR_NEW_RISK` ("자본 배정 무효"), `CAPITAL_ALLOCATION_REQUIRED` ("자본 배정 없음") and `LIVE_ENTRY_EXIT_GUARANTEE_MISSING` ("청산 보장 설정 없음") refuse new entries only; a held position's exits and hard stop stay admitted, so they never make a held position unmanaged or turn the stop off. The last two are buy refusals storage applies at admission that the readiness gate does not carry: `buyRefusals(session)` (`lib/liveops/causes.ts`, port of `buy_refusals`) adds them to the ladder for a LIVE session with no allocation record or a missing guard field, and an entry the gate allows then reads "신규 진입 차단". The stop's loss waiver is the server's: the flow divergence and every loss-value code (the stale current mark and the pending marks included); any other loss block turns the stop off. A held LIVE position carries one plain note ("앱이 닫혀 있거나 Mac이 잠자기 상태이면 손절이 작동하지 않습니다 …"), and the acknowledgement dialog says what to do about a coin sold by hand. The desktop has no session start of its own, so a start refused with `LIVE_GRANT_INACTIVE` is the caller's refusal message and never appears as a session. `lib/liveops/serverParity.test.ts` pins each of these rules against the Rust builder.
- **Stale acknowledgement offer**: "새로 불러온 뒤 인정" takes ONE fresh venue account read for the active session (`McpDesktopClient.readAccount`, `POST /desktop/ui/account-read-refresh`, `{session_id}` → `{observed_at_utc, source: "VENUE"}`), then refetches the bundle (`workspaces/liveops/useAccountRead.ts`); a bundle refetch alone only re-reads the stored account read, which stays old when no session is running. The button shows "계좌를 읽는 중", success prints "계좌를 새로 읽었습니다 · 읽은 지 …", a refusal or error prints the server's Korean reason inline (`describeAccountReadFailure`), and an offer that is still stale afterwards names why (`StaleCause`: failed read, old projection, old stored account read).
- **Acknowledging an external deposit or withdrawal (T3)**: offered only for a LIVE session, from the unexplained-flow row of the `계좌` screen (the status band's ACK step only navigates there), and only while `external_account_flow.unexplained.acknowledgeable` is exactly true (a missing field is not a yes) and the read is fresh (the projection no older than two polls, 30 s, and the account read no older than the session's own `max_balance_age_seconds`). A session with no usable balance bound is not offered at all: freshness cannot be judged, so it fails closed. A blocked difference shows its `blocked_reasons` in Korean with the raw code secondary and no button; an old read shows its age and "새로 불러온 뒤 인정" instead of the button. The dialog states the direction in words (입금 / 출금) and the signed amount, which stays `••••••` until an explicit "금액 보기" even when privacy is on (never in a title, aria label or tooltip); it shows the adjusted reference now (server value) and after (one exact decimal addition on the two strings, labelled as computed here, shown only when the projection gave a reference); it lists the LIVE sessions on the account that the server records on (running, paused, needs reconciliation) with what the server does to each: running pauses, a session held for this account flow becomes paused, a session held for another reason keeps its state and reason, a paused one stays paused, and the real result is shown only from the response; and it says it cannot be undone. The operator types the amount: only digits are accepted (one decimal point only when the server amount has a fraction), anything else is rejected with a visible reason and never cleaned into a match, and the text is compared as an exact string with the server's `delta_krw` without its sign. A withdrawal adds a second statement checkbox, "이 금액은 내가 직접 출금한 것이며, 앱 밖에서의 매매 손실이 아닙니다", because a loss made outside the app looks exactly like a withdrawal. Focus starts on cancel, Enter does not confirm, and the confirm button names the outcome ("입금 300,000원 인정"). One request per dialog open: a fresh `request_id`, the session's sequence and the amount from the projection it was opened with, and at the moment of sending the live projection is checked again against them (same session, sequence and amount, offer still ready); if it moved, nothing is sent and the screen says nothing was sent. What the screen claims after an answer follows what is known: only a recognised pre-commit refusal says the session and reference are unchanged, with Korean text and the raw code; the server's `OUTCOME_UNKNOWN`, a transport failure and a response without a receipt are an unknown outcome (the code shown, the same `request_id` retried); any other server error shows its raw `error_code` and says only that the outcome is unconfirmed; a JSON-RPC invalid-params error ends the flow with its code (its message only while the amount is visible). The backend's free-text fix hint is never shown, because it embeds the message and can carry amounts. A refusal is terminal for its id and offers "새로 불러오고 닫기" only when a refresh can fix it; `LIVE_TRADING_DISABLED` is the process-level execution policy fixed when the server starts, so its text says it changes only with how the server is started and never points at the send switch (the cause ladder and the block-code labels keep the same distinction: `TRANSMISSION_BLOCKED` is the runtime switch, `LIVE_TRADING_DISABLED` is the server's start-up policy). The result is the server's and comes first (the standing warning banner is shown only before an answer): applied or replayed, each affected session as `previous → current` with whether it holds a position, and a Fault-register warning with per-session "재개" when a position is held (its stop line follows the same `hardStopRuns` rule: the stop is said to keep running only for a held session the pre-send list shows without a read-back reason, otherwise the owner is sent to Upbit). A STOPPED LIVE session can be the one acknowledged when no RUNNING, PAUSED or NEEDS_RECONCILIATION LIVE session exists on the account; the server decides, the dialog says the session stays stopped and needs no resume, and a receipt row STOPPED → STOPPED reads "종료된 채로 남음 · 재개 필요 없음" with no 재개 button. The status band's ACK step may name a STOPPED session or another session of the roster: this screen selects that session first and opens the dialog from its own read, never from another session's sequence; 재개 asks again in its own T2 dialog, is sent only with the sequence of a roster read that has just succeeded and only for a session that read shows paused, and a failed resume says whether the server refused (with its code) or the outcome is unknown. Nothing resumes by itself and there is no optimistic state: the ladder row disappears on the next read.
- **Trading-control permit ("거래 제어" block, T3 for start and resume, T2 for pause)**: a block under the readiness gate and its cause ladder (and, because it is account-wide, also in the empty state with no LIVE session and when the bundle read failed, where it keeps its own status read; the empty-state copy points to it), and the step that `operator:resume-trading-control` points to (admission blocked, trading control paused, live grant inactive, restart recovery). It shows the state, the sequence, the server's observed clock and how long ago it was received, and one row per action (시작 from 대기, 재개 from 일시정지, 일시정지 from 정상 가동) with why it is or is not offered. The status response carries no permitted-actions field, so availability mirrors the server's transition table (`lib/liveops/tradingControl.ts`, pinned for every state against every action in `tradingControl.test.ts`) and fails closed: nothing is offered with the emergency latch set (the text says there is no way to clear it here), with the server policy off (`DISABLED_BY_CONFIG`, naming `--live-order-control`), from a stale, failed or still-loading read, with an expired login, for start and resume from a session list that is old, failed or loading (the review is built from it; pause does not need it), from a state this build does not know, or for an action the server would refuse from the state shown. When nothing is offered for one reason, it is said once. While the policy is off the server hides the stored state behind "설정으로 비활성화", and the block says the stored state is not shown. The order-sending switch is not a condition, because the server does not check it. The permit never creates a session, never changes the send switch and never clears the latch, and the dialog says so. The review opens with the consequence: the LIVE sessions that are RUNNING and will be able to send orders the moment admission is permitted (from the session list read for this purpose, labelled "읽은 목록 기준" with its age and the server's counts; it says what the list shows, that it can be incomplete or changed, that it is cut off when the server counts more sessions than it returned, and that any RUNNING LIVE session can send once admission is permitted, and never states "none running" as a fact; an unreadable list says the effect is unknown), whether the send switch is on, off or not known, and that the server policy is on. Pause says sessions stay as they are, no new, exit or stop-loss order is approved, and held positions (quantity masked under privacy) have no stop-loss management while paused. Focus starts on cancel, Enter on the dialog sends nothing, and there is one request per open: a fresh `request_id`, the sequence of the status read the operator was looking at, and at the moment of sending the read is checked again (the action is still offered on the same state and sequence); if it moved nothing is sent and the screen says so. The desktop transport sends no approval token (the desktop attestation is the approval, as for the emergency stop). The answer is read from the response: a receipt naming this request and action with `ACKNOWLEDGED` shows two facts apart: this request's receipt (its own resulting sequence) and the current snapshot (state, sequence, observed clock); a replay returns the stored receipt with the CURRENT snapshot, so when they differ the headline is the current state, the request outcome is a secondary line ("이 요청은 받아들여졌지만 그 뒤 상태가 바뀌었습니다"), and no sentence says admission is permitted unless the current snapshot is RUNNING; a `DENIED` receipt is a normal response with the sequence unchanged, shown as the Korean reason with the raw `denied_code`; a response without this request's receipt is "결과를 확인하지 못했습니다", never success. An unknown outcome is never resent by itself and the dialog cannot be dismissed by Escape, the backdrop or the close icon while it is unknown (the request id would be lost); only the explicit "닫기 (결과 미확인)" closes it, and it says what that gives up: "지금 상태 새로 읽기" shows the current state and sequence while the uncertainty stays on screen, and only the explicit "같은 요청으로 다시 시도" reuses the same `request_id` and original sequence, which the server answers from its stored receipt. After a start or resume the operator verifies the receipt and the "정상 가동" state before starting a LIVE session.
- **A missing read is never worded as off, clear or none (live sending, latch, positions)**: the bundle's one send answer is `live_send_state` (`ON`, `OFF` or `UNKNOWN`, with `source`, `observed_at_utc` and, for unknown, a `reason`); the plain `live_send_enabled` is never read (it is false for both OFF and unknown). `UNKNOWN`, a state this build does not know and a bundle with no answer are no value, never off (`bundleSendReading` in `lib/liveops/sendState.ts`). The top chip follows the shell's own control read: "전송 상태 확인 중" before its first answer, "제어 조회 실패" when it failed, and a value it can no longer verify keeps its identity with its age ("갱신 N초 전"), plus "조회 실패" when the read failed. On `실거래`, `resolveSend` compares the two reads with no settling wait: values that differ are a disagreement and only a current read counts, and either withholds a calm RUNNING band (see the band overlay above). The latch is the OR of the reads. After any change made here (the send switch including an unknown outcome and a receipt read-back, the emergency stop including a failure, the trading-control permit, an account-flow acknowledgement, a position release) the control statuses, the session list and the live-ops bundle are re-read together (`invalidateControlReads`). The live-send modal says "확인 중" or "조회 실패" until its read answers, offers neither direction, and marks a value kept after a failed refresh as the last known one. The emergency-stop dialog says "none held" only for a session list whose counts say it is whole. `components/missing-reads.test.tsx` renders these with the read missing and fails if "전송 OFF", "꺼짐", "포지션 없음" or "정상" appear.
- **Position protection card** under the management banner while a position is held, an inset card (its own surface, not aligned to the gate grid): average fill (with the strategy reference price beneath), stop trigger with its armed state, liquidation estimate, the account's base balance, and unrealised PnL, each figure in `num-lg`. Prices are printed digit for digit and masked under privacy; a price the projection did not carry is "—", never zero. Session-attributed quantity, mark price and PnL are not in the projection (backend request B3), so PnL shows "—" and the quantity is labelled as the account balance.
- **Direction values** (`DirectionValue`): a gain or loss uses the direction tokens (red up, blue down) with an arrow and a sign; under privacy the amount is masked and the percent stays.
- **Rule rows** in the decision detail show the verdict with its backend tone as a glyph (an unmet rule is never red). Structured current value and distance to trigger wait on backend request B7; the one comparison column prints the backend's own text meanwhile.

- **Blotter tabs** use the shared table conventions (body 13px rows, caption headers that never wrap, KST clocks). Orders show amount, executed quantity with trade count, fee (exact, never rounded to whole won) and the order id as selectable text; the cancel rule is one body-size sentence above the table instead of an 11px footnote, and a row only says "취소 불가". An order's limit and average fill price are not in the order projection. The daily review lists every figure it could not compute by name, each with its raw code as secondary text; a code the app does not know is printed as itself and flagged.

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
