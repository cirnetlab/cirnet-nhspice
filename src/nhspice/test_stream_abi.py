"""Exercise provisional point streaming on a fresh native engine per job."""
import ctypes as c
import math
from pathlib import Path
import subprocess
import sys

cases = ("op", "transient", "reject", "limit", "cancel", "callback_stop", "native_error")
if len(sys.argv) == 2:
    for case in cases:
        subprocess.run([sys.executable, __file__, sys.argv[1], case], check=True)
    sys.exit(0)

dll, case = sys.argv[1:]
lib = c.CDLL(str(Path(dll).resolve()))
lib.nhspice_abi_version.restype = c.c_uint32
assert lib.nhspice_abi_version() == 0x00010000
Emit = c.CFUNCTYPE(c.c_int32, c.c_double, c.c_double, c.c_double, c.c_void_p)
Cancel = c.CFUNCTYPE(c.c_int32, c.c_void_p)
run = lib.nhspice_run_stream_v1
run.restype = c.c_int32
run.argtypes = [c.c_char_p, c.c_uint32, c.c_char_p, c.c_uint32, c.c_uint32,
                c.c_double, c.c_double, c.c_uint32, c.POINTER(c.c_uint32),
                Emit, Cancel, c.c_void_p, c.POINTER(c.c_char), c.c_uint32]
deck = b"Vin in 0 10\nR1 in out 2000\nR2 out 0 3000"
if case == "reject":
    deck += b"\n.include foreign.lib"
elif case == "native_error":
    deck = b"V1 in 0 1\nV2 in 0 2\nR1 in out 1000\nR2 out 0 1000"
elif case in {"transient", "limit", "cancel", "callback_stop"}:
    deck = b"Vin in 0 PULSE(0 1 0 1e-9 1e-9 0.01 0.02)\nR1 in out 1000\nC1 out 0 1e-6"
points = []
observed_during_cancel = []
finished = False


@Emit
def emit(axis, real, imag, _):
    points.append((axis, real, imag, finished))
    return case == "callback_stop" and len(points) == 10


@Cancel
def cancel(_):
    observed_during_cancel.append(len(points))
    return case == "cancel" and len(points) >= 10


kind = 1 if case in {"op", "reject", "native_error"} else 2
count = c.c_uint32(0xFFFFFFFF)
diag = c.create_string_buffer(1024)
status = run(deck, len(deck), b"out", 3, kind, 0 if kind == 1 else 2e-6,
             0 if kind == 1 else 0.003, 10 if case == "limit" else 2000,
             c.byref(count), emit, cancel, None, diag, len(diag))
finished = True
if case == "op":
    assert status == 0 and count.value == 1, (status, count.value, diag.value)
    assert points == [(0.0, 6.0, 0.0, False)], points
elif case == "transient":
    assert status == 0 and count.value == len(points) > 1000, (status, count.value, diag.value)
    assert all(a[0] < b[0] and not a[3] for a, b in zip(points, points[1:])), points[-10:]
    assert 100 in observed_during_cancel and abs(points[-1][0] - 0.003) < 1e-12
    assert abs(points[-1][1] - (1 - math.exp(-3))) < 5e-6
elif case == "native_error":
    assert status in {11, 12} and count.value == 0 and not points, (status, count.value, diag.value)
else:
    expect = {"reject": 2, "limit": 3, "cancel": 4, "callback_stop": 4}[case]
    assert status == expect and count.value == 0, (case, status, count.value, diag.value)
    assert len(points) == (0 if case == "reject" else 10), points
print(f"PASS {case}: status={status} count={count.value} callbacks={len(points)}")