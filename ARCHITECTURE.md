# Workspace architecture

Sky Backcraft is one research-and-trading application built from a Cargo
workspace of responsibility crates under `crates/`. This document records the
target layout, the dependency direction, why each boundary sits where it does,
and how far the migration from the original single crate has come.

## Target layout

```
crates/
  backcraft-contracts    request, response and domain types shared by every layer
  backcraft-market       public market-data client, candle decoding, collection
                         assembly, feed telemetry
  backcraft-engine       backtest engine, policy engine and compiler, indicators,
                         evidence, regime, data quality, scheduling, the pure
                         automation core (venue port, protection, order checks)
  backcraft-research     research suites, pure planning, portfolio
  backcraft-reporting    results, reviews, exports, export replay,
                         decision analysis, the accounting verifier
  backcraft-paper        paper sessions over the engine, their checkpoints,
                         shadow comparison and session verification
  backcraft-upbit        exchange integration without storage
  backcraft-storage      the SQLite owner, migrations and every store
  backcraft-runtime      job runner, automation service, realtime feeds,
                         trading and live-order control services
  backcraft-interface    MCP server and tools, local loopback bearer auth,
                         desktop API projections, realtime event stream,
                         transports, log output
  backcraft-cli          the `backcraft` binary: command parsing and dispatch,
                         loopback listener wiring, CLI/MCP endpoints, `mcp-stdio`
                         bridge, build identity and receipt verification
xtask                    repository gates
```

Dependencies point downward only. `backcraft-contracts` depends on no other
workspace crate. `backcraft-storage` is a sink for domain crates: stores are
implemented there and consumed by `backcraft-runtime` and
`backcraft-interface`. `desktop/src-tauri` is a separate workspace that talks
to the binary over its local endpoint and has no path dependency on these
crates.

Storage depends on contracts, market, engine, research, reporting, paper and
upbit, and on nothing above it. The domain edges carry the types it persists
and reads back: engine automation and evidence types, market recovery
observations, paper checkpoints, research and reporting results, and the
exchange integration's control state and account balances. Storage parses and
checks raw source URLs with `url`, not the HTTP client. Its fixtures for the
runtime tests (`storage::test_support`, the mock venue and seeding helpers,
and the public `Store` connection) exist only under the `test-support`
feature, which only dev-dependencies enable.

`backcraft-runtime` (jobs and the coordinator, automation, the exchange
control services, the public realtime feed, plan preparation and collection)
depends on contracts, market, engine, research, reporting, paper, upbit and
storage, and on nothing above it. Its `test-support` feature, again enabled
only by dev-dependencies, keeps for the binary's tests what they saw while
the runtime lived in the binary crate: MOCK automation mode, the durable mock
venue and its seeding at start, no production public feed, the mock order
cancellation at stop, the build-identity fallback and
`LiveOrderControlService::for_tests`. Loopback
feed fixtures and the other entry points only the runtime's own tests use
stay `cfg(test)`. The binary's integration tests that spawn `backcraft` run a
copy built without these features (`cargo xtask test` passes it in
`BACKCRAFT_E2E_BINARY`).

`backcraft-interface` (the MCP server and its tools, local loopback bearer auth,
the desktop API projections, the realtime event stream, the listener transport and
the log subscriber) depends on runtime, storage and every crate below them, and on
nothing above it. It has no `test-support` feature: its test-only
constructors stay `cfg(test)`, and it reaches the lower crates' fixtures only
through dev-dependencies. The CLI endpoint (the `.cli-endpoint.json`
descriptor and the thin client `backcraft call`, `tools` and `tool-schema`
use) stays with the binary: it is how the binary talks to a running copy of
itself, and it uses the interface only as a client.

## Decisions

**Storage stays one crate.** It is one connection owner with 71 `impl Store`
blocks in 67 files and about 280 public methods; splitting it by domain would
force about 96 non-public items and the connection itself to become public, cut
through transactions the LIVE path needs atomic (emergency stop with rejection
of unsent orders, admission reading the control tables in its own transaction),
and buy a compile-time gain nobody has measured. Since 2026-12-22 the stores
are grouped under `storage/` into domain modules (`market`, `research`,
`paper_store`, `live`, `maintenance`) over a core (`owner`, `lifecycle`,
`migrations`, `codec`, `fs_guard`), and cross-domain reach is limited to
`pub(in crate::storage)`. The `backcraft_storage::storage::` path stutter stays:
removing it changes every consumer and is a separate change. The database owner
module is merged into storage, which removed the mutual dependency between the
two.

