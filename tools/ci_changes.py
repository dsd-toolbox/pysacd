#!/usr/bin/env python3
"""Classify changed files as docs-only or code-affecting (fail-closed).

    python3 -I tools/ci_changes.py --base SHA [--head SHA]
    python3 -I tools/ci_changes.py --files path1 path2 ...

Prints ``code=false`` only when the changed-file list is non-empty and every
path matches the strict documentation-only allowlist. On any error, missing
base commit, zero SHA, empty diff, or unrecognised path, it prints
``code=true`` so code jobs still run.
"""

from __future__ import annotations

import argparse
import subprocess
import sys
from pathlib import PurePosixPath

ZERO_SHA = "0" * 40
DOC_EXACT = frozenset({"CITATION.cff", "COPYING"})


def is_doc_path(path: str) -> bool:
    """Return True only for paths that cannot affect code, builds, tests or CI."""
    norm = path.strip().replace("\\", "/")
    if not norm or norm.startswith("/") or ".." in PurePosixPath(norm).parts:
        return False
    p = PurePosixPath(norm)
    if norm in DOC_EXACT:
        return True
    if p.parts[0] == "licenses":
        return True
    if p.suffix.lower() == ".md" and (len(p.parts) == 1 or p.parts[0] == "docs"):
        return True
    return p.parts[0] == "docs" and p.parts[1:2] == ("assets",)


def requires_code_ci(paths: list[str]) -> bool:
    """Fail-closed: True unless paths is non-empty and every path is doc-only."""
    if not paths:
        return True
    return any(not is_doc_path(p) for p in paths)


REGULAR_MODES = frozenset({"000000", "100644", "100755"})


def parse_raw(output: str) -> list[str] | None:
    """Parse ``git diff --raw -z --no-renames`` output into paths.

    Returns None (fail closed) on malformed output or any non-regular file
    mode, such as a symlink (120000) or submodule (160000), on either side.
    """
    fields = output.split("\0")
    if fields and fields[-1] == "":
        fields.pop()
    if len(fields) % 2:
        return None
    paths: list[str] = []
    for meta, path in zip(fields[0::2], fields[1::2], strict=False):
        parts = meta.lstrip(":").split()
        if len(parts) < 5 or not path:
            return None
        if parts[0] not in REGULAR_MODES or parts[1] not in REGULAR_MODES:
            return None
        paths.append(path)
    return paths


def git_changed_files(base: str, head: str) -> list[str] | None:
    """Return changed file paths between base and head, or None on any failure."""
    if not base or base == ZERO_SHA or not head or head == ZERO_SHA:
        return None
    proc = subprocess.run(
        ["git", "diff", "--raw", "-z", "--no-renames", f"{base}...{head}"],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        return None
    return parse_raw(proc.stdout)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--base", default="", help="Base commit SHA")
    ap.add_argument("--head", default="HEAD", help="Head commit SHA")
    ap.add_argument("--files", nargs="*", help="Classify explicit paths instead of running git diff")
    args = ap.parse_args(argv)

    if args.files is not None:
        paths: list[str] | None = args.files
    else:
        paths = git_changed_files(args.base, args.head)

    need_code = True if paths is None else requires_code_ci(paths)
    print(f"code={'true' if need_code else 'false'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
