# lab_status

Lab version, implemented capabilities, exposure mode and fixed resource limits. Call it first to
confirm the CLI reaches the server you expect.

Side effect: read.

## Example

```json
{}
```

```sh
backcraft call lab_status --request - <<< '{}'
```

## Notes

- Takes no input. Reports `version`, `code_revision`, `schema_version`, `tool_envelope_version`
  (envelope 1.0), engine and rounding versions, `implementation_status`, `implemented` capabilities,
  `transport.auth` (`cli_bearer` on the CLI lane) and `cli_only_tools` for this exposure.
- `implementation_status` is `VERIFIED` only when the build carries a verification receipt;
  otherwise `IMPLEMENTED_UNVERIFIED`.

Schema: [`schema/tools/lab_status.json`](schema/tools/lab_status.json).
