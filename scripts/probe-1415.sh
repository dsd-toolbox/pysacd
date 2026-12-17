set -e
make PORTABLE=1 >/dev/null 2>&1
python3 - <<'PY'
import sys, subprocess, tempfile, resource, pathlib
sys.path.insert(0, "tests")
import heapflat_release as h
tmp = pathlib.Path(tempfile.mkdtemp())
discs = h.make_discs(tmp)
shim = tmp/"c.so"
subprocess.run(["cc","-O1","-shared","-fPIC","-o",str(shim),str(h.SHIM_C),"-lpthread","-ldl"],check=True)
py = h.python_with_mutagen()
for sc in ("ok","dstbad"):
    for n in (200, 1000):
        r = h.run_child(py, shim, sc, discs[sc], tmp/f"o-{sc}", n, {"HEAPFLAT_EVERY":"100","HEAPFLAT_WARMUP":"3"})
        lv = next(x for x in r.stdout.splitlines() if x.startswith("LEVELS"))
        print(sc, n, "rc", r.returncode, "stderr bytes", len(r.stderr), "stdout", len(r.stdout), lv[:150])
        print("child maxrss MB", resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss/1024)
print(r.stderr[:1500])
PY
