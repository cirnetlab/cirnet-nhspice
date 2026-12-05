#define NHSPICE_BUILDING_ABI
#include "nhspice.h"

#include <math.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#if defined(_WIN32)
#include <windows.h>
static volatile LONG claimed;
static bool claim_process(void)
{
    return InterlockedCompareExchange(&claimed, 1, 0) == 0;
}
#else
#include <stdatomic.h>
#if defined(__linux__)
#include <sys/prctl.h>
#include <sys/resource.h>
#endif
static atomic_flag claimed = ATOMIC_FLAG_INIT;
static bool claim_process(void)
{
    return !atomic_flag_test_and_set(&claimed);
}
#endif

#include "ngspice/config.h"
#include "ngspice/sharedspice.h"

#define MAX_LINES 2048
#define MAX_NODE 63
#define MAX_LINE 512

/* The shared engine consumes this stop flag on the same thread when it checks
 * an accepted transient point. The adapter never issues a background command. */
extern bool ft_intrpt;

struct run_state {
    uint32_t capacity;
    uint32_t seen;
    int32_t status;
    nhspice_cancel_v1 cancel;
    void *user;
    char *diagnostic;
    uint32_t diagnostic_size;
};

static bool is_name(const char *text)
{
    return *text &&
        strspn(text, "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_") ==
        strlen(text);
}

static bool number(const char *text)
{
    char *end;
    double value;
    if (!*text || strspn(text, "0123456789.eE+-") != strlen(text))
        return false;
    value = strtod(text, &end);
    return !*end && end != text && isfinite(value) && fabs(value) <= 1e15;
}

static char *token(char **cursor)
{
    char *start = *cursor + strspn(*cursor, " \t");
    *cursor = start + strcspn(start, " \t");
    if (**cursor)
        *(*cursor)++ = '\0';
    return start;
}

static bool pulse(char *value)
{
    char *cursor;
    unsigned i;
    size_t size = strlen(value);
    if (size < 8 || memcmp(value, "PULSE(", 6) || value[size - 1] != ')')
        return false;
    value[size - 1] = '\0';
    cursor = value + 6;
    for (i = 0; i < 7; ++i)
        if (!number(token(&cursor)))
            return false;
    return !*token(&cursor);
}

static bool allowed_line(char *line)
{
    char probe[MAX_LINE + 1];
    char *cursor = probe;
    char *element;
    char *value;
    char *end;
    bool source;
    size_t len = strlen(line);
    if (len > MAX_LINE)
        return false;
    memcpy(probe, line, len + 1);
    element = token(&cursor);
    if (!*element || strlen(element) < 2 || !is_name(element) ||
        !strchr("RrCcLlVvIi", *element) ||
        !is_name(token(&cursor)) || !is_name(token(&cursor)))
        return false;
    source = strchr("VvIi", *element) != NULL;
    value = cursor + strspn(cursor, " \t");
    end = value + strlen(value);
    while (end > value && (end[-1] == ' ' || end[-1] == '\t'))
        *--end = '\0';
    return number(value) || (source && pulse(value));
}

static struct run_state active;

static void copy_diagnostic(struct run_state *state, const char *message)
{
    if (state->diagnostic_size && !state->diagnostic[0]) {
        size_t length = strlen(message);
        if (length >= state->diagnostic_size)
            length = state->diagnostic_size - 1;
        memcpy(state->diagnostic, message, length);
        state->diagnostic[length] = '\0';
    }
}

static int report_message(char *message, int id, void *user)
{
    struct run_state *state = user;
    (void) id;
    if (strncmp(message, "stderr ", 7) == 0) {
        const char *detail = message + 7;
        copy_diagnostic(state, detail);
        if (state->status == NHSPICE_OK &&
            (strstr(detail, "Error") || strstr(detail, "error") ||
             strstr(detail, "singular matrix") || strstr(detail, "failed")))
            state->status = NHSPICE_NATIVE_ERROR;
    }
    return 0;
}

static int native_exit(int status, NG_BOOL immediate, NG_BOOL quit, int id, void *user)
{
    struct run_state *state = user;
    (void) status;
    (void) immediate;
    (void) quit;
    (void) id;
    if (state->status == NHSPICE_OK)
        state->status = NHSPICE_NATIVE_ERROR;
    return 0;
}

static bool cancelled(const struct run_state *state)
{
    return state->cancel && state->cancel(state->user);
}

