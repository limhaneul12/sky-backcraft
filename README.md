# sky-backcraft

`sky-backcraft` is a Rust research system for public Upbit spot-market data,
deterministic strategy simulation, exact accounting, durable research jobs and
portable independent verification. Markets are Upbit KRW-quoted spot, long/cash
only; collection admission validates symbols against the exchange catalog.

Research and paper executions are simulated and do not place exchange orders.
Private account reads and explicitly authorized `LIVE` strategy automation use
separate authenticated surfaces. Managed order sending (`LIVE SEND`) defaults OFF
on every process start and requires an explicit GUI or private MCP enable action;
see [trading control, strategy limits and review](docs/live-trading-mcp.md).
Real-time paper trading (`paper_session_write`) and `LIVE`-only strategy automation
(`automation_session_write`) share managed market WebSocket inputs; on disconnect
or restart, paper sessions automatically backfill the exact missed candle span via
the Upbit REST API in causal order before seamlessly resuming live WebSocket
streaming, while private `myOrder`/`myAsset` changes trigger live reconciliation.
Redundant `MOCK` automation mode creation and `evidence_register` are retired from
the MCP tool surface (existing historical SQLite rows remain readable for
roll-forward compatibility). See the
[realtime feed and recovery contract](REALTIME.md).
For external JSON review of saved facts, see the
[read-only review contract and examples](docs/json-review.md).
Saved decision analysis is shared by the native GUI and the read-only
`decision_analysis_query` MCP surface: complete bounded period counts, matching
original decisions, saved explanation and previous/selected-record comparison.
It uses no built-in AI or policy replay. Each view names its source/session,
saved policy and evidence boundary; missing capture remains unknown, and changed
automation snapshots require an explicit refresh. Period totals exclude records
whose original decision time is unknown; those records remain separately visible.
For research, fees, spread,
slippage, impact, tick rules and minimum notional are explicit research inputs,
not claims about a historical market unless the request supplies matching
provenance.

## Current status

The current implementation includes typed contracts, public candle
collection, SQLite and gzip evidence storage, frozen experiment plans, a bounded
durable job runner, pure strategy/evidence/engine logic, fact-ledger reporting,
independent verification/replay, immutable editable policy revisions, bounded
run/job/policy history, and a stateless JSON-first RMCP adapter.

The earlier delivery passed native `cargo xtask ci` and Linux Docker `make ci`
with 90 tests. Those receipts apply to their recorded source fingerprint.
`make rebuild` deploys the persistent container; public routing is managed by the
operator's existing tunnel. Earlier public MCP acceptance covered 15 tools, policy create/revise,
immutable history, multiple exact policy revisions, frozen execution, JSON export,
independent verification and replay. The native financial matrix also completed
50 commands including three assets/resolutions, execution sensitivities and
backup/restore. Evidence is scoped by source fingerprint in the
[current verification record](docs/verification-first-use-2026-09-27.md).

`lab_status` conservatively reports `IMPLEMENTED_UNVERIFIED` because the server does
not embed or infer external acceptance receipts. Consult the source-matched delivery
record for executed gates; this runtime label is not a profitability claim or an
independent CI attestation. Missing evidence still blocks S5/control models explicitly.

The earlier delivery registered a ChatGPT personal plugin and invoked its status,
policy-list and run-history tools. A new domain or runtime needs fresh connection
and ChatGPT invocation evidence.

The first-use repairs add complete artifact transfer, all-model comparison summaries,
quantity-weighted cost reporting, linked exit reasons, truthful terminal progress,
structured limit reports and evidence-labelled gap classification. Existing run hashes
and ledger bytes were preserved; see [first-use verification](docs/verification-first-use-2026-09-27.md).

The SQLite research automation extension adds causal walk-forward suites,
bounded parameter/cost comparisons, persistent collection schedules and managed
storage/backup/retention tools. See [research automation](docs/research-automation.md)
for versioning, controls, budgets and execution semantics. Its fresh acceptance
receipts must match the current source fingerprint; historical receipts above do
not validate it.

## v3 Architecture & Division of Responsibility

Sky Backcraft v3 cleanly separates **AI-agent authoring/execution** from **human
observation and safety control**:

