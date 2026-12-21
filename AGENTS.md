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

## Quality gates
Every change runs the CI workflows in `.github/workflows`. The release test plan is docs/release-test-plan.md.

## Public text
No host names, private addresses, local paths or personal details (CONTRIBUTING.md, "Rules that keep the project clean"). A public comment from an agent ends with `🤖 AI agent (Claude Code) · pysacd maintenance`.

## Clean room
The repository states a clean-room rule for DST (docs/clean-room.md). Do not read or reproduce code from other DST decoders. If a change might touch that boundary, stop and ask the maintainers in the issue.
