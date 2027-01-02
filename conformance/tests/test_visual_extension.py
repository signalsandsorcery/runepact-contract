"""The optional extension runepact.visual.v1 in the format 3 schema: manifests that pass and ones that must fail.

    python3 -EB conformance/tests/test_visual_extension.py

It needs Python 3.9 or later and nothing else. The small validator below knows exactly the JSON Schema words that
`v3/schema.json` uses, and a test fails when the schema starts to use one it does not know.
"""
from __future__ import annotations

import copy
import json
import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCHEMA = json.loads((ROOT / "v3" / "schema.json").read_text(encoding="utf-8"))
FIXTURES = ROOT / "fixtures" / "visual"
CASES = json.loads((FIXTURES / "cases.json").read_text(encoding="utf-8"))
NAME = CASES["extension"]

NOTES = {"$schema", "$id", "title", "description", "$defs"}
CHECKED = {
    "$ref", "type", "const", "enum", "required", "properties", "additionalProperties", "minProperties",
    "maxProperties", "items", "prefixItems", "minItems", "maxItems", "uniqueItems", "contains", "minimum", "maximum",
    "exclusiveMinimum", "exclusiveMaximum", "minLength", "maxLength", "pattern", "allOf", "anyOf", "oneOf", "not",
    "if", "then", "else",
}
TYPES = {
    "object": lambda v: isinstance(v, dict),
    "array": lambda v: isinstance(v, list),
    "string": lambda v: isinstance(v, str),
    "boolean": lambda v: isinstance(v, bool),
    "null": lambda v: v is None,
    "number": lambda v: isinstance(v, (int, float)) and not isinstance(v, bool),
    "integer": lambda v: (isinstance(v, int) and not isinstance(v, bool)) or (isinstance(v, float) and v.is_integer()),
}


def faults(value, schema, at="manifest"):
    """Every place where `value` breaks `schema`, as 'path: rule'."""
    if schema is True:
        return []
    if schema is False:
        return [f"{at}: nothing is allowed here"]
    found = []
    say = lambda rule: found.append(f"{at}: {rule}")
    if "$ref" in schema:
        target = SCHEMA
        for part in schema["$ref"].removeprefix("#/").split("/"):
            target = target[part]
        found += faults(value, target, at)
    if "type" in schema:
        kinds = schema["type"] if isinstance(schema["type"], list) else [schema["type"]]
        if not any(TYPES[kind](value) for kind in kinds):
            say(f"type {schema['type']}")
            return found
    if "const" in schema and value != schema["const"]:
        say("const")
    if "enum" in schema and value not in schema["enum"]:
        say("enum")
    if isinstance(value, dict):
        for key in schema.get("required", []):
            if key not in value:
                say(f"required {key}")
        known = schema.get("properties", {})
        for key, child in value.items():
            if key in known:
                found += faults(child, known[key], f"{at}.{key}")
            elif "additionalProperties" in schema:
                found += faults(child, schema["additionalProperties"], f"{at}.{key}")
        if len(value) < schema.get("minProperties", 0):
            say("minProperties")
        if len(value) > schema.get("maxProperties", len(value)):
            say("maxProperties")
    if isinstance(value, list):
        first = schema.get("prefixItems", [])
        for index, child in enumerate(value):
            if index < len(first):
                found += faults(child, first[index], f"{at}[{index}]")
            elif "items" in schema:
                found += faults(child, schema["items"], f"{at}[{index}]")
        if len(value) < schema.get("minItems", 0):
            say("minItems")
        if len(value) > schema.get("maxItems", len(value)):
            say("maxItems")
        if schema.get("uniqueItems") and len({json.dumps(one, sort_keys=True) for one in value}) != len(value):
            say("uniqueItems")
        if "contains" in schema and not any(not faults(one, schema["contains"], at) for one in value):
            say("contains")
    if TYPES["number"](value):
        if "minimum" in schema and value < schema["minimum"]:
            say("minimum")
        if "maximum" in schema and value > schema["maximum"]:
            say("maximum")
        if "exclusiveMinimum" in schema and value <= schema["exclusiveMinimum"]:
            say("exclusiveMinimum")
        if "exclusiveMaximum" in schema and value >= schema["exclusiveMaximum"]:
            say("exclusiveMaximum")
    if isinstance(value, str):
        if len(value) < schema.get("minLength", 0):
            say("minLength")
        if len(value) > schema.get("maxLength", len(value)):
            say("maxLength")
        if "pattern" in schema and not re.search(schema["pattern"], value):
            say("pattern")
    for child in schema.get("allOf", []):
        found += faults(value, child, at)
    if "anyOf" in schema and all(faults(value, child, at) for child in schema["anyOf"]):
        say("anyOf")
    if "oneOf" in schema and sum(1 for child in schema["oneOf"] if not faults(value, child, at)) != 1:
        say("oneOf")
    if "not" in schema and not faults(value, schema["not"], at):
        say("not")
    if "if" in schema:
        branch = "then" if not faults(value, schema["if"], at) else "else"
        if branch in schema:
            found += faults(value, schema[branch], at)
    return found


