"""Check native end-to-end bounded DC and complex AC sweep streaming."""
import ctypes as c
import math
from pathlib import Path
import subprocess
import sys

cases = ("dc", "ac", "dc_grid", "ac_limit", "dc_source_reject")
if len(sys.argv) == 2:
    for name in cases:
        subprocess.run([sys.executable, __file__, sys.argv[1], name], check=True)
    sys.exit(0)

dll, case = sys.argv[1:]
lib = c.CDLL(str(Path(dll).resolve()))
run = lib.nhspice_run_sweep_v1
Emit = c.CFUNCTYPE(c.c_int32, c.c_double, c.c_double, c.c_double, c.c_void_p)
Cancel = c.CFUNCTYPE(c.c_int32, c.c_void_p)
run.restype = c.c_int32
run.argtypes = [c.c_char_p, c.c_uint32, c.c_char_p, c.c_uint32, c.c_uint32,
                c.c_char_p, c.c_uint32, c.c_double, c.c_double, c.c_double,
                c.c_uint32, c.c_uint32, c.POINTER(c.c_uint32), Emit, Cancel,
                c.c_void_p, c.POINTER(c.c_char), c.c_uint32]
points = []


@Emit
def emit(axis, real, imag, _):
    points.append((axis, complex(real, imag)))
    return 0


dc = case.startswith("dc")
deck = (b"Vin in 0 0\nR1 in out 2000\nR2 out 0 3000" if dc else
        b"Vin in 0 0 AC 1\nR1 in out 1000\nC1 out 0 1e-6")
source = (b"Vin\n.include sample.sp" if case == "dc_source_reject" else b"Vin") if dc else b""
start, stop, step = (0, 10, 0.9 if case == "dc_grid" else 2) if dc else (10, 1000, 0)
requested, capacity = (0 if dc else 10), (9 if case == "ac_limit" else 50)
count = c.c_uint32(0xFFFFFFFF)
diag = c.create_string_buffer(1024)
status = run(deck, len(deck), b"out", 3, 3 if dc else 4,
             source or None, len(source), start, stop, step, requested, capacity,
             c.byref(count), emit, Cancel(), None, diag, len(diag))
if case == "dc":
    assert status == 0 and count.value == len(points) == 6, (status, count.value, diag.value)
    for i, (axis, value) in enumerate(points):
        assert axis == i * 2 and abs(value - 0.6 * axis) < 1e-12, (axis, value)
elif case == "ac":
    assert status == 0 and count.value == len(points) == 10, (status, count.value, diag.value)
    for i, (axis, value) in enumerate(points):
        expected_axis = 10.0 + i * 110.0
        assert abs(axis - expected_axis) < 1e-9, (axis, expected_axis)
        assert abs(value - 1/(1 + 2j * math.pi * axis * 1e-3)) < 1e-12, (axis, value)
else:
    expected = {"dc_grid": 1, "ac_limit": 3, "dc_source_reject": 2}[case]
    assert status == expected and count.value == 0 and not points, (status, count.value, diag.value)
print(f"PASS {case}: status={status} count={count.value}")