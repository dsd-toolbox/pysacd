# Rust workspace (skeleton)

Skeleton, plus `pysacd-core::engine` (worker pool, thread cap, progress callback and writers' feed; no dependencies). Nothing here is built by the
Python package or its wheels.

| Crate | Planned content |
|---|---|
| `pysacd-core` | metadata, naming and tag code (`musicbrainz`: release validation, matching, ISRC submission plan and body, URL rules, throttle, ported from `src/pysacd/musicbrainz.py` and `isrcsubmit.py`; `json`: its dependency-free reader; the HTTP transport and OAuth token file are not ported yet); `writers`: DSF (through a layout trait), DSDIFF, WAV and FLAC (through an encoder trait) output writers, ported from `csrc/sacdconv.c` (P1c) |
| `pysacd-ps3` | PS3 protocol client |
| `pysacd-cli` | command line |
| `pysacd-py` | Python bindings |

See [INVENTORY.md](INVENTORY.md) for the shared-crate and licence decision and
[../PROVENANCE.md](../PROVENANCE.md) for where code may come from.
