# Agent notes: pysacd

The instructions for coding agents are in [CLAUDE.md](CLAUDE.md); read it and
[README.md](README.md) first. This file only points there, so the two cannot disagree.

- **Before every push run `make check`** (ruff, mypy, engine build with warnings as errors,
  CET mark check, the unit tests). `make lint` runs only ruff and mypy and needs no build.
- CI is `.github/workflows/ci.yml`; releases follow `.github/workflows/workflow.yml` and
  docs/development.md, "Packaging and releases". The release test plan is docs/release-test-plan.md.
- Open a pull request against `master`; the process is CLAUDE.md, "Workflow", and CONTRIBUTING.md.
- Public text follows CONTRIBUTING.md, "Rules that keep the project clean".
- Clean room for DST: docs/clean-room.md and CLAUDE.md, "Standing constraints".
