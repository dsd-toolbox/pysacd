#!/usr/bin/env python3
"""Record the golden transcripts that the Rust client (rust/pysacd-remote) must reproduce.

Each case runs the Python client of src/pysacd/remote.py against the Python simulator, through a
recording proxy, and writes the bytes of every connection (client to server `C`, server to client
`S`) to rust/pysacd-remote/tests/golden/<case>.txt, with the list of operations that made them.
The Rust test replays the server side and requires the Rust client to send identical requests.
The codec vectors go to codec.txt.

    PYTHONPATH=src python3 -I tools/remote_golden.py [--check]

`--check` rewrites nothing and fails when the files on disk differ from what the Python client
sends now (tests/test_remote_golden.py runs it). The simulator is given a stand-in for the
scarletbook TOC reader (a fixed disc with one audio area at LSN 600..1000), so no engine is needed.
"""

from __future__ import annotations

import os
import socket
import sys
import tempfile
import threading
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "src"))
sys.path.insert(0, str(ROOT / "tests"))

from pysacd import remote  # noqa: E402
from pysacd.remote import (  # noqa: E402
    MAX_DISC_SECTORS,
    REQ_READ,
    RESP_READ,
    PS3Client,
    PS3Simulator,
    RemoteDisc,
    RemoteError,
    _Reader,
    _varint,
    decode_message,
    encode_message,
    fetch,
)

OUT = ROOT / "rust" / "pysacd-remote" / "tests" / "golden"
S = 2048
TOTAL = 2600
AREA = (600, 1000)


def image() -> bytes:
    img = bytearray(TOTAL * S)
    for lsn in range(TOTAL):               # distinct content per sector
        img[lsn * S:lsn * S + 4] = lsn.to_bytes(4, "big")
        img[lsn * S + 4:lsn * S + 8] = (lsn * 2654435761 & 0xFFFFFFFF).to_bytes(4, "big")
    return bytes(img)


class _Area:
    track_start, track_end = AREA


class _Disc:
    areas = [_Area()]


class FakeImage:
    """Stands in for SACDImage: the simulator needs only the size, the sectors and the areas."""

    def __init__(self, path):
        with open(path, "rb") as f:
            self.data = f.read()
        self.total_sectors = len(self.data) // S

    def read_toc(self):
        return _Disc()

    def read_sectors(self, lsn, count):
        return self.data[lsn * S:(lsn + count) * S]

    def close(self):
        pass


class Proxy:
    """A TCP proxy that notes the bytes of each connection, in order, by direction."""

    def __init__(self, upstream):
        self.upstream = upstream
        self.conns: list[list[list]] = []
        self.srv = socket.create_server(("127.0.0.1", 0))
        self.address = self.srv.getsockname()
        self.lock = threading.Lock()
        threading.Thread(target=self._accept, daemon=True).start()

    def _accept(self):
        while True:
            try:
                c, _ = self.srv.accept()
            except OSError:
                return
            up = socket.create_connection(self.upstream)
            log: list[list] = []
            with self.lock:
                self.conns.append(log)
            for a, b, d in ((c, up, "C"), (up, c, "S")):
                threading.Thread(target=self._pump, args=(a, b, d, log), daemon=True).start()

    def _pump(self, src, dst, d, log):
        try:
            while chunk := src.recv(65536):
                with self.lock:
                    if log and log[-1][0] == d:
                        log[-1][1] += chunk
                    else:
                        log.append([d, bytearray(chunk)])
                dst.sendall(chunk)
        except OSError:
            pass
        finally:
            for s in (src, dst):
                try:
                    s.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass

    def close(self):
        self.srv.close()


CASES = [
    # name, simulator options, operations ("!err" = that operation must fail)
    ("open_size_close", {}, ["open", "size", "close"]),
    ("area_cuts", {}, ["open", "raw_read 596 100", "raw_read 600 3", "raw_read 998 100",
                       "read 596 10", "close"]),
    ("no_disc", {"no_disc": True}, ["open !err"]),
    ("read_fails", {"fail_lsn": 655}, ["open", "read 650 10 !err", "close"]),
    ("over_returning_server", {"over_return": 1}, ["open", "read 0 2 !err", "close"]),
    ("disc_size_cap", {"disc_size": MAX_DISC_SECTORS + 1}, ["open", "size !err", "close"]),
    ("disc_size_zero", {"disc_size": 0}, ["open", "size !err", "close"]),
    ("remote_disc", {}, ["disc", "close"]),
    ("fetch_range", {}, ["fetch 595 615 8"]),
    ("fetch_resumes_after_drop", {"drop_after": 3}, ["fetch 598 610 6"]),
    ("fetch_clamps_ranges", {}, ["fetch 2590 2700 4"]),
]