- **AI Agent (MCP)**: Owns Upbit candle collection and schedules (`collect_data`,
  `collection_schedule`), strategy (`Policy`) authoring and revision (`policy_write`),
  historical backtests, shared-portfolio and walk-forward suites (`preflight_backtest`,
  `plan_backtest`, `run_backtests`, `portfolio_backtest`, `research_suite`), and
  starting paper or live sessions (`paper_session_write`, `automation_session_write`).
  The authoring and maintenance tools `collection_schedule`, `paper_review_query`,
  `paper_session_write`, `plan_backtest`, `policy_write`, `portfolio_backtest`,
  `preflight_backtest`, `research_suite`, `resource_delete_preview`,
  `resource_hard_delete` and `storage_maintenance` are not served on the Local,
  public no-auth, Bearer or OAuth MCP endpoints; an agent on the server's machine
  runs them with `backcraft call <tool> --request <file>` (the desktop keeps them).
- **Human Desktop Workstation (`Tauri v2 + React 19 / TypeScript`)**: Pure read-first
  observer and fail-closed safety switchboard. It contains zero manual policy
  authoring, candle collection, experiment/session launcher, or 2-step delete-token
  forms, and keeps the raw JSON/hash inspector collapsed by default (`⌘I` on demand).

### 3-Stage Strategy Pipeline

1. **AI Strategy Authoring**: The AI agent registers or revises immutable `Policy`
   definitions (`BUILTIN` parameters or finite `RULES` JSON DSL with multi-timeframe
   `source_interval` and `ENTRY_QUOTA` labels).
2. **Stage 2-A — Historical Backtest**: Causal replay against frozen Upbit candle
   datasets with exact Decimal accounting, independent ledger verification, and
   multi-pane candle/equity charts.
3. **Stage 2-B — Real-Time Paper Trading (`paper_session_write`)**: Unified virtual
   forward testing over Upbit's public WebSocket live feed (`VIRTUAL / SIMULATED`).
   On disconnect or restart, the Rust runtime automatically backfills the exact missed
   candle span via the Upbit REST API in causal order and seamlessly resumes live
   WebSocket streaming.
4. **Stage 3 — Live Trading (`automation_session_write`, `LIVE` only)**: Real Upbit
   account execution gated behind frozen revisions, explicit risk limits, verified
   UTC `00:00:00Z` day-baseline rollover, global `LIVE SEND` (default OFF), and
   `E-STOP`. Redundant `MOCK` automation mode creation is retired.

## Architecture

```text
AI Agent (MCP) / Human Desktop Workstation (Tauri v2 + React 19/TS)
        |                     |
        | (public/OAuth MCP)  | (isolated loopback --desktop-port: /desktop/mcp, /desktop/ui/*, SSE)
        v                     v
CLI / stateless RMCP + Desktop Observer API
        |
        v
durable job + collection + realtime WS/REST orchestration
        |
        +--> Upbit public WS + REST backfill & private myOrder/myAsset
        +--> immutable policy registry + finite rules evaluator
        +--> pure strategy / engine (backtest, paper, LIVE automation)
        +--> reporting / independent verifier / replay
        |
        v
2-tier priority DatabaseOwner thread (PRAGMA synchronous = FULL)
        |
        +--> SQLite catalogs and facts (8 GiB quota)
        +--> content-addressed gzip raw objects and exports
```

- SQLite has one process owner with a 2-tier bounded command queue (high-priority
  lane for safety controls and OAuth revokes drained ahead of normal traffic,
  `PRAGMA synchronous = FULL`, `busy_timeout = 5s`). Startup and final join stay
  outside Tokio worker threads.
- Desktop observer endpoints on the isolated loopback listener (`/desktop/ui/*`)
  provide 1-trip reads and safe 1-click operations (`policies-overview`,
  `run-chart-bundle`, `resource-delete`, `storage-prune`, `datasets-catalog`,
  `oauth-grants`, `oauth-revoke`).
- Raw HTTP bytes are published before database references. Dataset, plan, job,
  attempt, run and artifact identities remain typed and immutable.
- Economic arithmetic uses checked decimal values. Floating point is confined to
  statistical indicators and metrics and must remain finite. Serde JSON keeps both
  `arbitrary_precision` and `float_roundtrip` so decimal literals and finite metric
  floats retain their intended wire behavior.
- Missing data, insufficient warmup, missing point-in-time evidence and unverified
  market rules are visible states; they are never converted to zero performance.
- Independent verification reconstructs links, cash, quantity, basis, fees, equity
  and drawdown from exported facts without calling engine signal/fill logic.
