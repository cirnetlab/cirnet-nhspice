//! CSEP v1 wire layer. The canonical protocol is documented in docs/csep.md.
use crate::{local, Sample, MAX_DECK_BYTES, MAX_SAMPLES};
use std::io::{self, Read, Write};

pub const VERSION: u16 = 1;
pub const HELLO: u8 = 1;
pub const HELLO_ACK: u8 = 2;
pub const JOB: u8 = 3;
pub const CANCEL: u8 = 4;
pub const CHUNK: u8 = 5;
pub const TERMINAL: u8 = 6;
pub const SWEEP_CHUNK: u8 = 7;
pub const CHANNEL_JOB: u8 = 8;
pub const CHANNEL_CHUNK: u8 = 9;
pub const MODEL_JOB: u8 = 10;
pub const EVENT_CHUNK: u8 = 11;
pub const MODEL_TERMINAL: u8 = 12;
pub const ANALOG: u32 = 1;
pub const DIGITAL: u32 = 2;
pub const MIXED: u32 = 4;
pub const NUMERICAL: u32 = 8;
pub const SWEEP: u32 = 0x10;
pub const CHANNELS: u32 = 0x20;
pub const CAPABILITIES: u32 = 0x3f;
const DC: u32 = 3;
const AC: u32 = 4;
pub const MAX_PAYLOAD: usize = 1024 * 1024;
pub const CHUNK_SAMPLES: usize = 64;
pub const MAX_CHANNELS: usize = 16;
pub const MAX_EVENT_CHANNELS: usize = 16;
pub const MAX_EVENTS: u32 = 100_000;
pub const MAX_MODEL_SLOTS: u8 = 16;
pub const CIDER_MODEL_SLOT: u8 = 8;
const MAX_PLACEMENTS: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobId {
    pub run: u64,
    pub generation: u64,
}

impl JobId {
    pub const CONNECTION: Self = Self {
        run: 0,
        generation: 0,
    };

    pub fn is_job(self) -> bool {
        self.run != 0 && self.generation != 0
    }
}

pub enum Job {
    Time(local::Input),
    Sweep {
        input: AnalogInput,
        node: String,
    },
    Channels {
        input: AnalogInput,
        channels: Vec<Channel>,
    },
}

pub struct Channel {
    pub kind: u8,
    pub name: String,
}

pub struct ModelInput {
    pub deck: String,
    pub channels: Vec<Channel>,
    pub event_names: Vec<String>,
    pub placements: Vec<Placement>,
    pub analysis: u32,
    pub max_samples: u32,
    pub max_events: u32,
    pub step: f64,
    pub stop: f64,
}

pub struct Placement {
    pub model: u8,
    pub nodes: Vec<u16>,
}

pub struct EventPoint {
    pub seconds: f64,
    pub channel: u8,
    pub state: u8,
    pub strength: u8,
}

pub struct AnalogInput {
    pub deck: String,
    pub source: String,
    pub analysis: u32,
    pub step: f64,
    pub start: f64,
    pub stop: f64,
    pub ac_points: u32,
    pub max_samples: u32,
}

impl Job {
    pub fn allows_complex(&self) -> bool {
        match self {
            Self::Time(_) => false,
            Self::Sweep { input, .. } | Self::Channels { input, .. } => input.analysis == AC,
        }
    }
}

#[derive(Debug)]
pub struct Frame {
    pub kind: u8,
    pub id: JobId,
    pub sequence: u32,
    pub payload: Vec<u8>,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid CSEP v1 frame")
}

fn read_channels(payload: &mut &[u8], count: usize) -> io::Result<Vec<Channel>> {
    let mut channels = Vec::with_capacity(count);
    for _ in 0..count {
        let mut descriptor = [0; 2];
        payload.read_exact(&mut descriptor)?;
        let [kind, name_size] = descriptor;
        if !matches!(kind, 1 | 2) || !(1..=63).contains(&name_size) {
            return Err(invalid());
        }
        let name = local::read_string(payload, usize::from(name_size))?;
        if !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            || (kind == 2 && (name.len() < 2 || !name.starts_with(['V', 'v', 'L', 'l'])))
        {
            return Err(invalid());
        }
        channels.push(Channel { kind, name });
    }
    Ok(channels)
}

