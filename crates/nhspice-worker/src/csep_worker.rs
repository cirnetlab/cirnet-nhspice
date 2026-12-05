use crate::model_assets::ModelAssets;
use nhspice::{csep, local};
use nhspice_sys as native;
use std::{
    ffi::c_void,
    io::{self, Read},
    sync::{
        atomic::{AtomicI32, Ordering},
        mpsc::{self, SyncSender, TrySendError},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

const OK: i32 = 0;
const INVALID: i32 = 1;
const CANCELLED: i32 = 4;
const NATIVE_ERROR: i32 = 5;
const ABI_MISMATCH: i32 = 7;
const CONTAINMENT: i32 = 8;
const PROTOCOL: i32 = 9;
const TIMEOUT: i32 = 10;
const DEADLINE: Duration = Duration::from_secs(30);
const EVENT_LATENCY: Duration = Duration::from_millis(5);

struct Stream {
    id: csep::JobId,
    stop: Arc<AtomicI32>,
    deadline: Instant,
    tx: SyncSender<csep::Frame>,
    batch: Vec<f64>,
    batched: u32,
    chunk_kind: u8,
    channels: usize,
    complex: bool,
    sequence: u32,
    published: u32,
    event_channels: usize,
    events_published: u32,
    event_batch: Vec<csep::EventPoint>,
    event_started: Option<Instant>,
}

impl Stream {
    fn new(
        id: csep::JobId,
        stop: Arc<AtomicI32>,
        tx: SyncSender<csep::Frame>,
        layout: (u8, usize, bool, usize),
    ) -> Self {
        let (chunk_kind, channels, complex, event_channels) = layout;
        let row_width = if chunk_kind == csep::CHUNK {
            2
        } else {
            1 + 2 * channels
        };
        Self {
            id,
            stop,
            deadline: Instant::now() + DEADLINE,
            tx,
            batch: Vec::with_capacity(csep::CHUNK_SAMPLES * row_width),
            batched: 0,
            chunk_kind,
            channels,
            complex,
            sequence: 0,
            published: 0,
            event_channels,
            events_published: 0,
            event_batch: Vec::with_capacity(if event_channels == 0 {
                0
            } else {
                csep::CHUNK_SAMPLES
            }),
            event_started: None,
        }
    }

    fn flush_events(&mut self) -> io::Result<()> {
        if !self.event_batch.is_empty() {
            self.push(
                csep::event_chunk(self.id, self.sequence, &self.event_batch),
                false,
            )?;
            self.sequence += 1;
            self.events_published += self.event_batch.len() as u32;
            self.event_batch.clear();
            self.event_started = None;
        }
        Ok(())
    }

    fn flush_due_events(&mut self, now: Instant) -> io::Result<()> {
        if self
            .event_started
            .is_some_and(|start| now.duration_since(start) >= EVENT_LATENCY)
        {
            self.flush_events()?;
        }
        Ok(())
    }

    fn emit_event(&mut self, event: csep::EventPoint, now: Instant) -> io::Result<()> {
        self.event_started.get_or_insert(now);
        self.event_batch.push(event);
        if self.events_published == 0 || self.event_batch.len() == csep::CHUNK_SAMPLES {
            self.flush_events()
        } else {
            self.flush_due_events(now)
        }
    }

    fn outcome(&self) -> i32 {
        let reason = self.stop.load(Ordering::Acquire);
        if reason != OK {
            reason
        } else if Instant::now() >= self.deadline {
            TIMEOUT
        } else {
            OK
        }
    }

    fn push(&self, mut frame: csep::Frame, terminal: bool) -> io::Result<()> {
        let deadline = if terminal {
            Instant::now() + Duration::from_millis(250)
        } else {
            self.deadline
        };
        loop {
            if Instant::now() >= deadline || (!terminal && self.outcome() != OK) {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "CSEP frame delivery stopped",
                ));
            }
            match self.tx.try_send(frame) {
                Ok(()) => return Ok(()),
                Err(TrySendError::Full(queued)) => {
                    frame = queued;
                    thread::sleep(Duration::from_millis(2));
                }
                Err(TrySendError::Disconnected(_)) => {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "CSEP writer disconnected",
                    ));
                }
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.batch.is_empty() {
            self.push(
                csep::stream_chunk(
                    self.id,
                    self.sequence,
                    self.chunk_kind,
                    self.batched,
                    &self.batch,
                ),
                false,
            )?;
            self.sequence += 1;
            self.published += self.batched;
            self.batched = 0;
            self.batch.clear();
        }
        Ok(())
    }

    fn stop_with(&self, status: i32) -> i32 {
        let _ = self
            .stop
            .compare_exchange(OK, status, Ordering::AcqRel, Ordering::Acquire);
        1
    }

    fn emit(&mut self, axis: f64, values: &[native::Value]) -> i32 {
        if !axis.is_finite()
            || values.iter().any(|value| {
                !value.real.is_finite()
                    || !value.imag.is_finite()
                    || (!self.complex && value.imag != 0.0)
            })
        {
            return self.stop_with(NATIVE_ERROR);
        }
        if self.outcome() != OK {
            return 1;
        }
        self.batch.push(axis);
        for value in values {
            self.batch.push(value.real);
            if self.chunk_kind != csep::CHUNK {
                self.batch.push(value.imag);
            }
        }
        self.batched += 1;
        if self.batched as usize == csep::CHUNK_SAMPLES && self.flush().is_err() {
            return self.stop_with(TIMEOUT);
        }
        0
    }
}

