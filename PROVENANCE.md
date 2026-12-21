# Provenance of the Rust code

Rules for every file under `rust/`:

- Code and documentation are ported from pysacd's own published code and docs, in this repository.
- `sacd_extract` is a black box: its behaviour is observed by running it and comparing output; its
  source is not used.
- No Philips or ISO code or text.
- Nothing is read from outside this repository. In particular the clean-room rule for DST
  ([docs/clean-room.md](docs/clean-room.md)) applies unchanged: no decoder source is read here.
- Code shared with another project (see [rust/INVENTORY.md](rust/INVENTORY.md)) is added only in its own pull request, which names the origin of each file.
