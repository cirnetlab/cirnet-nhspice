from ctypes import *
from pathlib import Path
import subprocess
import sys

if len(sys.argv) == 2:
    for case in ("version", "divider", "reject", "limited", "cancel", "transient"):
        subprocess.run([sys.executable, __file__, sys.argv[1], case], check=True)
    sys.exit(0)

dll, case = sys.argv[1:]
library = CDLL(str(Path(dll).resolve()))
library.nhspice_abi_version.restype = c_uint32
assert library.nhspice_abi_version() == 0x00010000
if case == "version":
    sys.exit(0)

class Sample(Structure):
    _fields_ = [("seconds", c_double), ("volts", c_double)]

Cancel = CFUNCTYPE(c_int, c_void_p)
run = library.nhspice_run_v1
run.argtypes = [c_char_p, c_uint32, c_char_p, c_uint32, c_uint32, c_double, c_double,
                POINTER(Sample), c_uint32, POINTER(c_uint32), Cancel, c_void_p,
                POINTER(c_char), c_uint32]
run.restype = c_int
deck = b"Vin in 0 10\nR1 in out 2000\nR2 out 0 3000"
if case == "reject":
    deck += b"\n.include foreign.lib"
if case == "transient":
    deck = b"Vin in 0 PULSE(0 1 0 1e-9 1e-9 0.01 0.02)\nR1 in out 1000\nC1 out 0 1e-6"
if case == "limited":
    deck = deck.replace(b"10", b"1")
cap = 4 if case == "limited" else 2000
samples = (Sample * cap)()
count = c_uint32(0xFFFFFFFF)
diag = create_string_buffer(1024)
callback_count = c_uint32(0)

@Cancel
def cancel(_):
    callback_count.value += 1
    return case == "cancel" and callback_count.value > 2

kind = 1 if case in ("divider", "reject") else 2
result = run(deck, len(deck), b"out", 3, kind,
             0 if kind == 1 else 2e-6, 0 if kind == 1 else 0.003,
             samples, cap, byref(count), cancel, None, diag, len(diag))
expected = {"divider": 0, "reject": 2, "limited": 3, "cancel": 4, "transient": 0}[case]
assert result == expected, (case, result, diag.value)
if case == "divider":
    assert count.value == 1 and abs(samples[0].volts - 6.0) < 1e-12
    assert run(deck, len(deck), b"out", 3, kind, 0, 0, samples, cap, byref(count),
               cancel, None, diag, len(diag)) == 6
elif case == "transient":
    import math
    assert count.value > 1000
    assert all(a.seconds < b.seconds for a, b in zip(samples[:count.value], samples[1:count.value]))
    assert abs(samples[count.value-1].volts - (1-math.exp(-3))) < 5e-6
else:
    assert count.value == 0
print(f"PASS {case}: status={result} count={count.value}")