impl Frame {
    pub fn read(input: &mut impl Read) -> io::Result<Self> {
        let mut header = [0u8; 32];
        input.read_exact(&mut header)?;
        if header[..4] != *b"CSEP"
            || u16::from_le_bytes([header[4], header[5]]) != VERSION
            || !(HELLO..=MODEL_TERMINAL).contains(&header[6])
            || header[7] != 0
        {
            return Err(invalid());
        }
        let id = JobId {
            run: u64::from_le_bytes(header[8..16].try_into().map_err(|_| invalid())?),
            generation: u64::from_le_bytes(header[16..24].try_into().map_err(|_| invalid())?),
        };
        let sequence = u32::from_le_bytes(header[24..28].try_into().map_err(|_| invalid())?);
        let size = u32::from_le_bytes(header[28..32].try_into().map_err(|_| invalid())?) as usize;
        if size > MAX_PAYLOAD {
            return Err(invalid());
        }
        let mut payload = vec![0; size];
        input.read_exact(&mut payload)?;
        Ok(Self {
            kind: header[6],
            id,
            sequence,
            payload,
        })
    }

    pub fn write(&self, output: &mut impl Write) -> io::Result<()> {
        if !(HELLO..=MODEL_TERMINAL).contains(&self.kind) || self.payload.len() > MAX_PAYLOAD {
            return Err(invalid());
        }
        let mut header = [0u8; 32];
        header[..4].copy_from_slice(b"CSEP");
        header[4..6].copy_from_slice(&VERSION.to_le_bytes());
        header[6] = self.kind;
        header[8..16].copy_from_slice(&self.id.run.to_le_bytes());
        header[16..24].copy_from_slice(&self.id.generation.to_le_bytes());
        header[24..28].copy_from_slice(&self.sequence.to_le_bytes());
        header[28..32].copy_from_slice(&(self.payload.len() as u32).to_le_bytes());
        output.write_all(&header)?;
        output.write_all(&self.payload)?;
        output.flush()
    }

    pub fn hello(&self) -> io::Result<u32> {
        if self.kind != HELLO || self.id != JobId::CONNECTION || self.sequence != 0 {
            return Err(invalid());
        }
        let mask = u32::from_le_bytes(self.payload.as_slice().try_into().map_err(|_| invalid())?);
        if mask == 0 || (mask & !CAPABILITIES) != 0 {
            return Err(invalid());
        }
        Ok(mask)
    }

    pub fn job(&self) -> io::Result<local::Input> {
        if self.kind != JOB
            || !self.id.is_job()
            || self.sequence != 0
            || self.payload.get(32..).is_none_or(|text| !text.is_ascii())
        {
            return Err(invalid());
        }
        let mut payload = self.payload.as_slice();
        let input = local::read_job_fields(&mut payload)?;
        if !payload.is_empty() {
            return Err(invalid());
        }
        Ok(input)
    }

    pub fn negotiated_job(&self, capabilities: u32) -> io::Result<Job> {
        let mut payload = self.payload.as_slice();
        if !matches!(self.kind, JOB | CHANNEL_JOB)
            || !self.id.is_job()
            || self.sequence != 0
            || capabilities & ANALOG == 0
            || (self.kind == CHANNEL_JOB && capabilities & CHANNELS == 0)
        {
            return Err(invalid());
        }
        let deck = local::read_u32(&mut payload)? as usize;
        let observations = local::read_u32(&mut payload)? as usize;
        let max_samples = local::read_u32(&mut payload)?;
        let analysis = local::read_u32(&mut payload)?;
        if self.kind == JOB && analysis < DC {
            return self.job().map(Job::Time);
        }
        if analysis >= DC && capabilities & SWEEP == 0 {
            return Err(invalid());
        }
        let step = local::read_f64(&mut payload)?;
        let stop = local::read_f64(&mut payload)?;
        let start = local::read_f64(&mut payload)?;
        let source = local::read_u32(&mut payload)? as usize;
        let ac_points = local::read_u32(&mut payload)?;
        let valid_analysis = match analysis {
            1 | 2 => start == 0.0 && source == 0 && ac_points == 0,
            DC => (2..=63).contains(&source) && ac_points == 0,
            AC => source == 0,
            _ => false,
        };
        if !valid_analysis
            || !(1..=MAX_DECK_BYTES).contains(&deck)
            || !(1..=MAX_SAMPLES).contains(&max_samples)
            || !payload.is_ascii()
        {
            return Err(invalid());
        }
        let mut input = AnalogInput {
            deck: local::read_string(&mut payload, deck)?,
            source: String::new(),
            analysis,
            step,
            start,
            stop,
            ac_points,
            max_samples,
        };
        if self.kind == JOB {
            if !(1..=63).contains(&observations) || payload.len() != observations + source {
                return Err(invalid());
            }
            let node = local::read_string(&mut payload, observations)?;
            input.source = local::read_string(&mut payload, source)?;
            return Ok(Job::Sweep { input, node });
        }

        if !(1..=MAX_CHANNELS).contains(&observations) {
            return Err(invalid());
        }
        input.source = local::read_string(&mut payload, source)?;
        let channels = read_channels(&mut payload, observations)?;
        if !payload.is_empty() {
            return Err(invalid());
        }
        Ok(Job::Channels { input, channels })
    }

