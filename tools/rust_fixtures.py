#!/usr/bin/env python3
"""Write the generated disc image the Rust scarletbook source tests read.

    python3 -I tools/rust_fixtures.py DIR

Writes DIR/base.iso: tests/sacdgen.py's base disc (a stereo DST area of 12 frames in three
tracks, whose frames are stored uncompressed, and a 6-channel DSD area of 6 frames). The
frame bytes are the ones `rust/pysacd-core/tests/scarletbook_source.rs` computes.
"""

from __future__ import annotations

import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    sys.path.insert(0, str(ROOT / "tests"))
    import sacdgen

    dest = Path(argv[1])
    dest.mkdir(parents=True, exist_ok=True)
    sacdgen.build_iso(dest / "base.iso", sacdgen.base_areas(), title="pysacd rust fixture")
    print(dest / "base.iso")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