- Process startup installs one explicit Rustls Ring crypto provider before either
  Reqwest client is built. Direct Upbit HTTPS and RMCP SDK HTTPS share that provider.

See [docs/data-dictionary.md](docs/data-dictionary.md) for the public terms and
[docs/operator-guide.md](docs/operator-guide.md) for command and lifecycle details.
Docker/Cloudflare operation is documented separately in
[docs/docker.md](docs/docker.md).

## macOS desktop app

Build with `make package`. Successful packaging keeps only the latest
`dist/Sky Backcraft.app` and `dist/SkyBackcraft-plugin-marketplace.zip`.
The plugin ZIP includes the skills, MCP configuration, and marketplace install guide.
Each build replaces those outputs and removes old delivery folders, app backups,
and macOS ZIPs. Signature checks, helper byte identity, and bounded launch/self-tests
run before and after a temporary archive round trip; that app ZIP is not retained.
Quit an app running from the output directory before rebuilding it, and do not
reopen it until packaging finishes. Packaging checks for a running app/helper
before replacement, serializes publishers, and restores preceding outputs if
publication fails. Build or validation failures leave preceding outputs intact.
An explicit `SKY_BACKCRAFT_PACKAGE_OUTPUT_DIR` outside repository `dist` can be
used for isolated verification; version subdirectories inside `dist` are rejected.
Packaging to an alternate directory does not update `dist` or an installed app.
Copy the verified app from the actual package output into `~/Applications` and
open that exact installed path. Before declaring an installation complete, run
`make verify-install`: it rejects any remaining `dist` or `/Applications` app
whose bundled helper, native executable, or bundle metadata differs from the
installed app. Archive obsolete launchable copies outside those paths first;
never lower the database schema to run an older app. A Git revision or displayed
app version alone does not establish bundle identity.
The desktop app bundles the Rust server with a Tauri v2 host (`desktop/src-tauri`)
and React 19 / TypeScript workstation (`desktop/ui`), communicating over an isolated
loopback `--desktop-port` listener; it is a pure read-first observer and safety
switchboard with **4 focused tabs**:

1. **`전략 · 백테스트` (`strategy`)**: AI strategy cards (plain-Korean indicator/rule
   summaries) + historical backtest KPIs, synchronized multi-pane candle/equity charts,
   fills/orders/episodes/signals ledger, exact-Decimal CSV export, and 1-click delete &
   unreferenced cleanup.
2. **`모의투자` (`paper`)**: Unified real-time WebSocket + REST gap-recovery paper
   trading monitor, virtual positions/PnL, plain-Korean WS↔REST continuity status &
   reconnect catch-up log, and pause/resume/stop/1-click delete controls.
3. **`실투자` (`live`)**: Real Upbit account balances and open/closed orders (masked by
   default) + `LIVE`-only strategy sessions, KST daily debrief, risk/entry-quota gauges,
   plain-Korean decision reasons, owned open-order cancel, and global `LIVE SEND`
   (default OFF) & `E-STOP` controls.
4. **`서버 · 시스템` (`system`)**: Local MCP server & Cloudflare tunnel lifecycle,
   OAuth owner login code & 1-click client purge, WebSocket health telemetry, collected
   dataset/schedule cleanup, and SQLite `8 GiB` quota gauge & 1-click SQLite prune +
   `VACUUM`.

The desktop UI intentionally omits manual policy authoring, candle collection,
backtest/session launcher, and 2-step delete-token forms, and keeps the raw JSON/hash
inspector collapsed by default (`⌘I`). Its settings are the public domain, local port,
authentication mode, financial MCP exposure, and balance privacy masking. No project
folder is required. The initial settings are `skybackcraft.store` and port `8130`.

### Registering an Upbit key on macOS

1. Open **서버 · 시스템 → 서버 · 터널**. Stop the server before editing a key.
   Stopping suspends automated protection and does not cancel open exchange orders.
2. Choose **API 키 등록**. Enter the Access Key and Secret Key in the native
   macOS dialog. Grant only the permissions you need. Withdrawal permission
   is not required. The saved indicator confirms local storage only.
3. Select **OAuth**, save settings, and start the server. Leave **Trading MCP**
   off for desktop read-only access. Saving a key never starts the server or
   authorizes orders. The public no-auth mode does not load a private key.
