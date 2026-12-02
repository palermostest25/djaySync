#!/usr/bin/env python3
"""Check that docs/openapi.yaml documents exactly the routes in the protocol crate."""
import re, sys, pathlib
root = pathlib.Path(__file__).resolve().parent.parent
src = (root / "crates/protocol/src/lib.rs").read_text()
routes = set(re.findall(r'\("(GET|POST|PUT|PATCH|DELETE)", "(/[^"]*)"\)', src))
spec = (root / "docs/openapi.yaml").read_text()
documented = set()
path = None
for line in spec.splitlines():
    m = re.match(r"^  (/\S*):\s*$", line)
    if m:
        path = m.group(1)
        continue
    m = re.match(r"^    (get|post|put|patch|delete):\s*$", line)
    if m and path:
        documented.add((m.group(1).upper(), path))
missing = sorted(routes - documented)
extra = sorted(documented - routes)
for r in missing: print("undocumented route:", *r)
for r in extra: print("documented but not in ROUTES:", *r)
sys.exit(1 if missing or extra else 0)
