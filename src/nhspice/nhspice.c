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
#include "ngspice/sperror.h"
#ifdef XSPICE
#include "ngspice/cmtypes.h"
#include "ngspice/ipc.h"
extern int nhspice_load_opus(const char *name);
extern void EVTdiscard(void);
#endif

#define MAX_LINES 2048
#define MAX_NODE 63
#define MAX_LINE 512
#define MAX_EVENT_NAME 127

/* The shared engine consumes this stop flag on the same thread when it checks
 * an accepted transient point. The adapter never issues a background command. */
extern bool ft_intrpt;
extern int nhspice_shared_load(char **circa);
extern int nhspice_last_analysis_result;
extern void nhspice_set_bounded_plot(bool enabled);

struct channel_set {
    const struct nhspice_channel_v1 *channels;
    uint32_t count;
    nhspice_row_v1 row;
};

struct selected_vector {
    uint32_t kind;
    char native_name[MAX_NODE + 8];
    char expression[MAX_NODE + 4];
};

struct run_state {
    uint32_t capacity;
    uint32_t seen;
    int32_t status;
    nhspice_cancel_v1 cancel;
    void *user;
    char *diagnostic;
    uint32_t diagnostic_size;
    uint32_t analysis;
    uint32_t channel_count;
    struct selected_vector vectors[NHSPICE_MAX_CHANNELS];
    nhspice_point_v1 point;
    nhspice_row_v1 row;
    const struct nhspice_model_job_v1 *model_job;
    uint32_t events_seen;
    struct {
        bool found;
        int native_index;
        double last_axis;
        bool observed;
    } event_channels[NHSPICE_MAX_EVENT_CHANNELS];
    double last_axis;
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

static bool ac_source(char *value)
{
    char *dc = token(&value);
    char *keyword = token(&value);
    char *ac = token(&value);
    return number(dc) && !strcmp(keyword, "AC") && number(ac) && !*token(&value);
}

static bool allowed_line(char *line, bool allow_ac)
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
    if (number(value))
        return true;
    if (!source)
        return false;
    if (!strncmp(value, "PULSE(", 6))
        return pulse(value);
    return allow_ac && ac_source(value);
}

