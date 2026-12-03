"""The environment for a test's child build (make, cc): without the sanitizer runtime.

The ASan and TSan CI jobs preload the runtime into the Python that runs the tests (Python itself
isn't instrumented). Inherited by `make`, that LD_PRELOAD makes it segfault, and the sanitizer
options only matter to the runtime. A build never needs either; CFLAGS and PYSACD_FUZZ_CFLAGS stay.
"""

import os
import shutil
from pathlib import Path

SANITIZER_VARS = ("LD_PRELOAD", "ASAN_OPTIONS", "UBSAN_OPTIONS", "TSAN_OPTIONS", "LSAN_OPTIONS", "MSAN_OPTIONS")


def build_env(environ=None) -> dict[str, str]:
    return {k: v for k, v in (os.environ if environ is None else environ).items() if k not in SANITIZER_VARS}


def compiler_env(cc, environ=None) -> dict[str, str]:
    """build_env with the compiler's own directory first on PATH.

    On Windows the compiler's programs (cc1, as) load the first libwinpthread DLL on PATH. With MSYS2's
    cc found on the PowerShell PATH behind the pinned Rust's older copy, they fail without a message.
    """
    env = build_env(environ)
    resolved = shutil.which(cc, path=env.get("PATH"))
    if resolved:
        env["PATH"] = os.pathsep.join([str(Path(resolved).parent), env.get("PATH", "")])
    return env