    pub fn model_job(&self, capabilities: u32) -> io::Result<ModelInput> {
        if self.kind != MODEL_JOB || !self.id.is_job() || self.sequence != 0 {
            return Err(invalid());
        }
        let mut payload = self.payload.as_slice();
        let deck_size = local::read_u32(&mut payload)? as usize;
        let max_samples = local::read_u32(&mut payload)?;
        let max_events = local::read_u32(&mut payload)?;
        let mut counts = [0; 4];
        payload.read_exact(&mut counts)?;
        let [observations, event_channels, placements, profile] = counts.map(usize::from);
        let step = local::read_f64(&mut payload)?;
        let stop = local::read_f64(&mut payload)?;
        if deck_size > MAX_DECK_BYTES
            || observations > MAX_CHANNELS
            || event_channels > MAX_EVENT_CHANNELS
            || !(1..=MAX_PLACEMENTS).contains(&placements)
            || !(1..=MAX_SAMPLES).contains(&max_samples)
            || max_events > MAX_EVENTS
        {
            return Err(invalid());
        }
        let analysis = match profile {
            0 => {
                let capability = if observations == 0 { DIGITAL } else { MIXED };
                if capabilities & capability == 0
                    || event_channels == 0
                    || max_events == 0
                    || !step.is_finite()
                    || !stop.is_finite()
                    || step < 1e-15
                    || stop < step
                    || stop > 10.0
                {
                    return Err(invalid());
                }
                2
            }
            1 if capabilities & (ANALOG | NUMERICAL) == (ANALOG | NUMERICAL)
                && observations != 0
                && event_channels == 0
                && max_events == 0
                && step == 0.0
                && stop == 0.0 =>
            {
                1
            }
            _ => return Err(invalid()),
        };
        let deck = local::read_string(&mut payload, deck_size)?;
        if !deck
            .bytes()
            .all(|byte| matches!(byte, b' '..=b'~' | b'\r' | b'\n' | b'\t'))
            || deck
                .lines()
                .any(|line| line.trim_start().starts_with(['X', 'x']))
        {
            return Err(invalid());
        }
        let channels = read_channels(&mut payload, observations)?;
        let mut event_names: Vec<String> = Vec::with_capacity(event_channels);
        for _ in 0..event_channels {
            let mut length = [0; 1];
            payload.read_exact(&mut length)?;
            if !(1..=127).contains(&length[0]) {
                return Err(invalid());
            }
            let name = local::read_string(&mut payload, usize::from(length[0]))?;
            if !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.:".contains(&byte))
                || event_names
                    .iter()
                    .any(|other| name.eq_ignore_ascii_case(other))
            {
                return Err(invalid());
            }
            event_names.push(name);
        }

        let mut models = Vec::with_capacity(placements);
        for _ in 0..placements {
            let mut descriptor = [0; 2];
            payload.read_exact(&mut descriptor)?;
            let [model, pin_count] = descriptor;
            if !(1..=MAX_MODEL_SLOTS).contains(&model)
                || !(1..=MAX_CHANNELS).contains(&usize::from(pin_count))
                || (model == CIDER_MODEL_SLOT) != (profile == 1)
            {
                return Err(invalid());
            }
            let mut nodes = Vec::with_capacity(usize::from(pin_count));
            for _ in 0..pin_count {
                let mut number = [0; 2];
                payload.read_exact(&mut number)?;
                nodes.push(u16::from_le_bytes(number));
            }
            models.push(Placement { model, nodes });
        }
        if !payload.is_empty() {
            return Err(invalid());
        }
        Ok(ModelInput {
            deck,
            channels,
            event_names,
            placements: models,
            analysis,
            max_samples,
            max_events,
            step,
            stop,
        })
    }