static bool model_placement(const char *line, const struct nhspice_model_job_v1 *job)
{
    char copy[MAX_LINE + 1];
    char *cursor = copy;
    char *name;
    uint32_t count = 0;
    uint32_t i;

    if (!job || strlen(line) > MAX_LINE || !strchr("Xx", *line))
        return false;
    strcpy(copy, line);
    name = token(&cursor);
    if (strlen(name) < 2 || !is_name(name))
        return false;
    for (;;) {
        char *node = token(&cursor);
        if (!is_name(node))
            return false;
        if (!*cursor || strspn(cursor, " \t") == strlen(cursor)) {
            for (i = 0; i < job->model_count; ++i) {
                const struct nhspice_model_v1 *model = &job->models[i];
                if (model->pin_count == count && model->name_size == strlen(node) &&
                    !memcmp(model->name, node, model->name_size))
                    return true;
            }
            return false;
        }
        if (++count > NHSPICE_MAX_CHANNELS)
            return false;
    }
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
    if (strncmp(message, "stderr ", 7) == 0)
        copy_diagnostic(state, message + 7);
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

static bool same_name(const char *a, const char *b)
{
    const char *upper = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    while (*a && *b) {
        const char *left = strchr(upper, *a);
        const char *right = strchr(upper, *b);
        if ((left ? (int)(left - upper) + 'a' : *a) !=
            (right ? (int)(right - upper) + 'a' : *b))
            return false;
        ++a;
        ++b;
    }
    return *a == *b;
}

#ifdef XSPICE
static int select_event(int index, int total, char *name, char *type, int id, void *user)
{
    struct run_state *state = user;
    uint32_t i;
    (void) total;
    (void) id;

    if (strcmp(type, "d") == 0)
        for (i = 0; i < state->model_job->event_channels; ++i) {
            const struct nhspice_event_channel_v1 *event = &state->model_job->events[i];
            if (strlen(name) == event->name_size && !memcmp(name, event->name, event->name_size)) {
                state->event_channels[i].found = true;
                state->event_channels[i].native_index = index;
            }
        }
    return 0;
}

static int observe_event(int index, double axis, double number_value, char *text,
                         void *binary, int bytes, int mode, int id, void *user)
{
    struct run_state *state = user;
    const struct nhspice_model_job_v1 *job = state->model_job;
    const Digital_t *value = binary;
    uint32_t i;
    (void) number_value;
    (void) text;
    (void) id;

    for (i = 0; i < job->event_channels && state->status == NHSPICE_OK; ++i) {
        if (!state->event_channels[i].found || state->event_channels[i].native_index != index)
            continue;
        if (cancelled(state))
            state->status = NHSPICE_CANCELLED;
        else if (state->events_seen == job->event_capacity)
            state->status = NHSPICE_LIMIT;
        else if ((mode != IPC_ANAL_DCOP && mode != IPC_ANAL_TRAN) || !isfinite(axis) || axis < 0 ||
                 !value || bytes != (int)sizeof(*value) || value->state < ZERO || value->state > UNKNOWN ||
                 value->strength < STRONG || value->strength > UNDETERMINED ||
                 (state->event_channels[i].observed && axis < state->event_channels[i].last_axis))
            state->status = NHSPICE_NATIVE_ERROR;
        else if (job->event(axis, i, value->state, value->strength, state->user))
            state->status = NHSPICE_CANCELLED;
        else {
            ++state->events_seen;
            state->event_channels[i].last_axis = axis;
            state->event_channels[i].observed = true;
        }
        if (state->status != NHSPICE_OK)
            ft_intrpt = true;
        break;
    }
    return 0;
}
#endif

static int32_t select_vectors(struct run_state *state, const struct channel_set *selection,
                              char *save, size_t save_size)
{
    size_t used = strlen(save);
    uint32_t i;

    state->channel_count = selection->count;
    for (i = 0; i < selection->count; ++i) {
        const struct nhspice_channel_v1 *input = &selection->channels[i];
        struct selected_vector *vector = &state->vectors[i];
        char name[MAX_NODE + 1];
        int length;
        uint32_t previous;

        if (!input->name || !input->name_size || input->name_size > MAX_NODE ||
            memchr(input->name, '\0', input->name_size))
            return NHSPICE_INVALID_ARGUMENT;
        memcpy(name, input->name, input->name_size);
        name[input->name_size] = '\0';
        if (!is_name(name))
            return NHSPICE_UNSUPPORTED;
        vector->kind = input->kind;
        if (input->kind == NHSPICE_NODE_VOLTAGE) {
            memcpy(vector->native_name, name, input->name_size + 1);
            snprintf(vector->expression, sizeof(vector->expression), "v(%s)", name);
        } else if (input->kind == NHSPICE_BRANCH_CURRENT) {
            if (input->name_size < 2 || !strchr("VvLl", *name))
                return NHSPICE_UNSUPPORTED;
            snprintf(vector->native_name, sizeof(vector->native_name), "%s#branch", name);
            snprintf(vector->expression, sizeof(vector->expression), "i(%s)", name);
        } else {
            return NHSPICE_INVALID_ARGUMENT;
        }
        for (previous = 0; previous < i; ++previous)
            if (vector->kind == state->vectors[previous].kind &&
                same_name(vector->native_name, state->vectors[previous].native_name))
                return NHSPICE_INVALID_ARGUMENT;

        length = snprintf(save + used, save_size - used, " %s", vector->expression);
        if (length < 0 || (size_t)length >= save_size - used)
            return NHSPICE_LIMIT;
        used += (size_t)length;
    }
    return NHSPICE_OK;
}

static int32_t emit_point(struct run_state *state, pvecvaluesall data)
{
    pvecvalues selected[NHSPICE_MAX_CHANNELS] = {0};
    struct nhspice_value_v1 values[NHSPICE_MAX_CHANNELS];
    pvecvalues scale = NULL;
    double axis;
    int i;
    uint32_t channel;
    int32_t stopped;

    for (i = 0; i < data->veccount; ++i) {
        pvecvalues vector = data->vecsa[i];
        if (vector->is_scale)
            scale = vector;
        for (channel = 0; channel < state->channel_count; ++channel) {
            const struct selected_vector *wanted = &state->vectors[channel];
            if (same_name(vector->name, wanted->native_name) ||
                same_name(vector->name, wanted->expression))
                selected[channel] = vector;
        }
    }
    if (state->analysis != NHSPICE_OPERATING_POINT && !scale)
        return NHSPICE_INVALID_ARGUMENT;
    axis = state->analysis == NHSPICE_OPERATING_POINT ? 0 : scale->creal;
    if (!isfinite(axis) || (state->seen && axis <= state->last_axis))
        return NHSPICE_NATIVE_ERROR;
    for (channel = 0; channel < state->channel_count; ++channel) {
        pvecvalues value = selected[channel];
        if (!value)
            return NHSPICE_INVALID_ARGUMENT;
        if (!isfinite(value->creal) || !isfinite(value->cimag))
            return NHSPICE_NATIVE_ERROR;
        values[channel].real = value->creal;
        values[channel].imag = value->cimag;
    }
    state->last_axis = axis;
    if (state->row)
        stopped = state->row(axis, values, state->channel_count, state->user);
    else if (state->point)
        stopped = state->point(axis, values[0].real, values[0].imag, state->user);
    else
        stopped = 0;
    return stopped ? NHSPICE_CANCELLED : NHSPICE_OK;
}

static int observe_point(pvecvaluesall data, int size, int id, void *user)
{
    struct run_state *state = user;
    (void) size;
    (void) id;
    if (state->status == NHSPICE_OK) {
        if (cancelled(state))
            state->status = NHSPICE_CANCELLED;
        else if (state->seen == state->capacity)
            state->status = NHSPICE_LIMIT;
        else {
            if (state->point || state->row || state->model_job)
                state->status = emit_point(state, data);
            if (state->status == NHSPICE_OK)
                ++state->seen;
        }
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

uint32_t NHSPICE_CALL nhspice_model_features_v1(void)
{
    uint32_t features = 0;
#ifdef XSPICE
    features |= NHSPICE_MODEL_XSPICE;
#endif
#ifdef CIDER
    features |= NHSPICE_MODEL_CIDER;
#endif
    return features;
}

static int32_t analysis_status(int code)
{
    switch (code) {
    case OK:
        return NHSPICE_OK;
    case E_SINGULAR:
        return NHSPICE_SINGULAR;
    case E_ITERLIM:
    case E_TIMESTEP:
        return NHSPICE_NONCONVERGENT;
    case E_NOMEM:
        return NHSPICE_LIMIT;
    case E_UNSUPP:
        return NHSPICE_UNSUPPORTED;
    case E_BADPARM:
    case E_PARMVAL:
    case E_NODUNDEF:
    case E_NOTFOUND:
        return NHSPICE_INVALID_ARGUMENT;
    default:
        return NHSPICE_NATIVE_ERROR;
    }
}

struct sweep_config {
    char source[MAX_NODE + 1];
    double start;
    uint32_t count;
};

static int32_t run_job(
    const char *deck, uint32_t deck_size, const char *node, uint32_t node_size,
    uint32_t analysis, double step, double stop, const struct sweep_config *sweep,
    const struct nhspice_model_job_v1 *model_job, uint32_t *event_count,
    struct nhspice_sample_v1 *samples, uint32_t capacity, uint32_t *count,
    nhspice_point_v1 point, const struct channel_set *selection,
    nhspice_cancel_v1 cancel, void *user, char *diagnostic, uint32_t diagnostic_size)
{
    char title[] = "NHSPICE ABI v1";
    char end[] = ".end";
    char run[] = "run";
    char save[7 + NHSPICE_MAX_CHANNELS * (MAX_NODE + 4)] = ".save";
    struct nhspice_channel_v1 single_channel = { NHSPICE_NODE_VOLTAGE, node_size, node };
    struct channel_set single_selection = { &single_channel, 1, NULL };
    char command[MAX_NODE + 100];
    char *lines[MAX_LINES + 5];
    char *buffer;
    char *cursor;
    uint32_t used = 1;
    uint32_t model_index;
    size_t offset;
    size_t model_size = 0;
    int32_t status = NHSPICE_UNSUPPORTED;
    struct run_state state = {0};

    state.capacity = capacity;
    state.cancel = cancel;
    state.user = user;
    state.diagnostic = diagnostic;
    state.diagnostic_size = diagnostic_size;
    state.analysis = analysis;
    state.point = point;
    state.model_job = model_job;

    if (!count || (!diagnostic && diagnostic_size))
        return NHSPICE_INVALID_ARGUMENT;
    *count = 0;
    if (diagnostic_size)
        *diagnostic = '\0';
    if (!deck || !deck_size || (!selection && (!node || !node_size || node_size > MAX_NODE)) ||
        (!samples && !point && !selection) || !capacity ||
        (!sweep && analysis != NHSPICE_OPERATING_POINT && analysis != NHSPICE_TRANSIENT))
        return NHSPICE_INVALID_ARGUMENT;
    if (deck_size > NHSPICE_MAX_DECK_BYTES || capacity > NHSPICE_MAX_SAMPLES)
        return NHSPICE_LIMIT;
    if ((analysis == NHSPICE_OPERATING_POINT && (step != 0 || stop != 0)) ||
        (analysis == NHSPICE_TRANSIENT &&
         (!isfinite(step) || !isfinite(stop) || step < 1e-15 || stop < step || stop > 10)))
        return NHSPICE_INVALID_ARGUMENT;
    if (analysis == NHSPICE_TRANSIENT && stop / step > NHSPICE_MAX_SAMPLES)
        return NHSPICE_LIMIT;
    if (memchr(deck, '\0', deck_size) || (!selection && memchr(node, '\0', node_size)))
        return NHSPICE_UNSUPPORTED;
    if (!selection)
        selection = &single_selection;
    state.row = selection->row;
    status = select_vectors(&state, selection, save, sizeof(save));
    if (status != NHSPICE_OK)
        return status;
    status = NHSPICE_UNSUPPORTED;

    if (model_job) {
        for (model_index = 0; model_index < model_job->model_count; ++model_index)
            model_size += model_job->models[model_index].source_size + 1;
        if (model_size > NHSPICE_MAX_DECK_BYTES - deck_size)
            return NHSPICE_LIMIT;
    }
    buffer = malloc((size_t)deck_size + 1 + model_size);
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
        if (!allowed_line(line, analysis == NHSPICE_AC_LINEAR) && !model_placement(line, model_job))
            goto done;
        if (used > MAX_LINES) {
            status = NHSPICE_LIMIT;
            goto done;
        }
        lines[used++] = line;
    }
    if (used == 1)
        goto done;
    offset = (size_t)deck_size + 1;
    for (model_index = 0; model_job && model_index < model_job->model_count; ++model_index) {
        const struct nhspice_model_v1 *model = &model_job->models[model_index];
        char *line = buffer + offset;
        memcpy(line, model->source, model->source_size);
        line[model->source_size] = '\0';
        offset += model->source_size + 1;
        while (line) {
            char *next = strchr(line, '\n');
            size_t length;
            if (next)
                *next++ = '\0';
            length = strlen(line);
            if (length && line[length - 1] == '\r')
                line[--length] = '\0';
            if (length > MAX_LINE) {
                status = NHSPICE_LIMIT;
                goto done;
            }
            if (strspn(line, " \t") != length) {
                if (used > MAX_LINES) {
                    status = NHSPICE_LIMIT;
                    goto done;
                }
                lines[used++] = line;
            }
            line = next;
        }
    }
    if (cancelled(&state)) {
        status = NHSPICE_CANCELLED;
        goto done;
    }
    if (!claim_process()) {
        status = NHSPICE_PROCESS_USED;
        goto done;
    }

    if (analysis == NHSPICE_TRANSIENT) {
        snprintf(command, sizeof(command), ".tran %.17g %.17g 0 %.17g", step, stop, step);
    } else if (analysis == NHSPICE_DC_SWEEP) {
        snprintf(command, sizeof(command), ".dc %s %.17g %.17g %.17g",
                 sweep->source, sweep->start, stop, step);
    } else if (analysis == NHSPICE_AC_LINEAR) {
        snprintf(command, sizeof(command), ".ac lin %u %.17g %.17g",
                 sweep->count, sweep->start, stop);
    } else {
        strcpy(command, ".op");
    }
    for (cursor = command; *cursor; ++cursor)
        if (*cursor == ',')
            *cursor = '.';
    if (state.channel_count)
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
#ifdef XSPICE
    if (model_job && model_job->digital_module && nhspice_load_opus(model_job->digital_module))
        goto native_done;
    if (model_job && model_job->event_channels)
        ngSpice_Init_Evt(observe_event, select_event, &active);
#endif
    if (nhspice_shared_load(lines) || active.status != NHSPICE_OK) {
        status = NHSPICE_INVALID_ARGUMENT;
        if (active.status != NHSPICE_OK)
            status = active.status;
        goto native_done;
    }
#ifdef XSPICE
    if (model_job && model_job->event_channels)
        EVTdiscard();
#endif
    nhspice_set_bounded_plot(point != NULL || state.row != NULL || model_job != NULL);
    nhspice_last_analysis_result = E_PANIC;
    if (ngSpice_Command(run) || ngSpice_running() || active.status != NHSPICE_OK) {
        if (active.status != NHSPICE_OK)
            status = active.status;
        goto native_done;
    }
    status = analysis_status(nhspice_last_analysis_result);
    if (status != NHSPICE_OK)
        goto native_done;
    if (!point && !state.row && !model_job) {
        status = copy_samples(state.vectors[0].expression, analysis, stop, samples, capacity, count);
    } else if (!active.seen || (analysis == NHSPICE_OPERATING_POINT && active.seen != 1) ||
               (sweep && active.seen != sweep->count) ||
               (analysis != NHSPICE_OPERATING_POINT &&
                fabs(active.last_axis - stop) > fmax(fabs(stop) * 1e-9, 1e-15))) {
        status = NHSPICE_NATIVE_ERROR;
    } else {
        uint32_t event;
        for (event = 0; model_job && event < model_job->event_channels; ++event) {
            if (!active.event_channels[event].observed) {
                status = NHSPICE_INVALID_ARGUMENT;
                goto native_done;
            }
        }
        if (event_count)
            *event_count = active.events_seen;
        *count = active.channel_count ? active.seen : 0;
    }
native_done:
#ifdef XSPICE
    if (model_job && model_job->event_channels)
        ngSpice_Init_Evt(NULL, NULL, NULL);
#endif
    nhspice_set_bounded_plot(false);
    memset(&active, 0, sizeof(active));
done:
    free(buffer);
    return status;
}

int32_t NHSPICE_CALL nhspice_run_v1(
    const char *deck, uint32_t deck_size, const char *node, uint32_t node_size,
    uint32_t analysis, double step, double stop,
    struct nhspice_sample_v1 *samples, uint32_t capacity, uint32_t *count,
    nhspice_cancel_v1 cancel, void *user, char *diagnostic, uint32_t diagnostic_size)
{
    int32_t status = run_job(deck, deck_size, node, node_size, analysis, step, stop,
                             NULL, NULL, NULL, samples, capacity, count, NULL, NULL, cancel, user,
                             diagnostic, diagnostic_size);
    if (status == NHSPICE_SINGULAR || status == NHSPICE_NONCONVERGENT)
        return NHSPICE_NATIVE_ERROR;
    return status;
}

int32_t NHSPICE_CALL nhspice_run_stream_v1(
    const char *deck, uint32_t deck_size, const char *node, uint32_t node_size,
    uint32_t analysis, double step, double stop, uint32_t capacity, uint32_t *count,
    nhspice_point_v1 point, nhspice_cancel_v1 cancel, void *user,
    char *diagnostic, uint32_t diagnostic_size)
{
    return run_job(deck, deck_size, node, node_size, analysis, step, stop,
                   NULL, NULL, NULL, NULL, capacity, count, point, NULL, cancel, user, diagnostic, diagnostic_size);
}


static int32_t configure_sweep(
    struct sweep_config *sweep, uint32_t analysis,
    const char *source, uint32_t source_size, double start, double stop,
    double step, uint32_t ac_points, uint32_t capacity)
{
    double intervals;
    double whole_intervals;

    if (!isfinite(start) || !isfinite(stop) || !isfinite(step) ||
        stop <= start || fabs(start) > 1e15 || fabs(stop) > 1e15)
        return NHSPICE_INVALID_ARGUMENT;
    sweep->start = start;
    if (analysis == NHSPICE_DC_SWEEP) {
        if (!source || source_size < 2 || source_size > MAX_NODE || step <= 0 || ac_points)
            return NHSPICE_INVALID_ARGUMENT;
        if (memchr(source, '\0', source_size))
            return NHSPICE_UNSUPPORTED;
        memcpy(sweep->source, source, source_size);
        if (!strchr("VvIi", *sweep->source) || !is_name(sweep->source))
            return NHSPICE_UNSUPPORTED;
        intervals = (stop - start) / step;
        if (!isfinite(intervals) || intervals >= NHSPICE_MAX_SAMPLES)
            return NHSPICE_LIMIT;
        whole_intervals = round(intervals);
        if (whole_intervals < 1 || fabs(whole_intervals - intervals) > 1e-9 ||
            start + step <= start)
            return NHSPICE_INVALID_ARGUMENT;
        sweep->count = (uint32_t)whole_intervals + 1;
    } else if (analysis == NHSPICE_AC_LINEAR) {
        if (source || source_size || step != 0 || ac_points < 2 || start <= 0)
            return NHSPICE_INVALID_ARGUMENT;
        sweep->count = ac_points;
    } else {
        return NHSPICE_UNSUPPORTED;
    }
    return sweep->count > capacity ? NHSPICE_LIMIT : NHSPICE_OK;
}

int32_t NHSPICE_CALL nhspice_run_sweep_v1(
    const char *deck, uint32_t deck_size, const char *node, uint32_t node_size,
    uint32_t analysis, const char *source, uint32_t source_size,
    double start, double stop, double step, uint32_t ac_points,
    uint32_t capacity, uint32_t *count, nhspice_point_v1 point,
    nhspice_cancel_v1 cancel, void *user, char *diagnostic, uint32_t diagnostic_size)
{
    struct sweep_config sweep = {0};
    int32_t status;

    if (!count || (!diagnostic && diagnostic_size))
        return NHSPICE_INVALID_ARGUMENT;
    *count = 0;
    if (diagnostic_size)
        *diagnostic = '\0';
    if (!point)
        return NHSPICE_INVALID_ARGUMENT;
    status = configure_sweep(&sweep, analysis, source, source_size, start, stop,
                             step, ac_points, capacity);
    if (status != NHSPICE_OK)
        return status;
    return run_job(deck, deck_size, node, node_size, analysis, step, stop,
                   &sweep, NULL, NULL, NULL, capacity, count, point, NULL, cancel, user,
                   diagnostic, diagnostic_size);
}

int32_t NHSPICE_CALL nhspice_run_channels_v1(
    const char *deck, uint32_t deck_size, const struct nhspice_channel_v1 *channels,
    uint32_t channel_count, uint32_t analysis, const char *source, uint32_t source_size,
    double start, double stop, double step, uint32_t ac_points,
    uint32_t capacity, uint32_t *count, nhspice_row_v1 row,
    nhspice_cancel_v1 cancel, void *user, char *diagnostic, uint32_t diagnostic_size)
{
    struct channel_set selection = { channels, channel_count, row };
    struct sweep_config sweep = {0};
    const struct sweep_config *sweep_options = NULL;

    if (!count || (!diagnostic && diagnostic_size))
        return NHSPICE_INVALID_ARGUMENT;
    *count = 0;
    if (diagnostic_size)
        *diagnostic = '\0';
    if (!row || !channels || !channel_count)
        return NHSPICE_INVALID_ARGUMENT;
    if (channel_count > NHSPICE_MAX_CHANNELS)
        return NHSPICE_LIMIT;
    if (analysis == NHSPICE_DC_SWEEP || analysis == NHSPICE_AC_LINEAR) {
        int32_t status = configure_sweep(&sweep, analysis, source, source_size, start,
                                         stop, step, ac_points, capacity);
        if (status != NHSPICE_OK)
            return status;
        sweep_options = &sweep;
    } else if (source || source_size || start != 0 || ac_points) {
        return NHSPICE_INVALID_ARGUMENT;
    }
    return run_job(deck, deck_size, NULL, 0, analysis, step, stop, sweep_options,
                   NULL, NULL, NULL, capacity, count, NULL, &selection, cancel, user,
                   diagnostic, diagnostic_size);
}

static bool model_name(const char *text, uint32_t size, bool event)
{
    uint32_t i;
    if (!text || !size || size > (event ? MAX_EVENT_NAME : MAX_NODE))
        return false;
    for (i = 0; i < size; ++i) {
        char value = text[i];
        if (!value || !strchr(event ?
                "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_.:" :
                "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_", value))
            return false;
    }
    return true;
}

static bool source_bytes(const char *text, uint32_t size)
{
    uint32_t i;
    if (!text || !size || size > NHSPICE_MAX_DECK_BYTES)
        return false;
    for (i = 0; i < size; ++i) {
        unsigned char value = (unsigned char)text[i];
        if ((value < ' ' && value != '\t' && value != '\r' && value != '\n') || value > '~')
            return false;
    }
    return true;
}

static bool absolute_module(const char *path)
{
#if defined(_WIN32)
    return path && (strncmp(path, "\\\\?\\", 4) == 0 ||
                    (path[0] && path[1] == ':' && (path[2] == '\\' || path[2] == '/')));
#else
    return path && path[0] == '/';
#endif
}

int32_t NHSPICE_CALL nhspice_run_models_v1(
    const struct nhspice_model_job_v1 *job, uint32_t *row_count,
    uint32_t *event_count, char *diagnostic, uint32_t diagnostic_size)
{
    struct channel_set channels;
    struct sweep_config sweep = {0};
    const struct sweep_config *sweep_options = NULL;
    uint32_t i;
    int32_t status;

    if (!row_count || !event_count || row_count == event_count ||
        (!diagnostic && diagnostic_size))
        return NHSPICE_INVALID_ARGUMENT;
    *row_count = 0;
    *event_count = 0;
    if (diagnostic_size)
        *diagnostic = '\0';

    if (!job || !job->models || !job->model_count ||
        (!job->channel_count && !job->event_channels) ||
        (job->channel_count && (!job->channels || !job->row)) ||
        (!job->channel_count && (job->channels || job->row)))
        return NHSPICE_INVALID_ARGUMENT;
    if (job->model_count > NHSPICE_MAX_MODELS || job->channel_count > NHSPICE_MAX_CHANNELS ||
        job->event_channels > NHSPICE_MAX_EVENT_CHANNELS || job->event_capacity > NHSPICE_MAX_EVENTS)
        return NHSPICE_LIMIT;
    if (job->digital_module && !absolute_module(job->digital_module))
        return NHSPICE_INVALID_ARGUMENT;
    if (job->event_channels) {
        if (!job->digital_module || !job->event || !job->events || !job->event_capacity)
            return NHSPICE_INVALID_ARGUMENT;
        if (job->analysis != NHSPICE_TRANSIENT)
            return NHSPICE_UNSUPPORTED;
    } else if (job->events || job->event || job->event_capacity) {
        return NHSPICE_INVALID_ARGUMENT;
    }
#ifndef XSPICE
    if (job->digital_module)
        return NHSPICE_UNSUPPORTED;
#endif

    for (i = 0; i < job->event_channels; ++i) {
        const struct nhspice_event_channel_v1 *event = &job->events[i];
        uint32_t prior;
        if (!model_name(event->name, event->name_size, true))
            return NHSPICE_INVALID_ARGUMENT;
        for (prior = 0; prior < i; ++prior)
            if (event->name_size == job->events[prior].name_size &&
                !memcmp(event->name, job->events[prior].name, event->name_size))
                return NHSPICE_INVALID_ARGUMENT;
    }
    for (i = 0; i < job->model_count; ++i) {
        const struct nhspice_model_v1 *model = &job->models[i];
        if (!model_name(model->name, model->name_size, false) ||
            !model->pin_count || model->pin_count > NHSPICE_MAX_CHANNELS ||
            !source_bytes(model->source, model->source_size))
            return NHSPICE_INVALID_ARGUMENT;
    }
    if (job->analysis == NHSPICE_DC_SWEEP || job->analysis == NHSPICE_AC_LINEAR) {
        status = configure_sweep(&sweep, job->analysis, job->source, job->source_size,
                                 job->start, job->stop, job->step, job->ac_points, job->capacity);
        if (status != NHSPICE_OK)
            return status;
        sweep_options = &sweep;
    } else if (job->source || job->source_size || job->start != 0 || job->ac_points) {
        return NHSPICE_INVALID_ARGUMENT;
    }
    channels.channels = job->channels;
    channels.count = job->channel_count;
    channels.row = job->row;
    return run_job(job->deck, job->deck_size, NULL, 0, job->analysis, job->step,
                   job->stop, sweep_options, job, event_count, NULL, job->capacity,
                   row_count, NULL, &channels, job->cancel, job->user,
                   diagnostic, diagnostic_size);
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
