#!/usr/bin/env python3
"""Execute closure gates and embed a source-bound build acceptance receipt.

This is trusted build-operator provenance, not a signature or market-validity
claim. A receipt is emitted only after actual child commands and schema checks
succeed. All MCP listeners/data roots are disposable loopback fixtures.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from research_mcp_e2e import IsolatedServer, current_source_digest


WORKSPACE = Path(__file__).resolve().parents[2]
SMOKE = "mcp::closure_tests::real_http_mcp_closes_research_runtime_contracts"
COMMANDS = {
    "canonical_ci": "cargo xtask ci",
    "public_schema": "backcraft schemas + TCP tools/list consistency",
    "critical_smoke": f"cargo test -p backcraft-interface --lib {SMOKE}",
}
OUTPUT_SCHEMAS = {
    "decision-analysis-response",
    "paper-decision-review", "paper-review-audit-response", "counterfactual-report",
    "sweep-preflight-report", "schedule-recovery-state",
    "portfolio-result-summary", "portfolio-equity", "portfolio-allocations",
    "portfolio-rebalances", "portfolio-contributions",
    "portfolio-regime-timeline", "portfolio-regime-summary",
}
TOOL_INPUT_SCHEMAS = {"tools/paper_review_query", "tools/decision_analysis_query"}


def run(arguments, log, environment):
    with log.open("w", encoding="utf-8") as output:
        result = subprocess.run(
            arguments, cwd=WORKSPACE, env=environment,
            stdout=output, stderr=subprocess.STDOUT, check=False,
        )
    if result.returncode:
        raise RuntimeError(f"gate failed ({result.returncode}); inspect {log}")


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def tool_schema_mismatches(tools, schema_root):
    """Names whose served inputSchema differs from or lacks `tools/<name>.json`.

    A lane lists a subset of the registry, so a file no listed tool owns is not
    an error here; the Rust schemas test pins tools/ to the whole registry.
    """
    return [
        tool["name"] for tool in sorted(tools, key=lambda tool: tool["name"])
        if not (path := schema_root / "tools" / f"{tool['name']}.json").is_file()
        or json.loads(path.read_text()) != tool["inputSchema"]
    ]


def schemas_match(tools, schema_root):
    mismatches = tool_schema_mismatches(tools, schema_root)
    if mismatches:
        raise RuntimeError(f"generated tool schemas differ from tools/list: {mismatches}")
    observed = {tool["name"]: tool["inputSchema"] for tool in tools}
    files = {path.relative_to(schema_root).with_suffix("").as_posix() for path in schema_root.rglob("*.json")}
    required = OUTPUT_SCHEMAS | TOOL_INPUT_SCHEMAS
    if not required <= files:
        raise RuntimeError(f"missing public schemas: {sorted(required - files)}")
    every = sorted(schema_root.rglob("*.json"))
    return {
        "tools": len(tools), "compared_inputs": sorted(observed), "schemas": len(every),
        "schema_sha256": {str(path.relative_to(schema_root)): digest(path) for path in every},
    }


def inspect_binary(binary, evidence, schema_root=None):
    with tempfile.TemporaryDirectory(prefix="sky-backcraft-identity-") as temporary:
        # lab_status and the compared authoring tools are served only on the
        # loopback CLI lane; the Local /mcp lists realtime_status only.
        server = IsolatedServer(binary, Path(temporary) / "data", evidence / "identity-server.log")
        try:
            client = server.start_cli()
            status = client.call("lab_status", {})
            if schema_root is not None:
                compared = schemas_match(client.rpc("tools/list")["tools"], schema_root)
                compared["source_digest"] = status["source_digest"]
                compared["code_revision"] = status["code_revision"]
                (evidence / "public-schema.log").write_text(json.dumps(compared, sort_keys=True) + "\n")
            return status
        finally:
            server.stop()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path, required=True)
    parser.add_argument("--evidence-dir", type=Path, required=True)
    arguments = parser.parse_args()
    target = arguments.target_dir.resolve()
    if target.parts[:2] == ("/", "Volumes"):
        volume = Path("/Volumes") / target.parts[2]
        if volume.stat().st_dev == Path("/Volumes").stat().st_dev:
            raise RuntimeError(f"build volume is not mounted: {volume}")
    evidence = arguments.evidence_dir.resolve()
    evidence.mkdir(parents=True, exist_ok=True)
    environment = os.environ.copy()
    environment.update(CARGO_TARGET_DIR=str(target), CARGO_INCREMENTAL="0", CARGO_BUILD_JOBS="1")
    environment.pop("SKY_BACKCRAFT_VERIFICATION_RECEIPT", None)
    environment.pop("BACKCRAFT_VERIFICATION_RECEIPT", None)
    source = current_source_digest()
    print("Running canonical CI", flush=True)
    run(["cargo", "xtask", "ci"], evidence / "canonical-ci.log", environment)
    run(["cargo", "build", "--locked", "--bin", "backcraft"], evidence / "build-unverified.log", environment)
    binary = target / "debug" / "backcraft"
    with tempfile.TemporaryDirectory(prefix="sky-backcraft-schemas-") as temporary:
        schema_root = Path(temporary)
        run([str(binary), "schemas", "--out", str(schema_root)], evidence / "schema-generation.log", environment)
        print("Comparing generated schemas with actual TCP MCP contracts", flush=True)
        status = inspect_binary(binary, evidence, schema_root)
        for path in schema_root.rglob("*.json"):
            destination = WORKSPACE / "docs" / "schema" / path.relative_to(schema_root)
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(path, destination)
    if status["implementation_status"] != "IMPLEMENTED_UNVERIFIED":
        raise RuntimeError("acceptance must start with receipt absent")
    if status["source_digest"] != source:
        raise RuntimeError("binary does not match source under verification")
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=WORKSPACE).decode().strip()
    dirty = subprocess.check_output(["git", "status", "--porcelain", "--untracked-files=normal"], cwd=WORKSPACE)
    if dirty:
        revision += "-dirty"
    if status["code_revision"] != revision:
        raise RuntimeError("binary revision does not match the originating Git checkout")
    print("Running the critical real HTTP/MCP journey", flush=True)
    run(["cargo", "test", "-p", "backcraft-interface", "--lib", SMOKE], evidence / "critical-smoke.log", environment)
    if current_source_digest() != source:
        raise RuntimeError("source changed during acceptance; receipt refused")
    identity_fields = ["code_revision", "source_digest", "lockfile_digest", "schema_version", "engine_version", "toolchain"]
    receipt = {"receipt_version": 1, **{key: status[key] for key in identity_fields}}
    logs = {"canonical_ci": "canonical-ci.log", "public_schema": "public-schema.log", "critical_smoke": "critical-smoke.log"}
    receipt["gates"] = {
        key: {"command": COMMANDS[key], "status": "PASS", "log_sha256": digest(evidence / filename)}
        for key, filename in logs.items()
    }
    compact_receipt = json.dumps(receipt, separators=(",", ":"), sort_keys=True)
    (evidence / "verification-receipt.json").write_text(compact_receipt + "\n")
    environment["SKY_BACKCRAFT_VERIFICATION_RECEIPT"] = compact_receipt
    print("Building receipt-bearing artifact and checking its actual MCP status", flush=True)
    run(["cargo", "build", "--locked", "--bin", "backcraft"], evidence / "build-verified.log", environment)
    final = inspect_binary(binary, evidence)
    if final["implementation_status"] != "VERIFIED" or final["verification_receipt"] != receipt:
        raise RuntimeError("final artifact did not validate the executed gate receipt")
    if any(final[key] != receipt[key] for key in identity_fields):
        raise RuntimeError("final artifact identity changed")
    if final["scope"]["execution_origin"] != "SIMULATED_ONLY" or final["scope"]["fill_observed"]:
        raise RuntimeError("simulation boundary violated")
    (evidence / "verified-artifact-status.json").write_text(json.dumps(final, indent=2) + "\n")
    print(json.dumps({"status": "PASS", "source_digest": source, "binary": str(binary), "receipt": str(evidence / "verification-receipt.json")}), flush=True)


if __name__ == "__main__":
    main()