4. With the server stopped, **API 키 교체** replaces the pair and **API 키 삭제**
   removes it from this Mac. Revoke a key separately at Upbit. Changing the
   Access Key can change the account identity used for existing LIVE sessions.
   Do not assume open orders or stop-loss coverage transfer to the new identity.

The desktop host stores one non-synchronizing macOS Keychain item outside the
app's data directory. Reinstalling or removing that directory does not remove
the item. The app ignores legacy `.env` files and exchange environment variables.
Standalone CLI credential sources are unchanged. The WebView receives only
status and never receives or submits key material. On OAuth startup the host
checks the packaged helper's SHA-256 and signed CodeDirectory hash. It starts
the helper suspended and verifies the loaded code before it can run. Only
then does the host resume it and send the desktop token, OAuth owner code
and any keys through a one-shot pipe. The same identity
check protects public server startup. An unpackaged development host can run
`--self-test`, but starting the server requires the matching `make package`
bundle with both build-time pins. A new registration
requires fresh OAuth authorization, even for the same pair. Older grant records
may remain in the list until they expire or are revoked.

For an offline package with already provisioned UI dependencies, use
`SKY_BACKCRAFT_OFFLINE_UI=1 make package` when local UI tool execution is authorized.

If the OAuth client registry was reset, a previously installed ChatGPT app
may still reuse its old public client ID. An `invalid_scope` response means
the requested scopes do not match this server's exposure. For
`unauthorized_client`, check the registered clients for this issuer. Restore
only a verified existing client ID and its exact callback in
`<OAuth data root>/oauth-clients.json` with the server stopped, then restart.
The operator registry contains only `issuer` and an array of `clients`
with `client_id`, `client_name` and `redirect_uris`. It never contains secrets
or grants. Start a fresh connection from the original app after the restart.

The desktop app is the sole settings/launcher path. Legacy browser setup (`setup-gui`),
`--allow-live-orders`, raw MCP order execution (`upbit_order_execute` /
`upbit_order_cancel`), MCP `evidence_register`, and `MOCK` mode creation in
`automation_session_write` have been retired. Historical `data-gui` and old configuration
files are preserved separately and are not imported into desktop settings. The
`--auth-token` CLI option remains available for local script and Bearer clients.

Settings and logs stay in `~/Library/Application Support/Sky Backcraft`.
This is also the default data location. With the server stopped, use the data
folder picker in **서버 · 시스템 → 서버 · 터널** to choose a dedicated parent
folder, or return to the default location. On the next server start the app
uses `research` for OAuth and `public-research` for public mode under that parent.
The picker never moves or deletes data. Switching locations does not transfer
existing sessions, stop-loss protection, or OAuth grants. Re-select the previous
parent to access the old database. Protect the folder from other users and
keep it on a local disk. If the selected parent is offline, reconnect the disk
or reset the location. The app does not create a replacement default database.
For a custom OAuth location, pass the displayed full `research` path using
`--data-root` or `BACKCRAFT_DATA_ROOT` to the CLI.

The desktop waits for the server's readiness event before starting reads.
The account feed warning distinguishes Upbit WebSocket authentication rejection
from local server startup errors. Check the key pair, API permissions and
allowed public IP in Upbit if that warning appears. Keychain storage alone
does not confirm exchange authentication.
The app owns the server it starts. It reports a port conflict instead of stopping
an unrelated service. If Docker already owns port 8130, stop this repository's
container with `docker compose stop app` before starting the desktop server; its
volume remains available for the container.

A configured domain uses your existing named tunnel, routed to
`http://127.0.0.1:<port>`. Connect ChatGPT to `https://<domain>/mcp` (HTTPS uses
port 443; 8130 is the local origin port). Leaving the domain empty creates a
temporary Quick Tunnel URL that changes after restart. DNS delegation and the
Cloudflare certificate must be active before ChatGPT can connect.

OAuth uses MCP discovery, dynamic client registration, authorization codes and
S256 PKCE. Copy the OAuth login code from the app menu and enter it only on the
server's consent page. The code is generated for the running server and is never
saved in settings. On process restart, persisted `trading:control` refresh grants
are automatically downgraded to `mcp trading:read` so research/read continuity
survives while live trading control requires a fresh owner-approved PKCE login;
active OAuth grants can also be inspected and revoked immediately from the desktop
`서버 · 시스템` tab. No-auth mode uses a separate isolated public research root;
when OAuth or Bearer authentication is active, `/public/mcp` and `/public/realtime/events`
are not mounted.

