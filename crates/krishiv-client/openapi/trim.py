#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Writes the client's pin of the platform's API document: only the operations the client calls and the
schemas they reference, with every description, summary, example and `x-` annotation removed.

    python3 trim.py SOURCE.json OUT.json "post /api/v1/auth/device" "get /api/v1/me" ...
"""

import json
import sys

DROP = {"description", "summary", "examples", "example", "title", "externalDocs", "tags"}


def strip(node, names=False):
    """`node` without prose; `names` when its keys are a schema's property names, which are kept."""
    if isinstance(node, dict):
        return {
            k: strip(v, k == "properties" and not names)
            for k, v in node.items()
            if names or (k not in DROP and not k.startswith("x-"))
        }
    if isinstance(node, list):
        return [strip(v) for v in node]
    return node


def refs(node, found):
    if isinstance(node, dict):
        ref = node.get("$ref")
        if isinstance(ref, str) and ref.startswith("#/components/schemas/"):
            found.add(ref.rsplit("/", 1)[1])
        for v in node.values():
            refs(v, found)
    elif isinstance(node, list):
        for v in node:
            refs(v, found)


def main(argv):
    if len(argv) < 4:
        sys.exit(__doc__)
    with open(argv[1], encoding="utf-8") as f:
        doc = json.load(f)
    paths = {}
    for call in argv[3:]:
        method, path = call.split(" ", 1)
        op = doc["paths"][path][method]
        paths.setdefault(path, {})[method] = strip(op)
    schemas = doc["components"]["schemas"]
    keep = set()
    todo = set()
    refs(paths, todo)
    while todo:
        name = todo.pop()
        if name in keep:
            continue
        keep.add(name)
        refs(schemas[name], todo)
    out = {
        "openapi": doc["openapi"],
        "info": {"title": "Krishiv platform API (the client's subset)", "version": doc["info"]["version"]},
        "paths": dict(sorted(paths.items())),
        "components": {"schemas": {n: strip(schemas[n]) for n in sorted(keep)}},
    }
    with open(argv[2], "w", encoding="utf-8") as f:
        json.dump(out, f, indent=2, sort_keys=False)
        f.write("\n")


if __name__ == "__main__":
    main(sys.argv)
