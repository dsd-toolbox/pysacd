# pysacd metadata code and the shared-crate decision

Status: pysacd side measured by reading this repository; sacdfs side **not yet compared**.

## pysacd side (this repository)

| Part | Where | Lines | Must follow sacd_extract byte for byte? |
|---|---|---|---|
| MusicBrainz and Cover Art client | `src/pysacd/musicbrainz.py` | 635 | no |
| Name sanitising, terminal text | `src/pysacd/safetext.py` | 185 | no (but file-name output is tested) |
| Tags (ID3, FLAC), WAV output | `src/pysacd/tagging.py`, `src/pysacd/convert.py` | 265 + | no |
| `sacd_extract`-compatible naming and layout | `src/pysacd/sbcompat.py`, `src/pysacd/sbwriter.py` | 360 + | **yes** |

## Decision (assumption, easy to undo)

- Metadata code (MusicBrainz client, name sanitising, tags, WAV): one shared crate with the licence
  `MIT OR Apache-2.0`. The copyright holder of both projects is the same, so neither pysacd
  (GPL-2.0-or-later) nor sacdfs (GPL-3.0-or-later) changes licence; each consumes the crate under its own.
- The `sacd_extract`-compatible naming and layout code stays in `pysacd-core` under GPL-2.0-or-later,
  because it must follow `sacd_extract` byte for byte and is tested against it.
- The shared crate is **not created in this change**; the skeleton has no such crate. Undo: drop this section.

## Open: measurement against sacdfs

The comparison for identical inputs (MusicBrainz responses, names, WAV headers, tags) needs sacdfs
code and tests. The rule in [PROVENANCE.md](../PROVENANCE.md) forbids reading it from this repository's
work, so it is run from the sacdfs side as a black-box harness: both programs get the same fixed
inputs and their outputs are compared. Until then the decision above is provisional.
