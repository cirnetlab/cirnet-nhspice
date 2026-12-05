use nhspice::{Analysis, Request, Session, Worker, MAX_DECK_BYTES, MAX_SAMPLES};
use std::{
    error::Error,
    fs::File,
    io::{self, Read, Write},
    path::PathBuf,
    sync::atomic::AtomicBool,
    time::Duration,
};

const USAGE: &str =
    "usage: nhspice <netlist> <output-node> op | tran <step-seconds> <stop-seconds>";

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let file = args.next().ok_or(USAGE)?;
    let node = args
        .next()
        .and_then(|value| value.into_string().ok())
        .ok_or(USAGE)?;
    let analysis = match args
        .next()
        .and_then(|arg| arg.into_string().ok())
        .as_deref()
    {
        Some("op") => Analysis::OperatingPoint,
        Some("tran") => {
            let mut seconds = || -> Result<f64, Box<dyn Error>> {
                Ok(args
                    .next()
                    .and_then(|arg| arg.into_string().ok())
                    .ok_or(USAGE)?
                    .parse()?)
            };
            Analysis::Transient {
                step: seconds()?,
                stop: seconds()?,
            }
        }
        _ => return Err(USAGE.into()),
    };
    if args.next().is_some() {
        return Err(USAGE.into());
    }

    let mut data = String::new();
    File::open(PathBuf::from(file))?
        .take(MAX_DECK_BYTES as u64 + 1)
        .read_to_string(&mut data)?;
    let worker_path = std::env::current_exe()?
        .with_file_name(format!("nhspice-worker{}", std::env::consts::EXE_SUFFIX));
    let worker = Worker::new(worker_path)?;
    let mut session = Session::new(&worker, Duration::from_secs(30));
    let points = session.run(
        Request {
            netlist: &data,
            output_node: &node,
            analysis,
            max_samples: MAX_SAMPLES,
        },
        &AtomicBool::new(false),
    )?;
    let mut output = io::BufWriter::new(io::stdout().lock());
    writeln!(output, "seconds,volts")?;
    for point in points {
        writeln!(output, "{:.17e},{:.17e}", point.seconds, point.volts)?;
    }
    output.flush()?;
    Ok(())
}
