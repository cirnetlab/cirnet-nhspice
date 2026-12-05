#ifndef NHSPICE_ABI_H
#define NHSPICE_ABI_H

#include <stdint.h>

#if defined(_WIN32) && defined(NHSPICE_BUILDING_ABI)
#define NHSPICE_API __declspec(dllexport)
#elif defined(_WIN32)
#define NHSPICE_API __declspec(dllimport)
#else
#define NHSPICE_API __attribute__((visibility("default")))
#endif
#if defined(_WIN32)
#define NHSPICE_CALL __cdecl
#else
#define NHSPICE_CALL
#endif

#ifdef __cplusplus
extern "C" {
#endif

#define NHSPICE_ABI_V1 UINT32_C(0x00010000)
#define NHSPICE_MAX_DECK_BYTES UINT32_C(65536)
#define NHSPICE_MAX_SAMPLES UINT32_C(100000)

enum nhspice_status {
    NHSPICE_OK = 0,
    NHSPICE_INVALID_ARGUMENT = 1,
    NHSPICE_UNSUPPORTED = 2,
    NHSPICE_LIMIT = 3,
    NHSPICE_CANCELLED = 4,
    NHSPICE_NATIVE_ERROR = 5,
    NHSPICE_PROCESS_USED = 6
};

enum nhspice_analysis {
    NHSPICE_OPERATING_POINT = 1,
    NHSPICE_TRANSIENT = 2
};

struct nhspice_sample_v1 {
    double seconds;
    double volts;
};

/* Called synchronously on the calling thread. Return nonzero to request
 * cancellation. The callback must never reenter the engine or unwind. */
typedef int32_t (NHSPICE_CALL *nhspice_cancel_v1)(void *user);

NHSPICE_API uint32_t NHSPICE_CALL nhspice_abi_version(void);

/* Applied only by the standalone worker before its single job. */
NHSPICE_API int32_t NHSPICE_CALL nhspice_limit_worker_v1(void);

/* One admitted simulation per process. Deck is an ASCII fragment with no title
 * or directives. V1 accepts R/L/C, numeric V/I and seven-argument PULSE
 * sources. Pass an output node name rather than a SPICE expression.
 *
 * All buffers are caller-owned. Input lengths exclude any terminator. Output
 * and diagnostic pointers must not overlap. Set step and stop to zero for OP.
 * Transient values are seconds, with stop at most 10 seconds. No samples are
 * returned on failure. Diagnostic is optional and NUL-terminated if provided.
 * Use a fresh process after every admitted job, including failure. */
NHSPICE_API int32_t NHSPICE_CALL nhspice_run_v1(
    const char *deck, uint32_t deck_size, const char *node, uint32_t node_size,
    uint32_t analysis, double step, double stop,
    struct nhspice_sample_v1 *samples, uint32_t capacity, uint32_t *count,
    nhspice_cancel_v1 cancel, void *user, char *diagnostic, uint32_t diagnostic_size);

#ifdef __cplusplus
}
#endif
#endif
