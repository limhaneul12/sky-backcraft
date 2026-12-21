# Explicit request examples

`collect-h1.json` requests completed public Upbit candles for a fixed seven-day UTC window with 256 warmup bars. Review the dates rather than assuming they represent the latest week.

Run collection, then replace the placeholder in `plan-h1.json` with the returned immutable dataset ID. The plan explicitly includes S1-S5, Buy & Hold and the S5 coverage control for all three supported markets. With no eligible Evidence snapshot, S5 and its coverage control are blocked and retain null performance.

`policy-create-custom.json` shows a minimal `RULES` EMA crossover policy, and `policy-create-daytrader-rules.json` shows an Exit-First multi-timeframe intraday `RULES` policy (`D1` trend filter + `M15` opening-range breakout + `-80 bps` stop / `TRAILING_DRAWDOWN_BPS` / `+160 bps` `2R` target / `72`-bar time stop).

Fees, quantity step and historical applicability of the documented tick ladder are explicit research assumptions. These examples neither use private APIs nor submit orders.

See [the operator guide](../operator-guide.md) for commands, durable jobs, export, independent verification and replay.

After `export_report` reaches `COMPLETED` or `PARTIAL`, use its opaque job ID to
receive every catalogued file through the server's CLI endpoint (`job_control` and `artifact_query` are CLI-only; `--data-root` is the running server's data root):

```sh
python3 scripts/python/download-export.py \
  --data-root data \
  --job-id <completed-export-job-id> \
  --output received-export
```

The receiver uses only the Python standard library. It follows each descriptor's
`artifact_query` read arguments in at most 128 KiB `HEX` chunks, verifies chunk hashes,
whole-file byte counts and SHA-256, verifies decoded gzip identity when present, and
refuses to overwrite an existing output file. `--output` is a client destination, not
a server filesystem path.