def words(node, into):
    """The JSON Schema words a schema uses (the names of properties and definitions are not words)."""
    if isinstance(node, list):
        for one in node:
            words(one, into)
    elif isinstance(node, dict):
        for key, child in node.items():
            into.add(key)
            if key in ("properties", "$defs"):
                for one in child.values():
                    words(one, into)
            elif key not in ("const", "enum", "required"):
                words(child, into)


def manifest_of(case):
    """The base song with the case's pictures in the three places the extension has."""
    manifest = json.loads((FIXTURES / CASES["base"]).read_text(encoding="utf-8"))
    if case["listed"]:
        manifest["extensionsUsed"] = [NAME]
    if case["song"] is not None:
        manifest[NAME] = copy.deepcopy(case["song"])
    if case["scene"] is not None:
        first = sorted(manifest["song"]["scenes"])[0]
        manifest["song"]["scenes"][first][NAME] = copy.deepcopy(case["scene"])
    if case["join"] is not None:
        manifest["edits"]["treatments"][0][NAME] = copy.deepcopy(case["join"])
    return manifest


class VisualExtension(unittest.TestCase):
    def test_the_validator_knows_every_word_the_schema_uses(self):
        used = set()
        words(SCHEMA, used)
        self.assertEqual(sorted(used - NOTES - CHECKED), [])

    def test_the_base_song_passes_and_a_broken_one_does_not(self):
        base = json.loads((FIXTURES / CASES["base"]).read_text(encoding="utf-8"))
        self.assertEqual(faults(base, SCHEMA), [])
        base["sampleRateHz"] = 44100
        self.assertEqual(faults(base, SCHEMA), ["manifest.sampleRateHz: const"])

    def test_a_song_without_the_extension_is_untouched_by_it(self):
        base = json.loads((FIXTURES / CASES["base"]).read_text(encoding="utf-8"))
        self.assertNotIn(NAME, json.dumps(base))
        self.assertNotIn(NAME, SCHEMA["required"])

    def test_the_cases_that_pass(self):
        passing = [case for case in CASES["cases"] if case["valid"]]
        self.assertGreaterEqual(len(passing), 5)
        for case in passing:
            with self.subTest(case["name"]):
                self.assertEqual(faults(manifest_of(case), SCHEMA), [], case["why"])

    def test_the_cases_that_must_fail_each_for_one_reason_in_the_extension(self):
        failing = [case for case in CASES["cases"] if not case["valid"]]
        self.assertGreaterEqual(len(failing), 15)
        for case in failing:
            with self.subTest(case["name"]):
                found = faults(manifest_of(case), SCHEMA)
                self.assertEqual(len(found), 1, f"{case['why']}: {found}")
                self.assertIn(NAME, found[0])

    def test_case_names_are_not_used_twice(self):
        names = [case["name"] for case in CASES["cases"]]
        self.assertEqual(len(names), len(set(names)))


if __name__ == "__main__":
    unittest.main()
