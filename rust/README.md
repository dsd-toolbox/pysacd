# Rust workspace (skeleton)

Skeleton, plus `pysacd-core::engine` (worker pool, thread cap, progress callback and writers' feed; no dependencies). Nothing here is built by the
Python package or its wheels.

| Crate | Planned content |
|---|---|
| `pysacd-core` | metadata, naming and tag code (`musicbrainz`: release validation, matching, ISRC submission plan and body, URL rules, throttle, ported from `src/pysacd/musicbrainz.py` and `isrcsubmit.py`; `json`: its dependency-free reader; the HTTP transport and OAuth token file are not ported yet); `pcm`: DSD to 24-bit PCM through the `dsd2pcm` crate (P4); `tags`: Vorbis comments, FLAC PICTURE blocks and ID3v2.3/2.4 tags written and read without mutagen (P4); `flac`: the pure-Rust `flacenc` encoder behind the writers' `PcmEncoder` trait (P4; gate: decoded samples, tags and STREAMINFO MD5 equal, file bytes may differ from libFLAC's); `writers`: DSF (through a layout trait), DSDIFF, WAV and FLAC (through an encoder trait) output writers, ported from `csrc/sacdconv.c` (P1c); `scarletbook` (cargo feature `scarletbook`, P1d-1): the `reader::FrameSource` over the pinned scarletbook C library's shared build (a file, or a `SectorSource` with salvage), ported from the engine's "reader: scarletbook" section; build with `SCARLETBOOK_DIR` set to the directory `tools/scarletbook.py fetch` fills, test with `PYSACD_RUST_FIXTURES` set to the directory `tools/rust_fixtures.py` writes |
| `pysacd-ps3` | PS3 protocol client |
| `pysacd-cli` | command line |
| `pysacd-py` | Python bindings |

See [INVENTORY.md](INVENTORY.md) for the shared-crate and licence decision and
[../PROVENANCE.md](../PROVENANCE.md) for where code may come from.