With OAuth and financial MCP exposure configured, Settings and
`live_order_control` share the server-owned send switch through the explicit
`--live-order-control` capability. The switch is not a saved preference: every
managed server start is OFF until a new trading OAuth approval. That approval
and successful PKCE login give ChatGPT and Codex full trading-control scopes and
enable the shared send switch automatically. Background token refresh does not
reopen a switch explicitly turned OFF. Order-sending changes apply immediately;
saving unchanged network/auth settings does not restart the backend. Strategy
sessions use their selected policy and frozen limits. Building/installing the
app or plugin does not itself create an order.

For a read-only protocol check against the running app:

```sh
python3 scripts/python/mcp_desktop_smoke.py --url http://127.0.0.1:8130/mcp
python3 scripts/python/mcp_desktop_smoke.py --url https://skybackcraft.store/mcp
```

These checks prove MCP initialization, the tool catalog, `lab_status`, and Host
rejection. They do not substitute for a tool invocation from ChatGPT itself.

`make native-check` validates the TypeScript UI (`sync-schemas`, `typecheck`,
Vitest suite, production bundle) and the Tauri v2 host (`cargo fmt --check`,
`clippy -D warnings`, unit/lifecycle tests, and `SkyBackcraft --self-test`).

## Quick start

Use the pinned Rust toolchain. This machine keeps build artifacts on the configured
SSD; CI may use another build directory.

```sh
export CARGO_TARGET_DIR=/Volumes/256.SSD/RustBuild/sky-backcraft

cargo run -p backcraft-cli -- probe \
  --market KRW-BTC --interval h1 --count 2 --data-root data

cargo run -p backcraft-cli -- collect \
  --request requests/collect.json --data-root data

cargo run -p backcraft-cli -- plan \
  --request requests/plan.json --data-root data

cargo run -p backcraft-cli -- job \
  --request requests/job.json --data-root data

cargo run -p backcraft-cli -- mcp-serve \
  --bind 127.0.0.1 --port 8130 --data-root data

cargo run -p backcraft-cli -- mcp-selfcheck \
  --url http://127.0.0.1:8130/mcp

cargo run -p backcraft-cli -- policy-write \
  --request docs/examples/policy-create-custom.json --data-root data

cargo run -p backcraft-cli -- policy-query \
  --request docs/examples/policy-list.json --data-root data
```

For direct CLI probes, `probe --no-save` deliberately skips raw archival. Long
local `job` submissions and retries retain the process until their current attempt
reaches a terminal state. MCP submissions return durable IDs and are polled with
the typed job-control tool.

Use `backcraft call preflight_backtest` or `backcraft preflight --request spec.json` to
size a proposed run assuming every selected model is eligible. For an independent
`BACKTEST` job, optional `request.split_at_utc` must be an interior execution-grid
open. The job keeps one ledger and one terminal accounting step across the split.
For `PORTFOLIO_BACKTEST` jobs or `portfolio_backtest` create calls, optional
`request.split_at_utc` must be an interior close on the shared decision grid.
The first segment evaluates the boundary decisions. The second settles their
pending intents and continues with the shared cash, strategy, and regime state.
The run summary reports the requested split time for segmented runs.
For exact replay, retain the original `replay-export` package. The redacted
reproduction projection identifies its original artifacts by SHA-256.
PAPER session list and detail responses identify the capital mode as
`INDEPENDENT_MODELS`. Each market keeps its own starting capital and fees.

The automation dashboard classifies the selected market on its latest 33
contiguous finalized decision bars. Its observed regime, captured entry
conditions, order admission, and transmission gate have independent meanings.
A rule can label a saved `used < limit` predicate `ENTRY_QUOTA` to expose
evaluated integer quota operands. Missing or stale observations stay explicit.

The `shadow` action of `paper_review_query` accepts a PAPER session, market,
expected sequence, exact baseline and candidate policy revisions, and the
saved finalized cutoff. It compares the persisted PAPER decisions with a
separate virtual replay using the same cutoff and configuration.

The KST dashboard keeps session-attributed profit and total account equity
movement separate. It only accepts an opening observation at the exact KST day
boundary. The dashboard action accepts an optional `kst_date` for prior-day
review, including fills received after that day's closing boundary. The local receipt importer binds Alexandria readback to the account,
KST date, and dashboard report's `source_digest`. The separate
`note_content_hash` identifies the remote document bytes. The dashboard shows
source, index, and verification evidence independently and dates the latest
imported receipt.