**Control services move to the runtime.** The trading-control and
live-order-control services hold a database handle, which made the exchange
integration depend on storage. Their state types and the transition decision
stay with the exchange integration; the services that persist and coordinate
move up to the runtime. This is the only cut that changes ownership rather
than location.

**The real-money control plane is a capability, not a visibility.** The
live-order send gate, the risk guard and the trading-control state machine
decide whether real orders may leave the process. Once the exchange
integration is its own crate, `pub(crate)` no longer keeps other crates away
from them, so each is split into a shared handle and a controller. The shared
`LiveOrderSendGate` and `RiskGuard` are cloneable and only read state or fence
an order effect. The `LiveOrderSendController` (close, open, drain, transition
lock) and the `RiskGuardController` (latch Pause and Emergency Stop, apply
durable readback) are not `Clone` and have no constructor of their own: the
gate and guard constructors return them once, the exchange service
constructors pass them out as `ExchangeControllers`, and process start-up hands
them to the trading-control and live-order control services. No accessor
produces a controller for an existing gate or guard, so a crate that receives
only the exchange service can read the latch but cannot open the gate or clear
an Emergency Stop. Clearing an Emergency Stop without durable readback exists
only in tests. The private-account readiness fence, the third gate on a live
order POST, follows the same pattern: the shared `PrivateReadinessFence` reads
the phase and generation and keeps the closing transitions (invalidate for
recovery, stop, owner failure, manual restart), and the
`PrivateReadinessController` alone admits a generation (`mark_ready`) or
refreshes its reconciliation clock (`record_reconciled`). The realtime
channel constructor issues that controller inside the consumer it returns,
which goes to the job coordinator that publishes the durable baseline and
reads back buffered orders. A fence has one controller: a second request for
channels on the same fence is an error, and job start-up fails on it. A live client exists outside the exchange integration
only through the exchange-service constructors: the raw client constructors,
`LiveOrderSendGate::new_disabled` and credential loading are crate-private
(the gate constructor is public only under `test-support`), the constructors
that can submit create the send gate themselves and return its controller, and
the one gateless live constructor (`init_from_env_read_only`) fixes the
execution policy to `Disabled`, so it cannot submit by construction. The venue
client never consults `RiskGuard`: its POST is held back by the execution
policy, the readiness fence and the send gate, and the automation service,
the only production caller of `VenueAdapter::submit_order`, checks the risk
latch before calling it. `RiskGuard::validate_order` and
`UpbitPrivateClient::submit_automation_order` have no production caller and
exist only under `test-support`. The transition decision and the state types stay pure and
public; the only writer of the persisted control state is storage's apply
path, called from the control services.

In the runtime, controllers enter through two constructors:
`ExchangeControlServices::new` (which builds the trading-control and
live-order control services from an exchange service and its controllers)
and the job runtime's start, which takes the risk controller. Start-up calls
both, and builds the control services of each exchange service once; the MCP
services and the desktop API all receive those services
(cheaply cloned handles sharing one state), so production code above the
runtime never names a controller type. Both constructors are public, and so
are the upbit crate's controller accessors, so this is how start-up is
written, not something the types enforce. The services keep the controllers
in private fields, and no runtime item returns a controller. The service
constructors that take a controller (`TradingControlService::production`
and `production_with_policy`, `LiveOrderControlService::new`) are crate-private;
tests above the runtime build a live-order service with
`LiveOrderControlService::for_tests`, which exists only under `test-support`. The
readiness controller never leaves the runtime: the job coordinator, which
publishes and reads back the private baseline, receives it with the private
event consumer.

