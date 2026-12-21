"""Closure parity must flag any served input schema that differs from its published file."""

import json
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from final_closure_verify import tool_schema_mismatches


SCHEMA = {
    "type": "object", "additionalProperties": False,
    "properties": {"action": {"enum": ["list", "get"]}, "id": {"type": "string"}},
    "oneOf": [
        {"type": "object", "properties": {"action": {"const": "list"}}, "required": ["action"]},
        {"type": "object", "properties": {"action": {"const": "get"}, "id": {"type": "string"}},
         "required": ["action", "id"]},
    ],
}


class McpSchemaParityTests(unittest.TestCase):
    def test_served_schema_must_equal_its_tools_file(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "tools").mkdir()
            (root / "tools" / "thing_query.json").write_text(json.dumps(SCHEMA, indent=2) + "\n")
            # A file no listed tool owns is another lane's tool, not a mismatch.
            (root / "tools" / "other_lane.json").write_text("{}\n")
            served = [{"name": "thing_query", "inputSchema": json.loads(json.dumps(SCHEMA))}]
            self.assertEqual(tool_schema_mismatches(served, root), [])

            changed = json.loads(json.dumps(SCHEMA))
            changed["oneOf"][1]["required"] = ["action"]
            self.assertEqual(
                tool_schema_mismatches([{"name": "thing_query", "inputSchema": changed}], root),
                ["thing_query"])
            self.assertEqual(
                tool_schema_mismatches([{"name": "missing_query", "inputSchema": SCHEMA}], root),
                ["missing_query"])


if __name__ == "__main__":
    unittest.main()
