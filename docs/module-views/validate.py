#!/usr/bin/env python3
"""Validate the draft view/ABI schemas and the worked examples (ADR 0001)."""
import json
import sys
from pathlib import Path

from jsonschema import Draft202012Validator
from referencing import Registry, Resource

HERE = Path(__file__).resolve().parent
BASE = "https://codegraph.yestech.group/"

schemas = {p.name: json.loads(p.read_text()) for p in HERE.glob("*.schema.json")}
registry = Registry()
for name, schema in schemas.items():
    resource = Resource.from_contents(schema)
    registry = registry.with_resource(schema["$id"], resource)
    # Relative refs ("types.v1.schema.json#/...") resolve against the $id's directory.
    for prefix in ("views/types/", "views/persistence/", "views/ui/", "module/1/"):
        registry = registry.with_resource(BASE + prefix + name, resource)

for name, schema in schemas.items():
    Draft202012Validator.check_schema(schema)

CHECKS = [
    ("module-descriptor.schema.json", "examples/mssql-ddl.descriptor.json"),
    ("generate-request.schema.json", "examples/mssql-ddl.generate-request.json"),
    ("generate-response.schema.json", "examples/mssql-ddl.generate-response.json"),
]
failed = False
for schema_name, example in CHECKS:
    validator = Draft202012Validator(schemas[schema_name], registry=registry)
    errors = sorted(validator.iter_errors(json.loads((HERE / example).read_text())), key=str)
    for error in errors:
        failed = True
        print(f"FAIL {example}: {'/'.join(map(str, error.absolute_path))}: {error.message}")
    if not errors:
        print(f"ok   {example}")

# Negative check: the output policy pattern rejects traversal and absolute paths.
response = Draft202012Validator(schemas["generate-response.schema.json"], registry=registry)
for bad in ("../escape.sql", "/etc/passwd", "db/../../x"):
    if response.is_valid({"files": [{"path": bad, "content": ""}], "diagnostics": []}):
        failed = True
        print(f"FAIL path policy accepted {bad!r}")
print("ok   path policy rejects traversal and absolute paths" if not failed else "")
sys.exit(1 if failed else 0)
