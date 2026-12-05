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
#define NHSPICE_MAX_CHANNELS UINT32_C(16)
#define NHSPICE_MAX_EVENT_CHANNELS UINT32_C(16)
#define NHSPICE_MAX_EVENTS UINT32_C(100000)
#define NHSPICE_MAX_MODELS UINT32_C(16)

enum nhspice_status {
    NHSPICE_OK = 0,
    NHSPICE_INVALID_ARGUMENT = 1,
    NHSPICE_UNSUPPORTED = 2,
    NHSPICE_LIMIT = 3,
    NHSPICE_CANCELLED = 4,
    NHSPICE_NATIVE_ERROR = 5,
    NHSPICE_PROCESS_USED = 6,
    NHSPICE_SINGULAR = 11,
    NHSPICE_NONCONVERGENT = 12
};

enum nhspice_analysis {
    NHSPICE_OPERATING_POINT = 1,
    NHSPICE_TRANSIENT = 2,
    NHSPICE_DC_SWEEP = 3,
    NHSPICE_AC_LINEAR = 4
};

enum nhspice_channel_kind {
    NHSPICE_NODE_VOLTAGE = 1,
    NHSPICE_BRANCH_CURRENT = 2
};

struct nhspice_channel_v1 {
    uint32_t kind;
    uint32_t name_size;
    const char *name;
};

struct nhspice_value_v1 {
    double real;
    double imag;
};

struct nhspice_sample_v1 {
    double seconds;
    double volts;
};

/* Called synchronously on the calling thread. Return nonzero to request
 * cancellation. The callback must never reenter the engine or unwind. */
typedef int32_t (NHSPICE_CALL *nhspice_cancel_v1)(void *user);

/* Called for each accepted point before the solver continues. Return nonzero
 * to cancel. A point is provisional until the function returns NHSPICE_OK. */
typedef int32_t (NHSPICE_CALL *nhspice_point_v1)(
    double axis, double real, double imag, void *user);

/* Values use the request's channel order and are valid only during this call. */
typedef int32_t (NHSPICE_CALL *nhspice_row_v1)(
    double axis, const struct nhspice_value_v1 *values, uint32_t channel_count, void *user);

struct nhspice_model_v1 {
    const char *name;
    uint32_t name_size;
    uint32_t pin_count;
    const char *source;
    uint32_t source_size;
};

struct nhspice_event_channel_v1 {
    const char *name;
    uint32_t name_size;
};

/* Channel identifies an entry in the request. Axis is seconds and state is
 * 0 (low), 1 (high), or 2 (unknown). Strength separately uses 0 (strong),
 * 1 (resistive), 2 (high impedance), or 3 (undetermined). */
typedef int32_t (NHSPICE_CALL *nhspice_event_v1)(
    double axis, uint32_t channel, uint32_t state, uint32_t strength, void *user);

struct nhspice_model_job_v1 {
    const char *deck;
    uint32_t deck_size;
    const struct nhspice_channel_v1 *channels;
    uint32_t channel_count;
    uint32_t analysis;
    const char *source;
    uint32_t source_size;
    double start, stop, step;
    uint32_t ac_points, capacity;
    const struct nhspice_model_v1 *models;
    uint32_t model_count;
    const char *digital_module;
    const struct nhspice_event_channel_v1 *events;
    uint32_t event_channels, event_capacity;
    nhspice_row_v1 row;
    nhspice_event_v1 event;
    nhspice_cancel_v1 cancel;
    void *user;
};

enum nhspice_model_feature {
    NHSPICE_MODEL_XSPICE = 1,
    NHSPICE_MODEL_CIDER = 2
};

NHSPICE_API uint32_t NHSPICE_CALL nhspice_abi_version(void);
NHSPICE_API uint32_t NHSPICE_CALL nhspice_model_features_v1(void);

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

/* Stream an operating point or transient for the same validated deck subset.
 * The axis is zero for OP and seconds for transient. The value is volts.
 * The callback runs synchronously on the calling thread and must not reenter
 * the engine or unwind. There are no caller-owned sample arrays. On failure
 * count is zero and provisional points must be discarded. The solver retains
 * only the latest output point per selected vector in this mode. */
NHSPICE_API int32_t NHSPICE_CALL nhspice_run_stream_v1(
    const char *deck, uint32_t deck_size, const char *node, uint32_t node_size,
    uint32_t analysis, double step, double stop, uint32_t capacity, uint32_t *count,
    nhspice_point_v1 point, nhspice_cancel_v1 cancel, void *user,
    char *diagnostic, uint32_t diagnostic_size);

/* Stream an ascending DC source sweep (axis in volts or amperes of an
 * independent source) or a linear AC sweep (axis in Hz, complex voltage).
 *
 * DC requires a plain source name, positive step and integral intervals
 * between start and stop. Set ac_points to zero. AC requires a NULL source,
 * zero source_size and step, and at least two points. The AC fragment may
 * give a numeric source an AC magnitude, e.g. "Vin in 0 0 AC 1".
 *
 * All callbacks and terminal status have the same semantics as stream_v1. */
NHSPICE_API int32_t NHSPICE_CALL nhspice_run_sweep_v1(
    const char *deck, uint32_t deck_size, const char *node, uint32_t node_size,
    uint32_t analysis, const char *source, uint32_t source_size,
    double start, double stop, double step, uint32_t ac_points,
    uint32_t capacity, uint32_t *count, nhspice_point_v1 point,
    nhspice_cancel_v1 cancel, void *user, char *diagnostic, uint32_t diagnostic_size);

/* Stream rows for OP, transient, DC or linear AC. Voltage uses node names.
 * Current uses native V/L branch names and SPICE's positive branch direction.
 * Name lengths exclude the terminator. Names of the same kind must be unique.
 * For OP/transient, pass zero start, NULL source and zero source_size/ac_points.
 * For DC/AC, use the same sweep parameters as nhspice_run_sweep_v1.
 * Input buffers remain caller-owned. Row callback and count semantics are the
 * same as stream_v1, with count measured in complete rows. */
NHSPICE_API int32_t NHSPICE_CALL nhspice_run_channels_v1(
    const char *deck, uint32_t deck_size, const struct nhspice_channel_v1 *channels,
    uint32_t channel_count, uint32_t analysis, const char *source, uint32_t source_size,
    double start, double stop, double step, uint32_t ac_points,
    uint32_t capacity, uint32_t *count, nhspice_row_v1 row,
    nhspice_cancel_v1 cancel, void *user, char *diagnostic, uint32_t diagnostic_size);

/* Stream a circuit built from verified subcircuit model sources. The caller
 * verifies and protects every model source and the optional absolute code model
 * path for the duration of the call. The circuit fragment supports passive and
 * source lines plus positional X placements of the supplied models.
 * Event observation requires a digital module and a transient analysis.
 * Pass NULL channels and row with zero channel_count for event-only output.
 * Capacity bounds accepted solver points even when only events are emitted.
 * Rows and events remain provisional until successful return. Both counts
 * represent complete delivery and are zero on failure. All pointers are
 * borrowed until return and callbacks run synchronously on the calling thread.
 */
NHSPICE_API int32_t NHSPICE_CALL nhspice_run_models_v1(
    const struct nhspice_model_job_v1 *job, uint32_t *row_count,
    uint32_t *event_count, char *diagnostic, uint32_t diagnostic_size);

#ifdef __cplusplus
}
#endif
#endif
