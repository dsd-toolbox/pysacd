# AGENTS.md: pysacd

Project facts for agents. [CLAUDE.md](CLAUDE.md) has the standing constraints; read it too.

**Before every push run `make check`** (ruff, mypy, engine build with warnings as errors, CET
mark check, the unit tests; one line per step, full output of a failing one). `make lint` runs
only ruff and mypy and needs no build.

CI also runs the heavier checks: the tests under ASan, UBSan and TSan, the engine leak check
(LSan, valgrind), the comparison with `sacd_extract`, the skip list check, CodeQL, semgrep,
zizmor, fuzzing, the portability and docs workflows.
