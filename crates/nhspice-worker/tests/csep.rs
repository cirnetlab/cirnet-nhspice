use nhspice::{csep, local, Analysis, Request};
use std::{
    io::{self, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

struct Running {
    worker: Child,
    input: ChildStdin,
    output: ChildStdout,
}

impl Running {
    fn start() -> Self {
        let mut worker = Command::new(env!("CARGO_BIN_EXE_nhspice-worker"))
            .arg("--csep")
            .env("OMP_NUM_THREADS", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = worker.stdin.take().unwrap();
        let output = worker.stdout.take().unwrap();
        Self {
            worker,
            input,
            output,
        }
    }

    fn send(&mut self, kind: u8, id: csep::JobId, sequence: u32, payload: Vec<u8>) {
        csep::Frame {
            kind,
            id,
            sequence,
            payload,
        }
        .write(&mut self.input)
        .unwrap();
    }

    fn hello(&mut self, mask: u32) -> u32 {
        self.send(
            csep::HELLO,
            csep::JobId::CONNECTION,
            0,
            mask.to_le_bytes().to_vec(),
        );
        let ack = self.recv();
        assert_eq!(
            (ack.kind, ack.id, ack.sequence),
            (csep::HELLO_ACK, csep::JobId::CONNECTION, 0)
        );
        u32::from_le_bytes(ack.payload.try_into().unwrap())
    }

    fn recv(&mut self) -> csep::Frame {
        csep::Frame::read(&mut self.output).unwrap()
    }

    fn job(&mut self, request: Request<'_>) {
        let mut raw = Vec::new();
        local::write_request(&mut raw, request).unwrap();
        self.send(csep::JOB, ID, 0, raw.split_off(4));
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.worker.kill();
        let _ = self.worker.wait();
    }
}

const ID: csep::JobId = csep::JobId {
    run: 51,
    generation: 63,
};
const DIVIDER: &str = "V1 in 0 10\nR1 in out 2000\nR2 out 0 3000";

fn decode_terminal(frame: &csep::Frame, expected_sequence: u32) -> (i32, u32) {
    assert_eq!(
        (frame.kind, frame.id, frame.sequence),
        (csep::TERMINAL, ID, expected_sequence)
    );
    let status = i32::from_le_bytes(frame.payload[..4].try_into().unwrap());
    let count = u32::from_le_bytes(frame.payload[4..8].try_into().unwrap());
    (status, count)
}

#[test]
fn selected_analog_job_passes_and_emits_exact_terminal() {
    let mut running = Running::start();
    assert_eq!(
        running.hello(csep::CAPABILITIES & !(csep::SWEEP | csep::CHANNELS)),
        csep::ANALOG
    );
    running.job(Request {
        netlist: DIVIDER,
        output_node: "out",
        analysis: Analysis::OperatingPoint,
        max_samples: 100,
    });
    let point = running.recv();
    assert_eq!((point.kind, point.id, point.sequence), (csep::CHUNK, ID, 0));
    assert_eq!(point.payload.len(), 20);
    assert_eq!(&point.payload[..4], &1u32.to_le_bytes());
    assert_eq!(
        f64::from_le_bytes(point.payload[4..12].try_into().unwrap()),
        0.0
    );
    assert!((f64::from_le_bytes(point.payload[12..20].try_into().unwrap()) - 6.0).abs() < 1e-10);
    assert_eq!(decode_terminal(&running.recv(), 1), (0, 1));
    assert!(running.worker.wait().unwrap().success());
}

#[test]
fn missing_output_node_returns_invalid_without_streaming() {
    for (analysis, timing) in [(1, [0.0; 3]), (2, [0.0, 1e-5, 1e-6])] {
        let mut running = Running::start();
        let capabilities = csep::ANALOG | csep::CHANNELS;
        assert_eq!(running.hello(capabilities), capabilities);
        running.send(
            csep::CHANNEL_JOB,
            ID,
            0,
            channel_payload(DIVIDER, analysis, timing, "", 0, &[(1, "missing")]),
        );
        assert_eq!(decode_terminal(&running.recv(), 0), (1, 0));
        assert!(running.worker.wait().unwrap().success());
        assert_eq!(
            csep::Frame::read(&mut running.output).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
}

#[test]
fn disabled_digital_does_not_accept_job() {
    let mut running = Running::start();
    assert_eq!(running.hello(2), 0);
    assert!(running.worker.wait().unwrap().success());
}

#[test]
fn malformed_reserved_flags_end_connection() {
    let mut running = Running::start();
    let mut hello = Vec::new();
    csep::Frame {
        kind: csep::HELLO,
        id: csep::JobId::CONNECTION,
        sequence: 0,
        payload: csep::ANALOG.to_le_bytes().to_vec(),
    }
    .write(&mut hello)
    .unwrap();
    hello[7] = 1;
    running.input.write_all(&hello).unwrap();
    assert_eq!(
        csep::Frame::read(&mut running.output).unwrap_err().kind(),
        io::ErrorKind::UnexpectedEof
    );
    assert!(!running.worker.wait().unwrap().success());
}

fn long_transient_until_control(control_id: csep::JobId, want_status: i32) {
    let mut running = Running::start();
    assert_eq!(running.hello(csep::ANALOG), csep::ANALOG);
    running.job(Request {
        netlist: "V1 in 0 PULSE(0 1 0 1e-9 1e-9 0.01 0.02)\nR1 in out 1000\nC1 out 0 1e-6",
        output_node: "out",
        analysis: Analysis::Transient {
            step: 1e-7,
            stop: 0.006,
        },
        max_samples: 100_000,
    });
    let first = running.recv();
    assert_eq!((first.kind, first.id, first.sequence), (csep::CHUNK, ID, 0));
    assert_eq!(first.payload.len(), 4 + csep::CHUNK_SAMPLES * 16);
    // Stop after the first chunk, while independent stdin control can still be read.
    running.send(csep::CANCEL, control_id, 1, Vec::new());
    let mut sequence = 1;
    let mut count = csep::CHUNK_SAMPLES as u32;
    loop {
        let frame = running.recv();
        if frame.kind == csep::TERMINAL {
            assert_eq!(decode_terminal(&frame, sequence), (want_status, count));
            assert!(count < 60_000);
            break;
        }
        assert_eq!(
            (frame.kind, frame.id, frame.sequence),
            (csep::CHUNK, ID, sequence)
        );
        sequence += 1;
        count += u32::from_le_bytes(frame.payload[..4].try_into().unwrap());
    }
    assert!(running.worker.wait().unwrap().success());
}

#[test]
fn real_stream_can_be_cancelled_after_first_chunk() {
    long_transient_until_control(ID, 4);
}

#[test]
fn stale_generation_control_invalidates_provisional_stream() {
    long_transient_until_control(
        csep::JobId {
            run: ID.run,
            generation: ID.generation - 1,
        },
        9,
    );
}

fn sweep_payload(
    deck: &str,
    analysis: u32,
    source: &str,
    start: f64,
    stop: f64,
    step: f64,
    points: u32,
) -> Vec<u8> {
    let mut payload = Vec::new();
    for value in [deck.len() as u32, 3, 128, analysis] {
        payload.extend_from_slice(&value.to_le_bytes());
    }
    for value in [step, stop, start] {
        payload.extend_from_slice(&value.to_le_bytes());
    }
    payload.extend_from_slice(&(source.len() as u32).to_le_bytes());
    payload.extend_from_slice(&points.to_le_bytes());
    payload.extend_from_slice(deck.as_bytes());
    payload.extend_from_slice(b"out");
    payload.extend_from_slice(source.as_bytes());
    payload
}

fn run_sweep(payload: Vec<u8>, expected: u32) -> Vec<[f64; 3]> {
    let mut running = Running::start();
    let capabilities = csep::ANALOG | csep::SWEEP;
    assert_eq!(
        running.hello(csep::CAPABILITIES & !csep::CHANNELS),
        capabilities
    );
    running.send(csep::JOB, ID, 0, payload);
    let mut sequence = 0;
    let mut values = Vec::new();
    loop {
        let frame = running.recv();
        if frame.kind == csep::TERMINAL {
            assert_eq!(decode_terminal(&frame, sequence), (0, expected));
            assert_eq!(values.len(), expected as usize);
            assert!(running.worker.wait().unwrap().success());
            return values;
        }
        assert_eq!(
            (frame.kind, frame.id, frame.sequence),
            (csep::SWEEP_CHUNK, ID, sequence)
        );
        let count = u32::from_le_bytes(frame.payload[..4].try_into().unwrap()) as usize;
        assert!((1..=csep::CHUNK_SAMPLES).contains(&count));
        assert_eq!(frame.payload.len(), 4 + count * 24);
        for row in frame.payload[4..].chunks_exact(24) {
            values.push(std::array::from_fn(|column| {
                let start = column * 8;
                f64::from_le_bytes(row[start..start + 8].try_into().unwrap())
            }));
        }
        sequence += 1;
    }
}

#[test]
fn dc_and_linear_ac_preserve_their_axis_and_values() {
    let dc = run_sweep(sweep_payload(DIVIDER, 3, "V1", 0.0, 10.0, 2.0, 0), 6);
    for (index, [axis, real, imag]) in dc.into_iter().enumerate() {
        assert_eq!(axis, index as f64 * 2.0);
        assert!((real - axis * 0.6).abs() < 1e-12);
        assert_eq!(imag, 0.0);
    }

    let rc = "V1 in 0 0 AC 1\nR1 in out 1000\nC1 out 0 1e-6";
    let ac = run_sweep(sweep_payload(rc, 4, "", 10.0, 80.0, 0.0, 71), 71);
    for (index, [frequency, real, imag]) in ac.into_iter().enumerate() {
        assert_eq!(frequency, 10.0 + index as f64);
        let omega_rc = std::f64::consts::TAU * frequency * 0.001;
        let gain_sq = 1.0 / (1.0 + omega_rc * omega_rc);
        assert!((real - gain_sq).abs() < 1e-12);
        assert!((imag + omega_rc * gain_sq).abs() < 1e-12);
    }
}

#[test]
fn sweep_requires_analog_and_explicit_negotiation() {
    let mut sweep_only = Running::start();
    assert_eq!(sweep_only.hello(csep::SWEEP), 0);
    assert!(sweep_only.worker.wait().unwrap().success());

    let mut analog_only = Running::start();
    assert_eq!(analog_only.hello(csep::ANALOG), csep::ANALOG);
    analog_only.send(
        csep::JOB,
        ID,
        0,
        sweep_payload(DIVIDER, 3, "V1", 0.0, 10.0, 2.0, 0),
    );
    assert_eq!(
        csep::Frame::read(&mut analog_only.output)
            .unwrap_err()
            .kind(),
        io::ErrorKind::UnexpectedEof,
    );
    assert!(!analog_only.worker.wait().unwrap().success());
}

fn channel_payload(
    deck: &str,
    analysis: u32,
    [start, stop, step]: [f64; 3],
    source: &str,
    points: u32,
    channels: &[(u8, &str)],
) -> Vec<u8> {
    let mut payload = Vec::new();
    for value in [deck.len() as u32, channels.len() as u32, 128, analysis] {
        payload.extend_from_slice(&value.to_le_bytes());
    }
    for value in [step, stop, start] {
        payload.extend_from_slice(&value.to_le_bytes());
    }
    payload.extend_from_slice(&(source.len() as u32).to_le_bytes());
    payload.extend_from_slice(&points.to_le_bytes());
    payload.extend_from_slice(deck.as_bytes());
    payload.extend_from_slice(source.as_bytes());
    for &(kind, name) in channels {
        payload.extend_from_slice(&[kind, name.len() as u8]);
        payload.extend_from_slice(name.as_bytes());
    }
    payload
}

fn run_channels(
    requested: u32,
    payload: Vec<u8>,
    channel_count: usize,
    expected_rows: u32,
) -> Vec<Vec<f64>> {
    let mut running = Running::start();
    assert_eq!(running.hello(requested), requested);
    running.send(csep::CHANNEL_JOB, ID, 0, payload);
    let mut sequence = 0;
    let mut values = Vec::new();
    let width = 8 + 16 * channel_count;
    loop {
        let frame = running.recv();
        if frame.kind == csep::TERMINAL {
            assert_eq!(decode_terminal(&frame, sequence), (0, expected_rows));
            assert_eq!(values.len(), expected_rows as usize);
            assert!(running.worker.wait().unwrap().success());
            return values;
        }
        assert_eq!(
            (frame.kind, frame.id, frame.sequence),
            (csep::CHANNEL_CHUNK, ID, sequence)
        );
        let count = u32::from_le_bytes(frame.payload[..4].try_into().unwrap()) as usize;
        assert!((1..=csep::CHUNK_SAMPLES).contains(&count));
        assert_eq!(frame.payload.len(), 4 + count * width);
        for row in frame.payload[4..].chunks_exact(width) {
            values.push(
                row.chunks_exact(8)
                    .map(|value| f64::from_le_bytes(value.try_into().unwrap()))
                    .collect(),
            );
        }
        sequence += 1;
    }
}

#[test]
fn channel_operating_point_preserves_voltage_and_current_order() {
    let channels = [(1, "out"), (2, "V1"), (1, "in")];
    let payload = channel_payload(DIVIDER, 1, [0.0; 3], "", 0, &channels);
    let rows = run_channels(csep::ANALOG | csep::CHANNELS, payload, channels.len(), 1);
    let expected = [0.0, 6.0, 0.0, -0.002, 0.0, 10.0, 0.0];
    for (&actual, expected) in rows[0].iter().zip(expected) {
        assert!((actual - expected).abs() < 1e-12, "{actual} vs {expected}");
    }
}

#[test]
fn channel_dc_preserves_source_axis_and_branch_current() {
    let channels = [(2, "V1"), (1, "out")];
    let payload = channel_payload(DIVIDER, 3, [0.0, 10.0, 2.0], "V1", 0, &channels);
    let rows = run_channels(
        csep::ANALOG | csep::SWEEP | csep::CHANNELS,
        payload,
        channels.len(),
        6,
    );
    for (index, row) in rows.iter().enumerate() {
        let axis = index as f64 * 2.0;
        let expected = [axis, -axis / 5000.0, 0.0, axis * 0.6, 0.0];
        for (&actual, expected) in row.iter().zip(expected) {
            assert!((actual - expected).abs() < 1e-12, "{actual} vs {expected}");
        }
    }
}

#[test]
fn channel_ac_preserves_phase_for_voltage_and_branch_current() {
    let rc = "V1 in 0 0 AC 1\nR1 in out 1000\nC1 out 0 1e-6";
    let channels = [(1, "out"), (2, "V1")];
    let payload = channel_payload(rc, 4, [10.0, 80.0, 0.0], "", 71, &channels);
    let rows = run_channels(
        csep::ANALOG | csep::SWEEP | csep::CHANNELS,
        payload,
        channels.len(),
        71,
    );
    for (index, row) in rows.iter().enumerate() {
        let frequency = 10.0 + index as f64;
        let omega_rc = std::f64::consts::TAU * frequency * 0.001;
        let real = 1.0 / (1.0 + omega_rc * omega_rc);
        let imag = -omega_rc * real;
        let expected = [frequency, real, imag, (real - 1.0) / 1000.0, imag / 1000.0];
        for (&actual, expected) in row.iter().zip(expected) {
            assert!((actual - expected).abs() < 1e-12, "{actual} vs {expected}");
        }
    }
}

#[test]
fn channel_job_rejects_missing_capabilities_and_extra_descriptor_bytes() {
    let mut channels_only = Running::start();
    assert_eq!(channels_only.hello(csep::CHANNELS), 0);
    assert!(channels_only.worker.wait().unwrap().success());

    let channels = [(1, "out")];
    let op = channel_payload(DIVIDER, 1, [0.0; 3], "", 0, &channels);
    let dc = channel_payload(DIVIDER, 3, [0.0, 10.0, 2.0], "V1", 0, &channels);
    let mut malformed = op.clone();
    malformed.push(0);
    for (mask, payload) in [
        (csep::ANALOG, op),
        (csep::ANALOG | csep::CHANNELS, dc),
        (csep::ANALOG | csep::CHANNELS, malformed),
    ] {
        let mut worker = Running::start();
        assert_eq!(worker.hello(mask), mask);
        worker.send(csep::CHANNEL_JOB, ID, 0, payload);
        assert_eq!(
            csep::Frame::read(&mut worker.output).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert!(!worker.worker.wait().unwrap().success());
    }
}
