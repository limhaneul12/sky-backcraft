# Upbit maintenance evidence

Sky Backcraft classifies quality issues at the response boundary. The stored
`QualityIssue`, dataset status, severity, row set, semantic digest, provenance
digest, and blocking decision remain unchanged.

The static catalog version is `upbit-maintenance-2026-v1`. It contains only
completed maintenance notices whose restart was confirmed by Upbit.

| Notice | Announced start (KST / UTC) | Confirmed resume (KST / UTC) | Notice update confirming resume |
| --- | --- | --- | --- |
| [2026 January maintenance](https://docs.upbit.com/kr/changelog/scheduled_server_maintenance_26_jan) | 2026-01-01 02:00 / 2025-12-31 17:00Z | 2026-01-01 06:50 / 2025-12-31 21:50Z | 2026-01-01 06:42 KST |
| [2026-04-13 maintenance](https://docs.upbit.com/kr/changelog/server_maintenance_0413) | 2026-04-13 02:00 / 2026-04-12 17:00Z | 2026-04-13 07:30 / 2026-04-12 22:30Z | 2026-04-13 07:21 KST |
| [2026-07-06 maintenance](https://docs.upbit.com/kr/changelog/server_maintenance_0706) | 2026-07-06 02:00 / 2026-07-05 17:00Z | 2026-07-06 06:40 / 2026-07-05 21:40Z | 2026-07-06 06:36 KST |

The three observed gaps total 30 hourly bars across BTC, ETH, and XRP. They are
fully contained by official completed-maintenance windows, but the notices do
not establish the exact instant trading stopped. They therefore remain
`cause=UNKNOWN` with
`cause_basis=OFFICIAL_COMPLETED_MAINTENANCE_MATCH`; this is a
maintenance-correlated classification, not an unqualified confirmed cause.
Every current evidence item sets `exact_start_unconfirmed=true`.
The response `explanation` states that an official completed-maintenance notice
covers the gap, the exact interruption bounds remain unconfirmed, no
halt-order/valuation/resumption rules were applied, and dataset blocking is
unchanged. This text is derived from the typed cause and basis; it is not stored
in or hashed with the dataset.

`CONFIRMED_TRADING_INTERRUPTION` requires evidence for both the actual
interruption start and confirmed resume. The catalog supports a confirmed-start
field, but all three current entries leave it empty. Even a confirmed-bounds
classification does not imply execution support; its explanation states that
no halt-order, valuation, or resumption rules were applied. A partial overlap
remains `UNKNOWN` with `cause_basis=PARTIAL_MAINTENANCE_OVERLAP` and may include
the overlapping notice as candidate evidence. A gap with no matching notice
remains `UNKNOWN` with `cause_basis=UNEXPLAINED` and no evidence.

`SOURCE_CORRUPT` is presented as `COLLECTION_FAILURE` with
`cause_basis=SOURCE_CORRUPTION` because that quality kind already proves a
source-processing failure. Other non-gap quality issues have no cause or basis
classification. The projection does not infer a failed request from an absent
candle or incomplete page history.

Maintenance classification does not unblock a dataset. Sky Backcraft does not
interpolate prices, remove time, fabricate candles, or invent order/valuation
behavior during a trading interruption. Supporting execution across these
windows would first require explicit no-order, valuation-price, and
post-resumption rules.
