# Backcraft CLI manual

`backcraft` runs the research, paper and maintenance tools on the machine that runs the Sky Backcraft
server. Each tool has its own page beside this file, linked in the table at the end; load only the one you need.

## MCP or CLI

A tool lives on one endpoint. MCP serves only what needs the owner's grant or shows the private
realtime feed; the other 31 tools, `lab_status` included, are CLI-only.

| Endpoint | Tools |
|---|---|
| OAuth MCP with remote trading (14) | `realtime_status`; trading read: `upbit_account_balances`, `upbit_order_chance`, `upbit_order_get`, `upbit_orders_open`, `upbit_orders_closed`, `automation_session_query`, `live_status`, `portfolio_overview`; trading control: `automation_adoption_write`, `automation_capital_write`, `automation_session_write`, `live_order_control`, `trading_control` |
| OAuth MCP without remote trading, Local `/mcp` | `realtime_status` only |
| CLI (`backcraft call`) | the 31 tools below |

## Connect

`call`, `tools` and `tool-schema` never open the database. They read `<data-root>/.cli-endpoint.json`
(mode 0600, written by the running desktop app or `backcraft mcp-serve`, removed when it stops) and
call its `127.0.0.1` listener with the per-process token.

Data root, first match wins:

1. `--data-root <dir>`
2. `BACKCRAFT_DATA_ROOT` when it is not empty
3. `./data`, when it holds the descriptor
4. the desktop app's root, `~/Library/Application Support/Sky Backcraft/research`, or `public-research`
   when only that one holds a descriptor

If `./data` and the desktop root both have one, `./data` wins and stderr says so.

| Error | Meaning and fix |
|---|---|
| `NETWORK_UNAVAILABLE: no running backcraft server owns data root …` | No descriptor, or a stale one. Start the desktop app; never a second server on the same root. |
| `RATE_LIMITED: … CLI endpoint request limit …` | Retry shortly. |
| `INVALID_CONFIG: an HTTP proxy is configured …` | Add `127.0.0.1` to `NO_PROXY`. |
| `INVALID_CONFIG: refusing .cli-endpoint.json: …` | Malformed or unsafe descriptor. Restart the server. |
| `CONFLICT: another application owns this data root` | A native subcommand needs storage the server owns. Use `backcraft call`. |

## Commands

```sh
backcraft tools                                   # name<TAB>read|write|destructive<TAB>summary
backcraft tool-schema <tool> [--pretty]           # the tool's input JSON Schema
backcraft tool-schema <tool> --actions            # name<TAB>summary per action
backcraft tool-schema <tool> --action <name>      # schema narrowed to one action, its $defs and examples
backcraft call <tool> --request <file|-> [--pretty]
```

All take `--data-root`. `--action` selects by the tool's tag (`kind` for `resource_delete_preview`);
untagged tools refuse it. `call` reads a JSON or TOML file, or JSON on stdin with `-`; the request is
one object of tool arguments.

Output and exit codes:

- Success: exit 0, one line of JSON on stdout, indented with `--pretty`.
- Tool error: exit 1, one JSON object on stderr: `{"tool","code","error","hint"}`. `code` is the
  JSON-RPC code of a protocol error (`-32602` for a malformed request) and `null` for a tool error.
  `hint` carries `error_code`, `retryable`, `offending_field`, `minimal_fix_hint`; `CONTRACT_PARSE`
  means the request did not match the schema and nothing ran.
- Local error (connection, bad file): exit 1, `backcraft: <CODE>: <message>` on stderr.

Tool envelope 1.0: list actions return `{items, returned_count, total_count, next_cursor}`, `limit`
50 by default. Send `next_cursor` back unchanged as `cursor` until it is `null`; older paging names
(`offset`, `after_*`, `before_revision_number`) are refused together with `cursor`. Amounts are decimal
strings, times UTC RFC 3339 with `Z`.

Writes take a `request_id`: the same id and content returns the first result, different content is
`CONFLICT`. After a lost reply, resend it unchanged or read the receipt; never use a new id.

## Native subcommands

Subcommands that open storage fail with `CONFLICT` while a server owns the root.

