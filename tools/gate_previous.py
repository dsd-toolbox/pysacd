#!/usr/bin/env python3
"""Print the newest final pysacd release on PyPI at or below the version in pyproject.toml (the gate's PREVIOUS)."""
import json, re, tomllib, urllib.request
cur = tomllib.load(open("pyproject.toml", "rb"))["project"]["version"]
key = lambda v: tuple(int(x) for x in v.split("."))
vs = [v for v in json.load(urllib.request.urlopen("https://pypi.org/pypi/pysacd/json"))["releases"] if re.fullmatch(r"\d+\.\d+\.\d+", v)]
print(max((v for v in vs if key(v) <= key(cur.split("rc")[0].split("-")[0])), key=key))