unsafe extern "C" fn cancelled(context: *mut c_void) -> i32 {
    // Native calls synchronously, including at accepted points during event-only runs.
    let stream = unsafe { &mut *context.cast::<Stream>() };
    if stream.outcome() != OK {
        return 1;
    }
    if stream.event_started.is_some() && stream.flush_due_events(Instant::now()).is_err() {
        return stream.stop_with(TIMEOUT);
    }
    0
}

unsafe extern "C" fn point(axis: f64, real: f64, imag: f64, context: *mut c_void) -> i32 {
    // The ABI guarantees that callbacks are synchronous and never concurrent.
    let state = unsafe { &mut *context.cast::<Stream>() };
    state.emit(axis, &[native::Value { real, imag }])
}

unsafe extern "C" fn row(
    axis: f64,
    values: *const native::Value,
    channel_count: u32,
    context: *mut c_void,
) -> i32 {
    // Values are valid only for this synchronous callback.
    let state = unsafe { &mut *context.cast::<Stream>() };
    if values.is_null() || channel_count as usize != state.channels {
        return state.stop_with(NATIVE_ERROR);
    }
    let values = unsafe { std::slice::from_raw_parts(values, state.channels) };
    state.emit(axis, values)
}

unsafe extern "C" fn event(
    seconds: f64,
    channel: u32,
    state: u32,
    strength: u32,
    context: *mut c_void,
) -> i32 {
    // The native callback is synchronous and uses this worker's live stream.
    let stream = unsafe { &mut *context.cast::<Stream>() };
    if !seconds.is_finite()
        || seconds < 0.0
        || channel as usize >= stream.event_channels
        || state > 2
        || strength > 3
    {
        return stream.stop_with(NATIVE_ERROR);
    }
    let sample = csep::EventPoint {
        seconds,
        channel: channel as u8,
        state: state as u8,
        strength: strength as u8,
    };
    if stream.outcome() != OK {
        return 1;
    }
    if stream.emit_event(sample, Instant::now()).is_err() {
        return stream.stop_with(TIMEOUT);
    }
    0
}

fn native_channels(channels: &[csep::Channel]) -> Vec<native::Channel> {
    channels
        .iter()
        .map(|channel| native::Channel {
            kind: u32::from(channel.kind),
            name_size: channel.name.len() as u32,
            name: channel.name.as_ptr().cast(),
        })
        .collect()
}

