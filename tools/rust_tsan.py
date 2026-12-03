"""Build pysacd's two Rust libraries for ThreadSanitizer (the CI TSan job, #232).

The scarletbook and dsd2pcm libraries are Rust. Linked as released they are not instrumented, so
TSan cannot see the locks and atomics inside them and the job needed suppressions. Built here with
`-Zsanitizer=thread -Zbuild-std` (the pinned nightly in rust-tsan.lock), TSan sees them as it sees
pysacd's own C code.

  rust_tsan.py toolchain --dest DIR   install the pinned nightly (rustc, cargo, rust-std, rust-src)
                                      into DIR, each archive checked against its SHA-256; prints DIR/bin
  rust_tsan.py build --dest DIR       with that bin first on PATH: build both libraries into DIR/scarletbook
                                      and DIR/dsd2pcm, to use as SCARLETBOOK_DIR and DSD2PCM_DIR

Linux x86-64 (the job's runner) only.
"""
from __future__ import annotations

import argparse
import importlib.util
import json
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LOCK = ROOT / "rust-tsan.lock"
HERE = Path(__file__).resolve().parent


def _load(name: str, file: str):
    spec = importlib.util.spec_from_file_location(name, HERE / file)
    assert spec and spec.loader
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


d2p = _load("_pysacd_dsd2pcm_tool", "dsd2pcm.py")   # downloads, digests, safe unpacking
FetchError = d2p.FetchError


def load_lock() -> dict:
    return json.loads(LOCK.read_text(encoding="utf-8"))


def _extract(path: Path, top: str, into: Path) -> None:
    with tarfile.open(path, "r:*") as tar:
        members = []
        for m in tar.getmembers():
            bits = Path(m.name).parts
            if not bits or bits[0] != top or ".." in bits or Path(m.name).is_absolute() \
                    or not (m.isfile() or m.isdir()):
                raise FetchError(f"{path.name}: unexpected member {m.name!r}")
            members.append(m)
        if hasattr(tarfile, "data_filter"):
            tar.extractall(into, members=members, filter="data")
        else:
            tar.extractall(into, members=members)  # nosemgrep: tarfile-extractall-traversal  # members checked above


def toolchain(dest: Path) -> Path:
    n = load_lock()["nightly"]
    want = f"{n['date']} " + " ".join(f"{k}={v}" for k, v in sorted(n["components"].items()))
    stamp = dest / ".pysacd-rust-tsan"
    if stamp.is_file() and stamp.read_text(encoding="utf-8").strip() == want:
        return dest / "bin"
    if dest.exists():
        shutil.rmtree(dest)
    dest.mkdir(parents=True)
    with tempfile.TemporaryDirectory() as tmp:
        for top, digest in n["components"].items():
            path = d2p.obtain(f"{top}.tar.xz", f"https://static.rust-lang.org/dist/{n['date']}/{top}.tar.xz",
                              digest, None, Path(tmp))
            out = Path(tmp) / "x"
            _extract(path, top, out)
            for part in (out / top).iterdir():   # one directory per component, laid out like the prefix
                if part.is_dir():
                    shutil.copytree(part, dest, dirs_exist_ok=True)
            shutil.rmtree(out)
            path.unlink(missing_ok=True)
    stamp.write_text(want + "\n", encoding="utf-8")
    return dest / "bin"


def check_nightly() -> str:
    cargo = shutil.which("cargo")
    if not cargo:
        raise FetchError("no cargo on PATH (python3 tools/rust_tsan.py toolchain --dest DIR)")
    out = subprocess.run(["rustc", "-vV"], capture_output=True, text=True, check=False).stdout
    if "nightly" not in out:
        raise FetchError("the pinned nightly is not first on PATH (python3 tools/rust_tsan.py toolchain --dest DIR)")
    return cargo


def build_scarletbook(dest: Path, source: Path | None) -> None:
    lock = load_lock()
    sb = lock["scarletbook"]
    cargo = check_nightly()
    target = lock["nightly"]["host"]
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        tarball = d2p.obtain(f"scarletbook-{sb['version']}-src.tar.gz", sb["url"], sb["sha256"], source, work)
        src = work / "src"
        d2p.unpack_source(tarball, sb["top"], src)
        env = d2p.cargo_env(target, src, work, keep_index=True)
        env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join([
            "-C", "target-cpu=x86-64", "-Zsanitizer=thread",
            f"--remap-path-prefix={src}=/scarletbook", f"--remap-path-prefix={work / 'target'}=/target"])
        cmd = [cargo, "-Zbuild-std=std,panic_abort", "rustc", "--release", "--locked", "-p", "scarletbook-ffi",
               "--lib", "--target", target, "--crate-type", "staticlib", "--", "--print=native-static-libs"]
        print(f"scarletbook: building {sb['version']} for TSan: {' '.join(cmd[1:])}", file=sys.stderr)
        run = subprocess.run(cmd, cwd=src, env=env, stderr=subprocess.PIPE, text=True, check=False)  # nosemgrep: dangerous-subprocess-use-tainted-env-args  # the pinned nightly's cargo, no shell
        sys.stderr.write(run.stderr)
        if run.returncode:
            raise FetchError("building scarletbook for TSan failed (see above)")
        libs = re.findall(r"native-static-libs: (.*)", run.stderr)
        if not libs:
            raise FetchError("rustc did not print native-static-libs")
        if dest.exists():
            shutil.rmtree(dest)
        (dest / "lib").mkdir(parents=True)
        (dest / "include").mkdir()
        shutil.copyfile(work / "target" / target / "release" / "libscarletbook_ffi.a",
                        dest / "lib" / "libscarletbook_ffi.a")
        shutil.copyfile(src / "crates" / "scarletbook-ffi" / "include" / "scarletbook.h",
                        dest / "include" / "scarletbook.h")
        (dest / "native-static-libs.txt").write_text(libs[-1].strip() + "\n", encoding="utf-8")


def build(dest: Path) -> None:
    build_scarletbook(dest / "scarletbook", None)
    cmd = [sys.executable, "-I", str(HERE / "dsd2pcm.py"), "fetch", "--tsan", "--dest", str(dest / "dsd2pcm"),
           "--target", load_lock()["nightly"]["host"]]
    if subprocess.run(cmd, check=False).returncode:
        raise FetchError("building dsd2pcm for TSan failed (see above)")


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("toolchain", "build"):
        sub.add_parser(name).add_argument("--dest", type=Path, required=True)
    args = ap.parse_args(argv)
    try:
        if args.cmd == "toolchain":
            print(toolchain(args.dest).as_posix())
        else:
            build(args.dest)
    except FetchError as e:
        print(f"rust_tsan: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
