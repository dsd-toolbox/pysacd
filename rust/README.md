# Rust workspace (skeleton)

Skeleton only: four empty crates, no code and no dependencies yet. Nothing here is built by the
Python package or its wheels.

| Crate | Planned content |
|---|---|
| `pysacd-core` | metadata, naming and tag code; `writers`: DSF (through a layout trait), DSDIFF, WAV and FLAC (through an encoder trait) output writers, ported from `csrc/sacdconv.c` (P1c) |
| `pysacd-ps3` | PS3 protocol client |
| `pysacd-cli` | command line |
| `pysacd-py` | Python bindings |

See [INVENTORY.md](INVENTORY.md) for the shared-crate and licence decision and
[../PROVENANCE.md](../PROVENANCE.md) for where code may come from.