fn native_job(
    input: csep::Job,
    stream: &mut Stream,
    detail: &mut [u8; local::MAX_DIAGNOSTIC],
) -> (i32, u32) {
    let mut count = 0;
    let context = (stream as *mut Stream).cast();
    // All buffers and callback context live through the native call and are never retained.
    let status = unsafe {
        if native::nhspice_abi_version() != native::ABI_V1 {
            ABI_MISMATCH
        } else if native::nhspice_limit_worker_v1() != 0 {
            CONTAINMENT
        } else {
            match input {
                csep::Job::Time(input) => {
                    let (kind, step, stop) = input.analysis.fields();
                    native::nhspice_run_stream_v1(
                        input.netlist.as_ptr().cast(),
                        input.netlist.len() as u32,
                        input.output_node.as_ptr().cast(),
                        input.output_node.len() as u32,
                        kind,
                        step,
                        stop,
                        input.max_samples,
                        &mut count,
                        Some(point),
                        Some(cancelled),
                        context,
                        detail.as_mut_ptr().cast(),
                        detail.len() as u32,
                    )
                }
                csep::Job::Sweep { input, node } => {
                    let source = if input.source.is_empty() {
                        std::ptr::null()
                    } else {
                        input.source.as_ptr().cast()
                    };
                    native::nhspice_run_sweep_v1(
                        input.deck.as_ptr().cast(),
                        input.deck.len() as u32,
                        node.as_ptr().cast(),
                        node.len() as u32,
                        input.analysis,
                        source,
                        input.source.len() as u32,
                        input.start,
                        input.stop,
                        input.step,
                        input.ac_points,
                        input.max_samples,
                        &mut count,
                        Some(point),
                        Some(cancelled),
                        context,
                        detail.as_mut_ptr().cast(),
                        detail.len() as u32,
                    )
                }
                csep::Job::Channels { input, channels } => {
                    let descriptors = native_channels(&channels);
                    let source = if input.source.is_empty() {
                        std::ptr::null()
                    } else {
                        input.source.as_ptr().cast()
                    };
                    native::nhspice_run_channels_v1(
                        input.deck.as_ptr().cast(),
                        input.deck.len() as u32,
                        descriptors.as_ptr(),
                        descriptors.len() as u32,
                        input.analysis,
                        source,
                        input.source.len() as u32,
                        input.start,
                        input.stop,
                        input.step,
                        input.ac_points,
                        input.max_samples,
                        &mut count,
                        Some(row),
                        Some(cancelled),
                        context,
                        detail.as_mut_ptr().cast(),
                        detail.len() as u32,
                    )
                }
            }
        }
    };
    (status, count)
}

fn native_model_job(
    input: csep::ModelInput,
    assets: &ModelAssets,
    stream: &mut Stream,
    detail: &mut [u8; local::MAX_DIAGNOSTIC],
) -> (i32, u32, u32) {
    let (deck, models) = match assets.render(&input.deck, &input.placements) {
        Ok(prepared) => prepared,
        Err(error) => {
            let message = error.to_string();
            let bytes = message.as_bytes();
            let len = bytes.len().min(detail.len() - 1);
            detail[..len].copy_from_slice(&bytes[..len]);
            return (INVALID, 0, 0);
        }
    };
    let channels = native_channels(&input.channels);
    let events: Vec<_> = input
        .event_names
        .iter()
        .map(|name| native::EventChannel {
            name: name.as_ptr().cast(),
            name_size: name.len() as u32,
        })
        .collect();
    let request = native::ModelJob {
        deck: deck.as_ptr().cast(),
        deck_size: deck.len() as u32,
        channels: if channels.is_empty() {
            std::ptr::null()
        } else {
            channels.as_ptr()
        },
        channel_count: channels.len() as u32,
        analysis: input.analysis,
        source: std::ptr::null(),
        source_size: 0,
        start: 0.0,
        stop: input.stop,
        step: input.step,
        ac_points: 0,
        capacity: input.max_samples,
        models: models.as_ptr(),
        model_count: models.len() as u32,
        digital_module: if events.is_empty() {
            std::ptr::null()
        } else {
            assets.native_module().as_ptr()
        },
        events: if events.is_empty() {
            std::ptr::null()
        } else {
            events.as_ptr()
        },
        event_channels: events.len() as u32,
        event_capacity: input.max_events,
        row: (!channels.is_empty()).then_some(row),
        event: (!events.is_empty()).then_some(event),
        cancel: Some(cancelled),
        user: (stream as *mut Stream).cast(),
    };
    let mut rows = 0;
    let mut event_count = 0;
    // The profile and all arrays remain alive until the synchronous run returns.
    let status = unsafe {
        if native::nhspice_abi_version() != native::ABI_V1 {
            ABI_MISMATCH
        } else if native::nhspice_limit_worker_v1() != 0 {
            CONTAINMENT
        } else {
            native::nhspice_run_models_v1(
                &request,
                &mut rows,
                &mut event_count,
                detail.as_mut_ptr().cast(),
                detail.len() as u32,
            )
        }
    };
    (status, rows, event_count)
}