def run_case(iso, sim_kw, ops):
    remote.SACDImage = FakeImage
    with PS3Simulator(iso, "127.0.0.1", 0, **sim_kw) as sim:
        proxy = Proxy(sim.address)
        host, port = proxy.address
        client = disc = None
        try:
            for op in ops:
                must_fail = op.endswith(" !err")
                parts = op.removesuffix(" !err").split()
                name, args = parts[0], [int(x) for x in parts[1:]]
                try:
                    if name == "fetch":
                        with tempfile.TemporaryDirectory() as d:
                            fetch(host, port, os.path.join(d, "o.iso"), [(args[0], args[1])], chunk=args[2],
                                  backoff=0.0, retries=3)
                    elif name == "disc":
                        disc = RemoteDisc(host, port)
                        client = disc.client
                    else:
                        client = client or PS3Client(host, port)
                        if name == "open":
                            client.open()
                        elif name == "size":
                            client.size()
                        elif name == "read":
                            client.read(*args)
                        elif name == "raw_read":
                            client._call(REQ_READ, args[0], args[1], want=RESP_READ)
                        elif name == "close":
                            client.close()
                        else:
                            raise SystemExit(f"unknown op {op}")
                except RemoteError:
                    if not must_fail:
                        raise
                else:
                    if must_fail:
                        raise SystemExit(f"{op} should have failed")
        finally:
            if client is not None and client.sock.fileno() != -1:
                client.sock.close()
            import time
            time.sleep(0.3)            # let the pumps see the last bytes
            proxy.close()
    conns = []
    for log in proxy.conns:
        steps = [(d, bytes(b)) for d, b in log]
        while steps and steps[-1][0] == "C":      # a request that got no reply: racy, not recorded
            steps.pop()
        conns.append(steps)
    return conns


def render(name, ops, conns) -> str:
    lines = [f"# {name}: transcript of pysacd.remote against the Python simulator (tools/remote_golden.py)"]
    lines += [f"op {op}" for op in ops]
    for steps in conns:
        lines.append("conn")
        lines += [f"{d} {b.hex()}" for d, b in steps]
    return "\n".join(lines) + "\n"


def decode_bytes(raw: bytes):
    a, b = socket.socketpair()
    a.sendall(raw)
    a.close()
    try:
        return decode_message(_Reader(b))
    finally:
        b.close()


def codec_vectors() -> str:
    lines = ["# codec vectors from pysacd.remote (tools/remote_golden.py)",
             "# enc HEX FIELDS: FIELDS are i:NUM:INT or b:NUM:HEX joined by commas"]
    for fields in ([(1, 3), (2, -1), (3, b"abc")], [(1, 1), (2, 0), (3, 0)], [(1, 3), (2, 1 << 40), (3, 512)],
                   [(1, 4), (2, 4_173_824)], [(1, 3), (2, 2), (3, b"\x00" * 300)], []):
        spec = ",".join(f"b:{n}:{v.hex()}" if isinstance(v, bytes) else f"i:{n}:{v}" for n, v in fields)
        lines.append(f"enc {encode_message(fields).hex()} {spec or '-'}")
    lines.append("# dec_ok HEX NUM=iINT or NUM=bHEX ...")
    for raw in (encode_message([(1, 3), (2, -1), (3, b"abc")]), encode_message([(1, 4), (2, 4_173_824)]),
                b"\x09" + bytes(range(8)) + b"\x00", b"\x0d" + bytes(range(4)) + b"\x00", b"\x00"):
        out = []
        for k, v in sorted(decode_bytes(raw).items()):
            out.append(f"{k}=b{v.hex()}" if isinstance(v, bytes) else f"{k}=i{v}")
        lines.append(f"dec_ok {raw.hex()} {' '.join(out) or '-'}")
    lines.append("# dec_err HEX: the decoder must refuse these")
    bad = [_varint(3 << 3 | 2) + _varint(remote.MAX_FIELD + 1),                 # huge bytes field
           encode_message([(1, 1)] * 40)[:-1] + b"\0",                            # too many fields
           bytes([0x08]) + b"\xff" * 9 + b"\x7f",                                 # varint above 64 bits
           bytes([0x08]) + b"\x80" * 10 + b"\x01",                                # varint too long
           bytes([1 << 3 | 3, 0]),                                                # wire type 3
           bytes([1 << 3 | 7, 0]),                                                # wire type 7
           bytes([0x08, 0x01])]                                                   # no terminator: the stream ends
    for raw in bad:
        try:
            decode_bytes(raw)
        except (RemoteError, EOFError):
            lines.append(f"dec_err {raw.hex()}")
        else:
            raise SystemExit(f"{raw.hex()} should have been refused")
    return "\n".join(lines) + "\n"


def main() -> int:
    check = "--check" in sys.argv[1:]
    files = {"codec.txt": codec_vectors()}
    with tempfile.TemporaryDirectory() as d:
        iso = os.path.join(d, "disc.iso")
        Path(iso).write_bytes(image())
        for name, kw, ops in CASES:
            files[f"{name}.txt"] = render(name, ops, run_case(iso, kw, ops))
    bad = 0
    for fname, text in files.items():
        p = OUT / fname
        if check:
            if not p.exists() or p.read_text() != text:
                print(f"golden transcript differs: {fname}", file=sys.stderr)
                bad += 1
        else:
            OUT.mkdir(parents=True, exist_ok=True)
            p.write_text(text)
    if check:
        extra = sorted(set(os.listdir(OUT)) - set(files)) if OUT.is_dir() else []
        for fname in extra:
            print(f"golden file without a case: {fname}", file=sys.stderr)
        return 1 if bad or extra else 0
    print(f"wrote {len(files)} files to {OUT.relative_to(ROOT)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
