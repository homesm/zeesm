#!/usr/bin/env python3
"""Independent Draft 2020-12 validation of the published authoring contract.

Requires jsonschema==4.25.1. Compiler-to-daemon behavior is covered separately
by tests/support/profile_schema.rs; this checks the schema with another engine.
"""
import copy
import json
from pathlib import Path
import tomllib

from jsonschema import Draft202012Validator


def main():
    root = Path(__file__).resolve().parents[1]
    schema = json.loads((root / "schemas/profile-v1.schema.json").read_text())
    Draft202012Validator.check_schema(schema)
    validator = Draft202012Validator(schema)
    profiles = [tomllib.loads(p.read_text()) for p in sorted((root / "profiles").glob("*.toml"))]
    for profile in profiles:
        validator.validate(profile)
    original = tomllib.loads((root / "profiles/standard-on-off.toml").read_text())
    cases = 0

    def check(path, value, valid):
        nonlocal cases
        document = copy.deepcopy(original)
        parent = document
        for segment in path[:-1]:
            parent = parent[segment]
        parent[path[-1]] = value
        assert validator.is_valid(document) == valid, (path, value, valid)
        cases += 1

    for path, value in [
        (["schema_version"], 2), (["schema_version"], True),
        (["runtime_api"], 0), (["id"], ""), (["version"], ""),
        (["vendor"], "x" * 513), (["description"], "x" * 4097),
        (["unknown"], "no implicit extension"), (["matches"], []),
        (["matches", 0, "endpoint"], 0), (["matches", 0, "endpoint"], 241),
        (["matches", 0, "endpoint"], 1.5), (["matches", 0, "endpoint"], True),
        (["matches", 0, "input_clusters"], []),
        (["matches", 0, "input_clusters"], [6, 6]),
        (["matches", 0, "input_clusters"], [65536]),
        (["matches", 0, "input_clusters"], [True]),
        (["matches", 0, "output_clusters"], [1] * 65),
        (["matches", 0, "device_version"], 16),
        (["matches", 0, "unknown"], {}),
        (["matches", 0, "firmware_range"], {"parser": "arbitrary", "minimum": [1], "maximum": [2]}),
        (["matches", 0, "firmware_range"], {"parser": "dotted_u32", "minimum": [], "maximum": [2]}),
        (["components"], []), (["components"], original["components"] * 33),
        (["components", 0, "capabilities"], ["zeesm.switch@1"] * 2),
        (["components", 0, "key"], None),
        (["mappings"], original["mappings"] * 257),
        (["mappings", 0, "endpoint"], 241),
        (["mappings", 0, "cluster"], -1),
        (["mappings", 0, "attribute"], 65536),
        (["mappings", 0, "numerator"], 1),
        (["mappings", 0, "denominator"], 2),
        (["mappings", 0, "unknown"], 0),
    ]:
        check(path, value, False)
    for path, value in [
        (["vendor"], "é" * 512),  # Schema counts codepoints; runtime also bounds UTF-8 bytes.
        (["matches", 0, "endpoint"], 240),
        (["matches", 0, "output_clusters"], [0, 65535]),
        (["matches", 0, "firmware_range"], {"parser": "dotted_u32", "minimum": [1], "maximum": [2, 0, 0, 0]}),
        (["matches", 0, "endpoints"], [{"id": 240, "profile_id": 260, "device_id": 0, "input_clusters": [6], "output_clusters": []}]),
        (["matches", 0, "attributes"], [{"cluster": 6, "attribute": 0, "data_type": 32, "mask": 1, "equals": 1}]),
    ]:
        check(path, value, True)
    for numerator, denominator, valid in [(1, 2, True), (-1, -2, True), (-(2**63), 2**63-1, True), (1, 0, False), (2**63, 1, False)]:
        mapping = {**original["mappings"][0], "numerator": numerator, "denominator": denominator}
        check(["mappings", 0], mapping, valid)
    matcher = {**original["matches"][0], "firmware": "1", "firmware_range": {"parser": "dotted_u32", "minimum": [1], "maximum": [2]}}
    check(["matches", 0], matcher, False)
    event = {"component": "output", "primitive": "zcl.on_off_commands", "endpoint": 1, "actions": ["on", "off"]}
    check(["events"], [event], True)
    for key, value in [("endpoint", 241), ("endpoint", True), ("primitive", "arbitrary.code"),
                       ("actions", []), ("actions", ["on", "on"]), ("actions", ["invented"]),
                       ("component", ""), ("unknown", True)]:
        check(["events"], [{**event, key: value}], False)
    check(["events"], [event] * 65, False)
    check(["matches", 0], {"endpoint": 2, "input_clusters": [], "output_clusters": [6]}, True)
    check(["matches", 0], {"endpoint": 2, "input_clusters": [], "output_clusters": []}, False)
    print(json.dumps({"draft": "2020-12", "builtin_profiles": len(profiles), "independent_schema_cases": cases, "passed": True}))


if __name__ == "__main__":
    main()