enum Job<'a> {
    Analog(csep::Job),
    Model(csep::ModelInput, &'a ModelAssets),
}

impl Job<'_> {
    fn stream_layout(&self) -> (u8, usize, bool, usize) {
        match self {
            Self::Analog(csep::Job::Time(_)) => (csep::CHUNK, 1, false, 0),
            Self::Analog(job @ csep::Job::Sweep { .. }) => {
                (csep::SWEEP_CHUNK, 1, job.allows_complex(), 0)
            }
            Self::Analog(job @ csep::Job::Channels { channels, .. }) => {
                (csep::CHANNEL_CHUNK, channels.len(), job.allows_complex(), 0)
            }
            Self::Model(input, _) => (
                csep::CHANNEL_CHUNK,
                input.channels.len(),
                false,
                input.event_names.len(),
            ),
        }
    }
}

pub fn serve(assets: Option<&ModelAssets>) -> io::Result<()> {
    let mut stdin = io::stdin().lock();
    let requested = csep::Frame::read(&mut stdin)?.hello()?;
    let mut capabilities = 0;
    if requested & csep::ANALOG != 0 {
        capabilities = requested & (csep::ANALOG | csep::SWEEP | csep::CHANNELS);
    }
    if let Some(assets) = assets {
        // This build probe has no callback or native state side effects.
        let enabled = unsafe { native::nhspice_model_features_v1() };
        if enabled & native::MODEL_XSPICE != 0 {
            capabilities |= requested & csep::DIGITAL;
            if capabilities & (csep::ANALOG | csep::DIGITAL) == (csep::ANALOG | csep::DIGITAL) {
                capabilities |= requested & csep::MIXED;
            }
        }
        if capabilities & csep::ANALOG != 0
            && enabled & native::MODEL_CIDER != 0
            && assets.has_numerical_model()
        {
            capabilities |= requested & csep::NUMERICAL;
        }
    }
    csep::Frame {
        kind: csep::HELLO_ACK,
        id: csep::JobId::CONNECTION,
        sequence: 0,
        payload: capabilities.to_le_bytes().to_vec(),
    }
    .write(&mut io::stdout().lock())?;
    if capabilities == 0 {
        return Ok(());
    }

    let job = csep::Frame::read(&mut stdin)?;
    let input = if job.kind == csep::MODEL_JOB {
        let assets = assets.ok_or_else(|| io::Error::other("model profile unavailable"))?;
        Job::Model(job.model_job(capabilities)?, assets)
    } else {
        Job::Analog(job.negotiated_job(capabilities)?)
    };
    let model_job = matches!(input, Job::Model(..));
    drop(stdin);
    let stop = Arc::new(AtomicI32::new(OK));
    let control = Arc::clone(&stop);
    let id = job.id;
    thread::Builder::new()
        .name("csep-control".to_owned())
        .spawn(move || {
            let mut input = io::stdin().lock();
            let mut first = [0];
            let reason = match input.read_exact(&mut first) {
                Ok(()) => match csep::Frame::read(&mut first.as_slice().chain(input)) {
                    Ok(cancel) if cancel.is_cancel(id) => CANCELLED,
                    _ => PROTOCOL,
                },
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => CANCELLED,
                Err(_) => PROTOCOL,
            };
            let _ = control.compare_exchange(OK, reason, Ordering::AcqRel, Ordering::Acquire);
        })?;
    let (tx, rx) = mpsc::sync_channel::<csep::Frame>(4);
    let writer = thread::Builder::new()
        .name("csep-writer".to_owned())
        .spawn(move || {
            let mut stdout = io::stdout().lock();
            for frame in rx {
                frame.write(&mut stdout)?;
            }
            Ok::<_, io::Error>(())
        })?;
    let mut stream = Stream::new(id, stop, tx, input.stream_layout());
    let mut detail = [0u8; local::MAX_DIAGNOSTIC];
    let (mut status, count, events) = match input {
        Job::Analog(input) => {
            let (status, count) = native_job(input, &mut stream, &mut detail);
            (status, count, 0)
        }
        Job::Model(input, assets) => native_model_job(input, assets, &mut stream, &mut detail),
    };
    if stream.outcome() == OK && stream.flush_events().is_err() {
        status = TIMEOUT;
    }
    if status == OK {
        if stream.flush().is_err() {
            status = TIMEOUT;
        } else if (count == 0 && events == 0)
            || stream.published != count
            || stream.events_published != events
        {
            status = NATIVE_ERROR;
        }
    }
    let stopped = stream.outcome();
    if stopped != OK {
        status = stopped;
    }
    let detail_length = detail
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(detail.len());
    let detail = String::from_utf8_lossy(&detail[..detail_length]);
    let mut utf8_limit = detail.len().min(local::MAX_DIAGNOSTIC);
    while !detail.is_char_boundary(utf8_limit) {
        utf8_limit -= 1;
    }
    let detail = &detail.as_bytes()[..utf8_limit];
    let terminal = if model_job {
        csep::model_terminal(
            id,
            stream.sequence,
            status,
            stream.published,
            stream.events_published,
            detail,
        )
    } else {
        csep::terminal(id, stream.sequence, status, stream.published, detail)
    };
    stream.push(terminal, true)?;
    drop(stream);
    let limit = Instant::now() + Duration::from_millis(250);
    while !writer.is_finished() {
        if Instant::now() >= limit {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "CSEP stdout did not drain",
            ));
        }
        thread::sleep(Duration::from_millis(2));
    }
    writer
        .join()
        .map_err(|_| io::Error::other("CSEP writer failed"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches_after_first_event_and_flushes_on_size_or_age() {
        let (tx, rx) = mpsc::sync_channel(8);
        let mut stream = Stream::new(
            csep::JobId {
                run: 1,
                generation: 1,
            },
            Arc::new(AtomicI32::new(OK)),
            tx,
            (csep::CHANNEL_CHUNK, 0, false, 1),
        );
        let now = Instant::now();
        let point = || csep::EventPoint {
            seconds: 0.0,
            channel: 0,
            state: 1,
            strength: 0,
        };
        stream.emit_event(point(), now).unwrap();
        let first = rx.try_recv().unwrap();
        assert_eq!(first.sequence, 0);
        for _ in 0..csep::CHUNK_SAMPLES {
            stream.emit_event(point(), now).unwrap();
        }
        let full = rx.try_recv().unwrap();
        assert_eq!(full.sequence, 1);
        assert_eq!(
            u32::from_le_bytes(full.payload[..4].try_into().unwrap()),
            64
        );
        stream.emit_event(point(), now).unwrap();
        stream.flush_due_events(now + EVENT_LATENCY).unwrap();
        let aged = rx.try_recv().unwrap();
        assert_eq!(aged.sequence, 2);
        assert_eq!(stream.events_published, 66);
        assert!(rx.try_recv().is_err());
    }
}