    pub fn is_cancel(&self, id: JobId) -> bool {
        self.kind == CANCEL && self.id == id && self.sequence == 1 && self.payload.is_empty()
    }
}

pub fn chunk(id: JobId, sequence: u32, points: &[Sample]) -> Frame {
    let mut payload = Vec::with_capacity(4 + 16 * points.len());
    payload.extend_from_slice(&(points.len() as u32).to_le_bytes());
    for point in points {
        payload.extend_from_slice(&point.seconds.to_le_bytes());
        payload.extend_from_slice(&point.volts.to_le_bytes());
    }
    Frame {
        kind: CHUNK,
        id,
        sequence,
        payload,
    }
}

pub fn stream_chunk(id: JobId, sequence: u32, kind: u8, rows: u32, values: &[f64]) -> Frame {
    let mut payload = Vec::with_capacity(4 + std::mem::size_of_val(values));
    payload.extend_from_slice(&rows.to_le_bytes());
    for value in values {
        payload.extend_from_slice(&value.to_le_bytes());
    }
    Frame {
        kind,
        id,
        sequence,
        payload,
    }
}

pub fn terminal(id: JobId, sequence: u32, status: i32, count: u32, diagnostic: &[u8]) -> Frame {
    let mut payload = Vec::with_capacity(8 + diagnostic.len());
    payload.extend_from_slice(&status.to_le_bytes());
    payload.extend_from_slice(&count.to_le_bytes());
    payload.extend_from_slice(diagnostic);
    Frame {
        kind: TERMINAL,
        id,
        sequence,
        payload,
    }
}

pub fn event_chunk(id: JobId, sequence: u32, points: &[EventPoint]) -> Frame {
    let mut payload = Vec::with_capacity(4 + 12 * points.len());
    payload.extend_from_slice(&(points.len() as u32).to_le_bytes());
    for point in points {
        payload.extend_from_slice(&point.seconds.to_le_bytes());
        payload.extend_from_slice(&[point.channel, point.state, point.strength, 0]);
    }
    Frame {
        kind: EVENT_CHUNK,
        id,
        sequence,
        payload,
    }
}