## CLI surface

| Command | Input | Behavior |
| --- | --- | --- |
| `probe` | market, interval, completed count | One bounded public Upbit probe; saves raw evidence unless `--no-save` |
| `collect` | `CollectRequest` JSON/TOML | Collects and freezes a dataset, with checkpoints and quality findings |
| `derive-dataset` | source dataset ID and `h1`, `h4` or `d1` | Persists a provenance-linked deterministic resampling |
| `preflight` | `ExperimentSpec` JSON/TOML | Estimates per-model and aggregate events before opening the database |
| `daily-debrief` | `KstDailyDebriefRequest` JSON/TOML | Reconciles supplied KST boundary balances and trade timestamps and emits a stable Alexandria note key |
| `daily-debrief-receipt` | `AlexandriaDebriefReceipt` JSON/TOML and local data root | Imports exact Alexandria readback evidence for one account, KST day and report digest |
| `plan` | `PlanRequest` JSON/TOML | Validates explicit assumptions and freezes input/config digests |
| `job` | `JobSubmission` JSON/TOML | Runs a durable collect/backtest/export/verify attempt and waits for terminal state |
| `job-control` | `JobControl` JSON/TOML | Gets, cancels or retries a durable job; retry waits for its new terminal attempt |
| `evidence-register` | `EvidenceImport` JSON/TOML | Local CLI compatibility for explicit public Evidence snapshots (`evidence_register` is retired from MCP) |
| `policy-write` | tagged `PolicyWrite` JSON/TOML | Creates an immutable custom policy or appends a CAS-checked revision |
| `policy-query` | tagged `PolicyQuery` JSON/TOML | Lists policy heads, reads an exact revision, or pages revision/run history |
| `history-query` | tagged `HistoryQuery` JSON/TOML | Pages immutable run or durable job history |
| `verify-export` | local export directory | Reads the bounded package and performs independent fact verification |
| `replay-export` | local export directory | Replays a qualified package and compares reconstructed results |
| `metrics-review` | local export directory | Shows risk metrics and KST slices from verified saved facts |
| `reproduction-package` | local export directory | Emits verified economic facts and hashes as redacted JSON |
| `shadow-compare` | local export directory and two model IDs | Compares same-market independent simulations at matching decision cutoffs |
| `storage-maintenance` | tagged `StorageMaintenanceAction` JSON/TOML and local data root | Inspects storage usage, health and growth and runs explicitly requested maintenance |
| `backup` | new destination directory | Creates an online SQLite/raw/artifact backup with a manifest |
| `restore` | backup and explicit new data root | Restores under an exclusive root lock and revalidates stored data and finalized runs |
| `mcp-serve` | bind, port, data root | Starts the bounded stateless JSON RMCP service and durable runner |
| `mcp-selfcheck` | MCP URL plus probe options | Checks initialize, tool discovery and a bounded public probe |
| `call <tool>` | tool arguments as JSON/TOML file or `-` (JSON on stdin), local data root, optional `--pretty` | Calls one tool on the running server that owns the data root; one-line result JSON on stdout, tool error JSON on stderr with exit 1 |
| `tools` | local data root | Lists the tools reachable through `call`: name, read/write/destructive marker and summary |
| `tool-schema <tool>` | tool name, local data root, optional `--action <name>` and `--pretty` | Prints that tool's one-line input JSON Schema; `--action` keeps the one variant whose tag (`action`, `kind`, or the tool's other single discriminator) has that value, and the `$defs` it uses |
| `schemas` | output directory | Regenerates public DTO/MCP schemas; the current generator also emits policy/history contracts |

All request files are bounded to 256 KiB. Unknown, malformed and duplicate CLI
options are rejected. JSON/TOML DTOs reject unknown fields where their typed
contract requires it.

`call`, `tools` and `tool-schema` are thin clients of the running `mcp-serve`: they
read `<data-root>/.cli-endpoint.json` (a 0600 file naming a `127.0.0.1`-only listener
and its per-process token) and never open storage. The data root is `--data-root`, else a non-empty `BACKCRAFT_DATA_ROOT`, else `data` if a server runs there (`data/.cli-endpoint.json` exists), else the desktop app's root `~/Library/Application Support/Sky Backcraft/research` if its server runs, so the desktop app needs no flag or variable.
With neither descriptor present the one-line `NETWORK_UNAVAILABLE` error names both
places tried.
Output closed early by the reader (`| head`) ends the command normally. The commands
above that take `--data-root` open storage directly, ignore `BACKCRAFT_DATA_ROOT`, and
only work when no server owns that data root.

