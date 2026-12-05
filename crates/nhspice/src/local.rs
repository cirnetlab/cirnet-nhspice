//! Standalone client/worker pipe format. This format is private to matching builds.

use crate::{Analysis, Request, Sample, MAX_DECK_BYTES, MAX_SAMPLES};
use std::io::{self, Read, Write};

pub const MAX_DIAGNOSTIC: usize = 1024;
pub const MAX_RESPONSE: u64 = 12 + MAX_DIAGNOSTIC as u64 + 16 * MAX_SAMPLES as u64;
const REQUEST: [u8; 4] = *b"NHA1";
const RESPONSE: [u8; 4] = *b"NHR1";

pub struct Input {
    pub netlist: String,
    pub output_node: String,
    pub analysis: Analysis,
    pub max_samples: u32,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid NHSPICE local message")
}

fn bytes<const N: usize>(input: &mut impl Read) -> io::Result<[u8; N]> {
    let mut data = [0; N];
    input.read_exact(&mut data)?;
    Ok(data)
}
pub(crate) fn read_u32(input: &mut impl Read) -> io::Result<u32> {
    Ok(u32::from_le_bytes(bytes(input)?))
}
pub(crate) fn read_f64(input: &mut impl Read) -> io::Result<f64> {
    Ok(f64::from_le_bytes(bytes(input)?))
}
pub(crate) fn read_string(input: &mut impl Read, size: usize) -> io::Result<String> {
    let mut buffer = vec![0; size];
    input.read_exact(&mut buffer)?;
    String::from_utf8(buffer).map_err(|_| invalid())
}

pub fn write_request(output: &mut impl Write, request: Request<'_>) -> io::Result<()> {
    let (analysis, step, stop) = request.analysis.fields();
    output.write_all(&REQUEST)?;
    for value in [
        request.netlist.len() as u32,
        request.output_node.len() as u32,
        request.max_samples,
        analysis,
    ] {
        output.write_all(&value.to_le_bytes())?;
    }
    output.write_all(&step.to_le_bytes())?;
    output.write_all(&stop.to_le_bytes())?;
    output.write_all(request.netlist.as_bytes())?;
    output.write_all(request.output_node.as_bytes())?;
    output.flush()
}

pub fn read_request(input: &mut impl Read) -> io::Result<Input> {
    if bytes::<4>(input)? != REQUEST {
        return Err(invalid());
    }
    read_job_fields(input)
}

pub(crate) fn read_job_fields(input: &mut impl Read) -> io::Result<Input> {
    let deck = read_u32(input)? as usize;
    let node = read_u32(input)? as usize;
    let max_samples = read_u32(input)?;
    let kind = read_u32(input)?;
    let step = read_f64(input)?;
    let stop = read_f64(input)?;
    if !(1..=MAX_DECK_BYTES).contains(&deck)
        || !(1..=63).contains(&node)
        || !(1..=MAX_SAMPLES).contains(&max_samples)
    {
        return Err(invalid());
    }
    let analysis = match kind {
        1 if step == 0.0 && stop == 0.0 => Analysis::OperatingPoint,
        2 => Analysis::Transient { step, stop },
        _ => return Err(invalid()),
    };
    Ok(Input {
        netlist: read_string(input, deck)?,
        output_node: read_string(input, node)?,
        analysis,
        max_samples,
    })
}

pub fn write_response(
    output: &mut impl Write,
    status: i32,
    detail: &[u8],
    points: &[Sample],
) -> io::Result<()> {
    output.write_all(&RESPONSE)?;
    output.write_all(&status.to_le_bytes())?;
    let size = if status == 0 {
        points.len()
    } else {
        detail.len()
    };
    output.write_all(&(size as u32).to_le_bytes())?;
    if status == 0 {
        for point in points {
            output.write_all(&point.seconds.to_le_bytes())?;
            output.write_all(&point.volts.to_le_bytes())?;
        }
    } else {
        output.write_all(detail)?;
    }
    output.flush()
}

pub fn read_response(data: &[u8], capacity: u32) -> io::Result<Result<Vec<Sample>, crate::Error>> {
    let mut input = data;
    if bytes::<4>(&mut input)? != RESPONSE {
        return Err(invalid());
    }
    let status = i32::from_le_bytes(bytes(&mut input)?);
    let len = read_u32(&mut input)? as usize;
    if status == 0 && len > 0 && len <= capacity as usize && input.len() == len * 16 {
        let mut points = Vec::with_capacity(len);
        for _ in 0..len {
            let seconds = read_f64(&mut input)?;
            let volts = read_f64(&mut input)?;
            if !seconds.is_finite() || !volts.is_finite() {
                return Err(invalid());
            }
            points.push(Sample { seconds, volts });
        }
        return Ok(Ok(points));
    }
    if status != 0 && len <= MAX_DIAGNOSTIC && input.len() == len {
        let detail = String::from_utf8_lossy(input).into_owned();
        return Ok(Err(match status {
            1 => crate::Error::InvalidArgument,
            2 => crate::Error::Unsupported(detail),
            3 => crate::Error::Limit,
            4 => crate::Error::Cancelled,
            5 => crate::Error::Native(detail),
            6 => crate::Error::ProcessUsed,
            7 => crate::Error::AbiMismatch,
            8 => crate::Error::Containment,
            _ => return Err(invalid()),
        }));
    }
    Err(invalid())
}
