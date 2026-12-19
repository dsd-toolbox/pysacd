# Rust workspace (skeleton)

Skeleton, plus `pysacd-core::engine` (worker pool, thread cap, progress callback and writers' feed; no dependencies). Nothing here is built by the
Python package or its wheels.

| Crate | Planned content |
|---|---|
| `pysacd-core` | metadata, naming and tag code |
| `pysacd-ps3` | PS3 protocol client |
| `pysacd-cli` | command line |
| `pysacd-py` | Python bindings |

See [INVENTORY.md](INVENTORY.md) for the shared-crate and licence decision and
[../PROVENANCE.md](../PROVENANCE.md) for where code may come from.