## Research assumptions

- Candle ranges are UTC half-open intervals `[start, end)`. Completed candles use
  `candle_date_time_utc`; KST and last-tick timestamps are not candle-time authority.
- Supported data intervals are `m1`, `m5`, `h1`, `h4` and `d1`. A collection request
  must explicitly name its markets, range, data resolution, warmup bars and
  `completed_only=true`.
- S1-S5, Buy-and-Hold and the S1 Evidence coverage control are seeded as editable
  built-in policy families. Editing appends an immutable revision; it never mutates
  a prior run. User policies use the bounded finite rules language, never arbitrary code.
- Experiment schema `2.0` selects exact policy revision references and freezes their
  complete definitions into the resolved plan. Family labels are metadata and never
  select mutable policy heads at execution time.
- Accounts are independent per market/strategy model. Execution, cost, terminal,
  Evidence, market-rule and report-clock policies are all request inputs.
- Evidence is not exposed for registration over MCP (`evidence_register` is retired from
  the MCP tool surface; existing SQLite evidence snapshots remain readable for
  compatibility). The system does not fetch or infer Evidence. `STRICT_PIT` and
  `LATEST_VERSION_PROXY` are distinct policies; absent eligible Evidence produces
  `BLOCKED_EVIDENCE` or the explicit cash/control behavior.
- Exports contain `manifest.json`, `review.json` and `ledger.json.gz`. The manifest
  hashes the artifacts and frozen dependencies; it does not hash itself.

## Public no-auth mode

The normal server bind is loopback research use. `--public-no-auth` is reserved for
an isolated, transient E2E with public, non-sensitive Upbit research data:

```sh
cargo run -p backcraft-cli -- mcp-serve \
  --public-no-auth \
  --bind 0.0.0.0 \
  --data-root /path/to/new-or-marked-isolated-root \
  --allow-host actual-issued-host.example
```

The root must be new and empty or already carry the tool's public-research marker.
The actual issued hostname must be allowlisted. Host and Origin checks are routing
controls, not authentication. This mode does not authorize persistent deployment,
private data, arbitrary URLs/SQL/paths, general filesystem access or trading.

HTTPS client support uses RMCP's `reqwest-tls-no-provider` feature plus direct Rustls
`0.23.45` with `ring`, `std` and `tls12`. Platform trust is supplied through
`rustls-platform-verifier`; on macOS that reaches Apple trust APIs through upstream
Security Framework wrappers. No AWS-LC, OpenSSL provider or project-authored unsafe/FFI
is introduced.

## Resource limits

The implementation defines these fixed ceilings:

- 16 open connections, 8 in-flight HTTP requests and 20 requests/second;
- 256 KiB request bodies and 512 KiB responses;
- 30-second idle, 120-second absolute connection lifetime, 20-second request
  deadline and 30-second graceful-shutdown deadline;
- 8 queued durable attempts, one compute job and 32 database commands;
- at most 32 immutable attempts per job;
- 200,000 dataset rows, 21 models/run, 100,000 fact events/model and 400,000/run;
- 128 MiB compressed and 512 MiB decoded export ledger; 8 GiB SQLite quota (16 GiB data-root quota).

These values describe the source contract. Saturation, shutdown, RSS and public E2E
claims require executed evidence and remain pending until recorded separately.

Use `storage_maintenance` (via `backcraft call` or the desktop) with `{"action":"growth"}` to capture storage usage.
Pass the returned sample as `earlier` in a later growth call against the same
data root to get signed byte changes and rates in bytes per second. The caller
keeps the sample. `health_diagnostics` reads WAL counters without checkpointing.

## Verification

Canonical repository gates are:

```sh
cargo xtask rules
cargo xtask fmt
cargo xtask check
cargo xtask test
cargo xtask ci
```

Rustfmt uses the defaults from the pinned Rust toolchain. Run `cargo fmt --all`
to format locally; CI checks formatting without rewriting source. Cargo owns lint
levels: `all` and `pedantic` are errors, with additional production restrictions
on `unwrap`, `expect`, panic, unfinished code and debug macros. Narrow exceptions
need a local reason; fixed test fixtures may use `unwrap`, `expect` and panic via
`clippy.toml`. Do not enable the entire restriction or nursery lint groups.