static int begin_plot(pvecinfoall info, int id, void *user)
{
    (void) info;
    (void) id;
    (void) user;
    return 0;
}

static int observe_point(pvecvaluesall data, int size, int id, void *user)
{
    struct run_state *state = user;
    (void) data;
    (void) size;
    (void) id;
    if (state->status == NHSPICE_OK) {
        if (cancelled(state))
            state->status = NHSPICE_CANCELLED;
        else if (state->seen == state->capacity)
            state->status = NHSPICE_LIMIT;
        else
            ++state->seen;
    }
    if (state->status != NHSPICE_OK)
        ft_intrpt = true;
    return 0;
}

static int32_t copy_samples(char *output, uint32_t analysis, double stop,
                            struct nhspice_sample_v1 *samples,
                            uint32_t capacity, uint32_t *count)
{
    char time_name[] = "time";
    const pvector_info voltage = ngGet_Vec_Info(output);
    const double *values;
    const double *times = NULL;
    int length;
    int i;

    if (!voltage || !voltage->v_realdata || voltage->v_length <= 0)
        return NHSPICE_NATIVE_ERROR;
    length = voltage->v_length;
    values = voltage->v_realdata;
    if ((uint32_t)length > capacity)
        return NHSPICE_LIMIT;
    if (analysis == NHSPICE_TRANSIENT) {
        const pvector_info time = ngGet_Vec_Info(time_name);
        if (!time || !time->v_realdata || time->v_length != length)
            return NHSPICE_NATIVE_ERROR;
        times = time->v_realdata;
        if (fabs(times[length - 1] - stop) > fmax(stop * 1e-9, 1e-15))
            return NHSPICE_NATIVE_ERROR;
    } else if (length != 1) {
        return NHSPICE_NATIVE_ERROR;
    }

    for (i = 0; i < length; ++i) {
        if (!isfinite(values[i]) ||
            (times && (!isfinite(times[i]) || (i && times[i] <= times[i - 1]))))
            return NHSPICE_NATIVE_ERROR;
        samples[i].seconds = times ? times[i] : 0;
        samples[i].volts = values[i];
    }
    *count = (uint32_t)length;
    return NHSPICE_OK;
}

uint32_t NHSPICE_CALL nhspice_abi_version(void)
{
    return NHSPICE_ABI_V1;
}