pub fn model_terminal(
    id: JobId,
    sequence: u32,
    status: i32,
    rows: u32,
    events: u32,
    diagnostic: &[u8],
) -> Frame {
    let mut payload = Vec::with_capacity(12 + diagnostic.len());
    payload.extend_from_slice(&status.to_le_bytes());
    payload.extend_from_slice(&rows.to_le_bytes());
    payload.extend_from_slice(&events.to_le_bytes());
    payload.extend_from_slice(diagnostic);
    Frame {
        kind: MODEL_TERMINAL,
        id,
        sequence,
        payload,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODEL_ID: JobId = JobId {
        run: 7,
        generation: 9,
    };

    fn model_frame(mixed: bool) -> Frame {
        let deck = b"Vdd n9 0 5";
        let mut payload = Vec::new();
        for value in [deck.len() as u32, 900, 32] {
            payload.extend_from_slice(&value.to_le_bytes());
        }
        payload.extend_from_slice(&[u8::from(mixed), 1, 1, 0]);
        payload.extend_from_slice(&1e-9f64.to_le_bytes());
        payload.extend_from_slice(&120e-9f64.to_le_bytes());
        payload.extend_from_slice(deck);
        if mixed {
            payload.extend_from_slice(b"\x01\x02n6");
        }
        payload.extend_from_slice(b"\x08x1.x1.dy\x01\x0e");
        for node in [1u16, 2, 6, 0, 0, 7, 0, 8, 0, 0, 10, 0, 0, 9] {
            payload.extend_from_slice(&node.to_le_bytes());
        }
        Frame {
            kind: MODEL_JOB,
            id: MODEL_ID,
            sequence: 0,
            payload,
        }
    }

    #[test]
    fn model_job_decodes_ordered_placements_and_observations() {
        let frame = model_frame(true);
        let mut bytes = Vec::new();
        frame.write(&mut bytes).unwrap();
        let decoded = Frame::read(&mut bytes.as_slice())
            .unwrap()
            .model_job(MIXED)
            .unwrap();
        assert_eq!(decoded.deck, "Vdd n9 0 5");
        assert_eq!(decoded.channels[0].name, "n6");
        assert_eq!(decoded.channels[0].kind, 1);
        assert_eq!(decoded.analysis, 2);
        assert_eq!(decoded.event_names, ["x1.x1.dy"]);
        assert_eq!(decoded.placements[0].model, 1);
        assert_eq!(
            decoded.placements[0].nodes,
            [1u16, 2, 6, 0, 0, 7, 0, 8, 0, 0, 10, 0, 0, 9]
        );
        assert_eq!(
            (
                decoded.max_samples,
                decoded.max_events,
                decoded.step,
                decoded.stop
            ),
            (900, 32, 1e-9, 120e-9)
        );
        assert!(frame.model_job(DIGITAL).is_err());
        let digital = model_frame(false);
        assert!(digital.model_job(DIGITAL).unwrap().channels.is_empty());
        assert!(digital.model_job(MIXED).is_err());
    }

    #[test]
    fn model_job_rejects_bad_reserved_count_placement_and_length() {
        for (offset, value) in [(12, 17), (13, 0), (14, 0), (15, 1), (51, 17), (52, 0)] {
            let mut frame = model_frame(false);
            frame.payload[offset] = value;
            assert!(frame.model_job(DIGITAL).is_err(), "offset {offset}");
        }
        let mut truncated = model_frame(false);
        truncated.payload.pop();
        assert!(truncated.model_job(DIGITAL).is_err());
        let mut trailing = model_frame(false);
        trailing.payload.push(0);
        assert!(trailing.model_job(DIGITAL).is_err());
    }

    #[test]
    fn cider_model_job_requires_profile_capabilities_and_analog_channels() {
        let mut frame = model_frame(true);
        frame.payload[8..12].copy_from_slice(&0u32.to_le_bytes());
        frame.payload[13] = 0;
        frame.payload[15] = 1;
        frame.payload[16..32].fill(0);
        frame.payload.truncate(46);
        frame.payload.extend_from_slice(b"\x08\x02\x09\x00\x00\x00");
        let decoded = frame.model_job(ANALOG | NUMERICAL).unwrap();
        assert_eq!(decoded.analysis, 1);
        assert_eq!(decoded.channels[0].name, "n6");
        assert!(decoded.event_names.is_empty());
        assert_eq!(decoded.placements[0].model, 8);
        assert_eq!(decoded.placements[0].nodes, [9, 0]);
        assert!(frame.model_job(NUMERICAL).is_err());
        frame.payload[46] = 1;
        assert!(frame.model_job(ANALOG | NUMERICAL).is_err());
    }

    #[test]
    fn event_and_model_terminal_payloads_are_little_endian() {
        let chunk = event_chunk(
            MODEL_ID,
            4,
            &[EventPoint {
                seconds: 1.0,
                channel: 7,
                state: 2,
                strength: 1,
            }],
        );
        assert_eq!(
            (chunk.kind, chunk.id, chunk.sequence),
            (EVENT_CHUNK, MODEL_ID, 4)
        );
        assert_eq!(
            chunk.payload,
            *b"\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\xf0\x3f\x07\x02\x01\x00"
        );
        let terminal = model_terminal(MODEL_ID, 5, 4, 12, 3, b"stop");
        assert_eq!(
            (terminal.kind, terminal.id, terminal.sequence),
            (MODEL_TERMINAL, MODEL_ID, 5)
        );
        assert_eq!(
            terminal.payload,
            *b"\x04\x00\x00\x00\x0c\x00\x00\x00\x03\x00\x00\x00stop"
        );
    }

    #[test]
    fn hello_golden_and_version_rejection() {
        let golden = *b"CSEP\x01\x00\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x04\x00\x00\x00\x01\x00\x00\x00";
        let frame = Frame::read(&mut golden.as_slice()).unwrap();
        assert_eq!(frame.hello().unwrap(), ANALOG);
        let mut encoded = Vec::new();
        frame.write(&mut encoded).unwrap();
        assert_eq!(encoded, golden);
        encoded[4] = 2;
        assert!(Frame::read(&mut encoded.as_slice()).is_err());
        let mut oversized = golden;
        oversized[28..32].copy_from_slice(&((MAX_PAYLOAD + 1) as u32).to_le_bytes());
        assert!(Frame::read(&mut oversized.as_slice()).is_err());
    }
}
