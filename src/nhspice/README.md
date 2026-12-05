# NHSPICE standalone worker

The versioned interface is declared in [nhspice.h](nhspice.h). The current
standalone interface runs an operating point or a transient and returns the
selected node voltage in volts with timestamps in seconds. It accepts a bounded
ASCII fragment using R, L, C, numeric V and I, and uppercase seven-argument
PULSE sources. Write numeric values in decimal or scientific notation.
The adapter adds the title and analysis directives and calls the imported
ngspice Shared API. The standalone job disables both upstream init scripts.

Run Cargo from the repository root with `NHSPICE_NATIVE_LIB_DIR` set to the
absolute directory containing the native library and its import library on
Windows. Build the native engine first with CMake's `NGSPICE_BUILD_SHARED=ON`
on Windows or Autotools' `--with-ngshared` on Linux. Use
`cargo build --workspace --offline --locked`. Place the trusted engine and its
loader name beside `nhspice-worker`. The Windows loader uses `ngspice.dll`.
On Linux copy the build's `libngspice.so` using its SONAME as the filename.

Example netlist fragment

```text
V1 in 0 10
R1 in out 2000
R2 out 0 3000
```

Run `nhspice divider.cir out op` for CSV output. The `nhspice` crate exposes the
same typed session and launches a fresh matching worker for each job. The pipe
format is private to the standalone client and worker. Hardware CNP1/CNP2
compatibility and XSPICE/CIDER access through this ABI are pending. Use a
separate system policy for file and network confinement of the worker.