int32_t NHSPICE_CALL nhspice_run_v1(
    const char *deck, uint32_t deck_size, const char *node, uint32_t node_size,
    uint32_t analysis, double step, double stop,
    struct nhspice_sample_v1 *samples, uint32_t capacity, uint32_t *count,
    nhspice_cancel_v1 cancel, void *user, char *diagnostic, uint32_t diagnostic_size)
{
    char title[] = "NHSPICE ABI v1";
    char end[] = ".end";
    char run[] = "run";
    char save[MAX_NODE + 12];
    char output[MAX_NODE + 4];
    char node_name[MAX_NODE + 1];
    char command[100];
    char *lines[MAX_LINES + 5];
    char *buffer;
    char *cursor;
    uint32_t used = 1;
    int32_t status = NHSPICE_UNSUPPORTED;
    struct run_state state = {capacity, 0, NHSPICE_OK, cancel, user,
                              diagnostic, diagnostic_size};

    if (!count || (!diagnostic && diagnostic_size))
        return NHSPICE_INVALID_ARGUMENT;
    *count = 0;
    if (diagnostic_size)
        *diagnostic = '\0';
    if (!deck || !deck_size || !node || !node_size || node_size > MAX_NODE ||
        !samples || !capacity ||
        (analysis != NHSPICE_OPERATING_POINT && analysis != NHSPICE_TRANSIENT))
        return NHSPICE_INVALID_ARGUMENT;
    if (deck_size > NHSPICE_MAX_DECK_BYTES || capacity > NHSPICE_MAX_SAMPLES)
        return NHSPICE_LIMIT;
    if ((analysis == NHSPICE_OPERATING_POINT && (step != 0 || stop != 0)) ||
        (analysis == NHSPICE_TRANSIENT &&
         (!isfinite(step) || !isfinite(stop) || step < 1e-15 || stop < step || stop > 10)))
        return NHSPICE_INVALID_ARGUMENT;
    if (analysis == NHSPICE_TRANSIENT && stop / step > NHSPICE_MAX_SAMPLES)
        return NHSPICE_LIMIT;
    if (memchr(deck, '\0', deck_size) || memchr(node, '\0', node_size))
        return NHSPICE_UNSUPPORTED;
    memcpy(node_name, node, node_size);
    node_name[node_size] = '\0';
    if (!is_name(node_name))
        return NHSPICE_UNSUPPORTED;

    buffer = malloc((size_t)deck_size + 1);
    if (!buffer)
        return NHSPICE_LIMIT;
    memcpy(buffer, deck, deck_size);
    buffer[deck_size] = '\0';
    lines[0] = title;
    cursor = buffer;
    while (*cursor) {
        char *line = cursor;
        char *newline = strchr(cursor, '\n');
        size_t length;
        if (newline) {
            *newline = '\0';
            cursor = newline + 1;
        } else {
            cursor += strlen(cursor);
        }
        length = strlen(line);
        if (length && line[length - 1] == '\r')
            line[length - 1] = '\0';
        line += strspn(line, " \t");
        if (!*line)
            continue;
        if (!allowed_line(line))
            goto done;
        if (used > MAX_LINES) {
            status = NHSPICE_LIMIT;
            goto done;
        }
        lines[used++] = line;
    }
    if (used == 1)
        goto done;
    if (cancelled(&state)) {
        status = NHSPICE_CANCELLED;
        goto done;
    }
    if (!claim_process()) {
        status = NHSPICE_PROCESS_USED;
        goto done;
    }

    snprintf(output, sizeof(output), "v(%s)", node_name);
    snprintf(save, sizeof(save), ".save %s", output);
    if (analysis == NHSPICE_TRANSIENT) {
        char *decimal;
        snprintf(command, sizeof(command), ".tran %.17g %.17g 0 %.17g", step, stop, step);
        for (decimal = command; *decimal; ++decimal)
            if (*decimal == ',')
                *decimal = '.';
    } else {
        strcpy(command, ".op");
    }
    lines[used++] = save;
    lines[used++] = command;
    lines[used++] = end;
    lines[used] = NULL;

    status = NHSPICE_NATIVE_ERROR;
    /* The worker supplies no implicit startup scripts or plugins. */
    active = state;
    if (ngSpice_nospinit() || ngSpice_nospiceinit() ||
        ngSpice_Init(report_message, NULL, native_exit, observe_point, begin_plot, NULL, &active))
        goto native_done;
    if (ngSpice_Circ(lines) || active.status != NHSPICE_OK) {
        if (active.status != NHSPICE_OK)
            status = active.status;
        goto native_done;
    }
    if (ngSpice_Command(run) || ngSpice_running() || active.status != NHSPICE_OK) {
        if (active.status != NHSPICE_OK)
            status = active.status;
        goto native_done;
    }
    status = copy_samples(output, analysis, stop, samples, capacity, count);
native_done:
    active.cancel = NULL;
    active.user = NULL;
    active.diagnostic_size = 0;
    active.diagnostic = NULL;
done:
    free(buffer);
    return status;
}

/* The standalone worker calls this before accepting a job. */
int32_t NHSPICE_CALL nhspice_limit_worker_v1(void)
{
#if defined(_WIN32)
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION info = {0};
    HANDLE job = CreateJobObjectW(NULL, NULL);
    BOOL applied;
    if (!job)
        return NHSPICE_NATIVE_ERROR;
    info.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
    info.BasicLimitInformation.ActiveProcessLimit = 1;
    info.ProcessMemoryLimit = (SIZE_T)512 * 1024 * 1024;
    applied = SetInformationJobObject(job, JobObjectExtendedLimitInformation,
                                      &info, sizeof(info)) &&
              AssignProcessToJobObject(job, GetCurrentProcess());
    CloseHandle(job);
    return applied ? NHSPICE_OK : NHSPICE_NATIVE_ERROR;
#elif defined(__linux__)
    const rlim_t ceiling = (rlim_t)512 * 1024 * 1024;
    struct rlimit memory;
    const struct rlimit core = {0, 0};
    if (getrlimit(RLIMIT_AS, &memory))
        return NHSPICE_NATIVE_ERROR;
    if (memory.rlim_cur > ceiling)
        memory.rlim_cur = ceiling;
    memory.rlim_max = memory.rlim_cur;
    return setrlimit(RLIMIT_AS, &memory) || setrlimit(RLIMIT_CORE, &core) ||
           prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0)
        ? NHSPICE_NATIVE_ERROR : NHSPICE_OK;
#else
    return NHSPICE_UNSUPPORTED;
#endif
}