`make check` runs the Rust gates plus `make scripts-check` (Python and POSIX shell
syntax, and existing Python regression tests), then builds and verifies the actual
helper against current source and lockfile on a disposable database across restart. `make ci` runs that same check in
an isolated Linux container without mounting application data. CI retains only
Cargo dependency artifacts in a dedicated Docker volume; all workspace crates
are always cleaned and rebuilt. `make ci-cold` runs the identical gates with an
empty compiler target in the disposable container. An inherited file lock
serializes cache writers, and each run uses the exact image ID just built. Cargo check, Clippy
and tests use the existing lockfile with `--locked`.

Scripts are grouped under `scripts/python/` and `scripts/shell/`; Python regressions
live in `scripts/python/tests/`. macOS changes also require `make native-check`,
which covers lifecycle, child runtime, realtime, automation protocols and read
projections. These native checks use temporary roots and repository fixtures.
Before publishing a package, `make package` verifies the bundled helper's source,
lockfile, migrations and restart on a disposable database. The same isolated gate
can be run with `make verify-helper HELPER=/absolute/path/to/backcraft`.

Only executed gates are PASS, scoped to the tested source, artifact and platform.
These checks do not establish deployment, installed-app identity, live-provider
connectivity, or continuation of an operating paper session. Those require their
own current evidence; historical delivery receipts remain tied to their original
source. `cargo xtask extended` retains the optional documentation and deeper checks.

### Git hooks

`.pre-commit-config.yaml` wires the same repository gates into Git through the
[pre-commit](https://pre-commit.com) framework. Register them with `make hooks`
(it needs `pre-commit` already installed and does not install it); run every
commit-stage hook over the whole tree with `make hooks-run`.

| Stage | Command | Runs when |
| --- | --- | --- |
| commit | `cargo xtask rules` | always |
| commit | `cargo xtask fmt` | Rust files outside `desktop/src-tauri/` change |
| commit | `cargo fmt --manifest-path desktop/src-tauri/Cargo.toml --all -- --check` | `desktop/src-tauri/` changes |
| commit | `make scripts-check` | `scripts/` or the `Makefile` changes |
| commit | `bun run typecheck` and `bun run test` in `desktop/ui` | `desktop/ui/` changes; skipped with a notice when `desktop/ui/node_modules` is absent |
| push | `cargo xtask check` | always |
| manual | `cargo xtask ci`, `make check` | `pre-commit run --hook-stage manual --all-files` |

The hooks call the same `cargo xtask rules` as `cargo xtask ci`, `make check` and
CI. Besides the Cargo baseline, `rules` rejects unbounded channel constructor calls and imports in
production sources, a tracked or staged path under `.agents/`, `.claude/` or
`.codex/`, a tracked `.env` or `.env.*` file other than `.env.example`, an untracked
`Cargo.lock`, and workspace members not on edition 2024. Hooks
are a local convenience: `git commit --no-verify` and `git push --no-verify` skip
them, so `make check` remains the closure.

Official exchange references: [minute candles](https://docs.upbit.com/kr/reference/list-candles-minutes),
[day candles](https://docs.upbit.com/kr/reference/list-candles-days), and
[rate limits](https://docs.upbit.com/kr/reference/rate-limits).

## Agent skills

Repository-local skills live in `skill_backcraft/`. Point an agent at the relevant
`SKILL.md`, or register its individual folder with the agent's skill loader:

- [backcraft-experiment](skill_backcraft/backcraft-experiment/SKILL.md): collect data, author/revise policies, freeze plans and run backtests.
- [backcraft-research](skill_backcraft/backcraft-research/SKILL.md): preflight policy sweeps and plan/execute walk-forward, batch, shared-portfolio and regime studies.
- [backcraft-results](skill_backcraft/backcraft-results/SKILL.md): compare existing runs, interpret costs/exits, receive complete files and verify results.
- [backcraft-maintenance](skill_backcraft/backcraft-maintenance/SKILL.md): inspect database/WAL/storage usage, run backups/checkpoints/compaction and execute approved deletions.

Each folder includes `agents/openai.yaml` discovery metadata. The repository files
alone do not imply installation in a global skill directory or a remote plugin.
