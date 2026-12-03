# Agent notes: pysacd

Facts taken from this repository's own CONTRIBUTING.md and docs/development.md; read them first.

**Before every push run `make check`** (ruff, mypy, engine build with warnings as errors, CET
mark check, the unit tests; one line per step, full output of a failing one). `make lint` runs
only ruff and mypy and needs no build.

CI also runs the heavier checks: the tests under ASan, UBSan and TSan, the engine leak check
(LSan, valgrind), the comparison with `sacd_extract`, the skip list check, CodeQL, semgrep,
zizmor, fuzzing, the portability and docs workflows.

## Build and test
```
ruff check .
mypy src
make && make test-tools
PYTHONPATH=src pytest -q tests
```
The docs change in the same pull request as the code (README, `docs/`, usage text).

## Quality gates and where they run
Per change: `.forgejo/workflows/ci.yml` on the lab runners. Before a release: `.forgejo/workflows/candidate-gate.yml` on a `v*-rc*` tag (the tag job makes it); `candidate-gate / verdict` must be green for the exact tagged commit. The plan is docs/release-test-plan.md.

## Public text
No host names, private addresses, local paths or personal details (CONTRIBUTING.md, "Rules that keep the project clean"). A public comment from an agent ends with `🤖 AI agent (Claude Code) · pysacd maintenance`.

## Clean room
The repository states a clean-room rule for DST (docs/clean-room.md; the decoder is scarletbook-rs's). Anything that touches that boundary is not reasoned about here: label the issue `needs: owner`.

## Where the truth lives (pipeline, 1 Dec 2026)
- Internal main of this repository is public main plus the merged, not yet released work. GitHub receives it by the mirror; nothing is merged on GitHub. Issues are worked on the internal twin here, never on GitHub.
- The old `-dev` and `-work` repositories of this product are reference only. Do not push to them.
- Never delete history (branch, tag, commit): decide, then move the branch under `archive/`.
- The first job of a Developer here is the issue "Reconcile the local repositories with the public one" (it carries `RECONCILE-SURVEY.md`).
