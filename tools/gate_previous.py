#!/usr/bin/env python3
"""Print the newest final pysacd release on PyPI at or below the version in pyproject.toml (the gate's PREVIOUS)."""

import json
import re
import urllib.request

try:
    import tomllib
except ModuleNotFoundError:  # Python 3.10
    import tomli as tomllib  # type: ignore[no-redef]


def key(version: str) -> tuple[int, ...]:
    return tuple(int(x) for x in version.split("."))


with open("pyproject.toml", "rb") as f:
    current = tomllib.load(f)["project"]["version"]
current = re.match(r"\d+\.\d+\.\d+", current).group(0)  # type: ignore[union-attr]
with urllib.request.urlopen("https://pypi.org/pypi/pysacd/json") as r:
    releases = json.load(r)["releases"]
finals = [v for v in releases if re.fullmatch(r"\d+\.\d+\.\d+", v) and key(v) <= key(current)]
print(max(finals, key=key))