| Command | Purpose | Server must be stopped |
|---|---|---|
| `mcp-serve` | run the server (MCP, CLI endpoint) | it is the server |
| `mcp-selfcheck [--url]` | tokenless `realtime_status` check | no |
| `schemas [--out skill_backcraft/cli_skill_guide/schema]` | write the contract schemas and `tools/<tool>.json` as served | no |
| `preflight --request <spec>` | offline `preflight_backtest` | no |
| `daily-debrief --request <evidence>` | build a KST daily debrief | no |
| `daily-debrief-receipt --request <receipt>` | import a receipt, through the server when one runs | no |
| `verify-export`, `replay-export`, `metrics-review`, `reproduction-package --directory <dir>` | read a local export package | no |
| `shadow-compare --directory <dir> --baseline <model> --shadow <model>` | compare two models of an export | no |
| `probe [--no-save]` | fetch public candles; `--no-save` skips storage | yes, unless `--no-save` |
| `collect`, `plan`, `job`, `job-control`, `evidence-register`, `policy-write`, `policy-query`, `history-query`, `research-suite`, `collection-schedule`, `storage-maintenance` `--request <file>` | direct-open variants of the tools | yes |
| `derive-dataset --source <id> --interval <h1\|h4\|d1>` | resample a stored dataset | yes |
| `backup --destination <new dir>` | copy the data root | yes |
| `restore --backup <dir> --data-root <new dir>` | restore into a new root | the new root is unused |
| `reseed-policies` | reinstall deleted builtin policies | yes |

## Safety

- The CLI lane uses a credential-free mock exchange: no account reads, no order send, test or cancel,
  no trading controls. Those are MCP tools behind the owner's grant.
- `upbit_order_preview` only validates. Paper sessions and backtests are simulations.
- Hard delete: `resource_delete_preview`, show the scope to the user, then send the unchanged preview
  within 600 s to `resource_hard_delete` (or `storage_maintenance` `hard_delete_batch`). Policies also
  have `policy_delete_write`. Deletes are irreversible; never resend one after a lost reply.
- No tool accepts a filesystem path, a URL, SQL or code.

## Tools

Each tool with the side-effect marker `backcraft tools` prints, in workflow order:

| Step | Tools |
|---|---|
| Status and market | [`lab_status`](lab_status.md) read, [`market_catalog_query`](market_catalog_query.md) read, [`market_microstructure_query`](market_microstructure_query.md) read, [`probe_upbit`](probe_upbit.md) write, [`upbit_order_preview`](upbit_order_preview.md) read |
| Data | [`collect_data`](collect_data.md) write, [`collection_schedule`](collection_schedule.md) write, [`dataset_query`](dataset_query.md) read |
| Policy | [`policy_write`](policy_write.md) write, [`policy_query`](policy_query.md) read |
| Backtest | [`preflight_backtest`](preflight_backtest.md) read, [`plan_backtest`](plan_backtest.md) write, [`run_backtests`](run_backtests.md) write, [`job_control`](job_control.md) write, [`history_query`](history_query.md) read |
| Research | [`portfolio_backtest`](portfolio_backtest.md) write, [`research_suite`](research_suite.md) write |
| Paper | [`paper_session_query`](paper_session_query.md) write, [`paper_session_write`](paper_session_write.md) write, [`paper_review_query`](paper_review_query.md) read, [`decision_analysis_query`](decision_analysis_query.md) read |
| Results | [`result_query`](result_query.md) read, [`export_report`](export_report.md) write, [`artifact_query`](artifact_query.md) read, [`verify_run`](verify_run.md) write, [`daily_debrief_receipt`](daily_debrief_receipt.md) write |
| Maintenance | [`storage_maintenance`](storage_maintenance.md) destructive, [`resource_delete_preview`](resource_delete_preview.md) read, [`resource_hard_delete`](resource_hard_delete.md) destructive, [`policy_delete_query`](policy_delete_query.md) read, [`policy_delete_write`](policy_delete_write.md) destructive |

Schemas: `schema/tools/<tool>.json` (`backcraft schemas --out skill_backcraft/cli_skill_guide/schema`), or `backcraft tool-schema <tool>`.