**Durable mutations go through the runtime.** The interface and CLI layers
call storage for reads and call the runtime for durable mutations. Every
real-money write (order admission, claim, settlement and cancellation;
trading control; live-order control; account-flow acknowledgement; session
lifecycle; recovery) is called in production only from the runtime's jobs and
control services. The types do not enforce this: a `DatabaseHandle` runs any
store closure its holder passes, and the interface holds one for its reads,
so it is a property of the callers, which review keeps. Every hard delete (policy deletion, resource hard delete, the
desktop's direct delete and the hard-delete batch) goes through the runtime's
`DeletionService`. The direct storage writes that remain above the runtime
carry no order effect, and each is named here:

- policy registry writes and sweeps (`mcp.rs`);
- the desktop's stop-all for paper sessions;
- the CLI's debrief-receipt import and offline `backup` / `restore` commands;
- storage maintenance from the desktop (prune).

**What storage takes on the caller's word.** Storage enforces request
identity, sequences, the risk policy's arithmetic and the order state
machine inside its transactions, but four inputs it cannot check and takes
as given. Its only production callers for them are the runtime's control
services and jobs:

- `ControlDecisionContext { approval_valid, live_trading_enabled }` for a
  trading-control transition. The trading-control service sets
  `live_trading_enabled` from its exchange service's `LiveExecutionPolicy`,
  and `approval_valid` from an `OperatorApproval` the caller passes (or, in
  tests, from comparing the request's token with the token the service was
  built with). An `OperatorApproval` is a value, not a flag: only an
  `OperatorApprovalIssuer` makes one, a production process has one issuer,
  which the binary claims at start-up (a second claim is refused), and the
  binary hands it only to the MCP services' verifier. The verifier issues an
  approval only after checking the request itself: on the desktop exposure,
  the attestation the binary's desktop gate inserts after checking the Host
  header and the desktop bearer token of the loopback desktop listener; on the
  loopback Trading MCP exposure (`--trading-mcp`), the verified local
  `LocalTradingRole::Control` bearer token from `.mcp-endpoint.json` (while
  `live_order_control(enable)` remains strictly Desktop-only).
- `LiveExecutionPolicy` on automation writes, admission and claims. Jobs read
  it from the private venue client, whose policy the exchange service
  constructor fixed.
- `effective_gate_enabled` (with the expected send generation) when a
  live-order control request begins. The live-order control service reads
  both from the send gate under the controller's transition lock; the
  unavailable-control path passes `false`.
- The venue's order detail used to settle, reconcile or finalize a
  cancellation. Jobs pass the venue response after checking that its
  identifier matches the order and that the venue client serves the
  session's account.

**Pure helpers move down, database-bound code moves up.** Candle resampling
and plan-size arithmetic are pure and are used by several layers, so they live
in contracts. Planning is split into a pure planner (research) and the part
that loads inputs from storage (runtime). Collection publish paths follow the
same rule.

**Replay sits with reporting.** Export replay reads the export package type
and the semantic digest that reporting owns, and re-runs the engine. Its
lowest possible layer is therefore reporting, not research; nothing in
reporting depends on replay, so placing it there adds no cycle and needs no
inverted interface.

**Tests live in the lowest layer that owns what they exercise.** A test that
drives a lower module through a higher one (the planner, the store, the job
runtime, a control service) lives with the higher one, so no crate needs a
dev-dependency on a crate above it. Fixtures shared across layers are
`#[cfg(test)]` `test_support` modules of the lower layer; when that layer
becomes a crate they are exposed only through an opt-in `test-support`
feature that production builds do not enable. A crate that only tests or
those fixtures use is a dev-dependency or an optional dependency of that
feature, never a normal one: each responsibility crate's library target
rejects unused crate dependencies, so a test-only edge fails the build.

**Proof types are minted in one place.** Types that assert a verification
happened, such as verified provider-absence coverage, may only be constructed
by the code that performs the verification. Where a crate boundary would force
their constructor public, consumers get a narrowing operation instead and a
`cargo xtask rules` check restricts the constructor's call sites. Proof and
validation results whose fields other crates read (for example verified market rules,
validated order updates, strategy evaluations, engine checkpoints) are
`#[non_exhaustive]`, so other crates cannot build them with a struct literal;
the two that higher-layer tests construct directly drop that attribute only
under the `test-support` feature. That is not a guarantee against
deserialization: verified market rules and automation checkpoints derive
`Deserialize`, as do the engine state types restored from paper checkpoints
(engine state, account, pending execution, planned fill). Outside their own
crate they are rebuilt only from persisted state: storage reads rules back
from the automation order rows it wrote and restores paper market
checkpoints, and the job runtime restores automation evaluator checkpoints.
Readback is trusted because the database
owner is the only writer of those rows, not because of the attribute.

**Build-receipt verification stays with the binary.** It compares the
embedded receipt with the source, lockfile and toolchain identities that
`crates/backcraft-cli/build.rs` emits as compile-time environment variables, which exist
only while the binary crate compiles. It belongs to the binary, not the engine.

**Wire-visible identity is explicit.** The MCP server name, the HTTP user
agent and the version are constants owned by the binary, not values derived
from whichever crate happens to compile the code. The same holds for the build
identity that reproduction evidence publishes and export replay compares:
reporting owns a `BuildIdentity` value, the binary builds it once from its
compile-time environment, and passes it to those operations as an argument.
The job runtime writes that identity into run manifests and compares it during
export verification; the binary installs it once with
`jobs::install_build_identity` before any runtime starts, and a runtime started
without it refuses to start (tests fall back to a fixed test identity). Storage
and the runtime log every event under an explicit target constant,
`backcraft::` and the module path, so the `target` field of the JSON log lines
does not follow the code into another crate; the public WebSocket ticket
prefix and heartbeat payload are pinned constants too. The interface logs
under literal `backcraft::…` targets for the same reason, and
reports the package, version, build identity and verification receipt in
`lab_status` from a `ServerBuild` the binary installs once at start-up with
`install_server_build`; without it `lab_status` fails closed (the interface's
own tests fall back to a fixed test build). The MCP `serverInfo` is the name
`sky-backcraft` and that installed build's version, so neither a crate move nor
a library upgrade changes it.

**The binary was renamed last.** The former package `spot-lab` and its
folder `crates/backcraft-cli` became `backcraft-cli` with the binary `backcraft`, the
environment variables `BACKCRAFT_*`, and the log targets `backcraft::…`. No
compatibility alias is kept. Labels already written to data or sent on the
wire keep their old spelling and stay readable: the engine, strategy,
export, review, debrief, digest and reproduction schema labels, the CLI
endpoint schema, the realtime ticket prefix and heartbeat, the Upbit user
agent, the data root and its file names, and the container volume.

## What must not change

The split moves code and narrows or widens visibility. It does not change
behaviour. Every stage is accepted only if:

- the generated JSON schemas (`schemas --out`) are byte-identical before and
  after;
- the CLI help and error output are identical;
- the same tests exist and pass (`cargo xtask ci`);
- the helper source identity computed by `build.rs` and by the Python
  verifier agree and cover every workspace crate;
- the script checks and the packaged application build still pass.

## Migration status

| Stage | Content | State |
|---|---|---|
| 1 | Extract `backcraft-contracts` | done |
| 2 | Move pure helpers into contracts; move decision-analysis DTOs to reporting and feed telemetry to market | done |
| 3 | Merge the database owner into storage | done |
| 4 | Move control services to the runtime; split planning and collection publish paths | done |
| 5 | Relocate tests that would create dev-dependency cycles | done |
| 6 | Extract market, engine, research, reporting, paper, upbit, storage, runtime, interface, one crate per step | done |
| 7 | Rename the binary crate to `backcraft-cli` / `backcraft` | done |

`crates/backcraft-cli` holds the binary (`main.rs`), its build identity
(`identity`), receipt verification and the CLI endpoint.
Its only re-export is `contracts` (`pub use backcraft_contracts as contracts;`);
every other extracted crate is imported by its own name, so code that still
names an old in-crate path such as `crate::upbit` stops compiling and must be
repointed.

Two transitional aliases remain inside extracted crates:
`backcraft-reporting` declares a private `use backcraft_contracts as contracts;`
at its root so that the accounting verifier (`reporting/verify.rs`) moved
byte-identical. The alias is removed when that file is next edited for the
pending owner decision on the verifier. `backcraft-runtime` declares the same
private alias so that its modules, including files with open work in flight,
moved as renames; the alias goes when those paths are next repointed.
`backcraft-interface` declares it for the same reason.
