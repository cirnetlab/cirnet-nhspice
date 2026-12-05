//! Typed standalone NHSPICE client. Each admitted job runs in a new process.

#[doc(hidden)]
pub mod local;

use std::{
    fmt,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

pub const MAX_DECK_BYTES: usize = 65_536;
pub const MAX_SAMPLES: u32 = 100_000;

#[derive(Debug, Clone, Copy)]
pub enum Analysis {
    OperatingPoint,
    Transient { step: f64, stop: f64 },
}

impl Analysis {
    #[doc(hidden)]
    pub fn fields(self) -> (u32, f64, f64) {
        match self {
            Self::OperatingPoint => (1, 0.0, 0.0),
            Self::Transient { step, stop } => (2, step, stop),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    pub netlist: &'a str,
    pub output_node: &'a str,
    pub analysis: Analysis,
    pub max_samples: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct Sample {
    pub seconds: f64,
    pub volts: f64,
}

#[derive(Debug)]
pub enum Error {
    InvalidArgument,
    Unsupported(String),
    Limit,
    Cancelled,
    Timeout,
    Native(String),
    ProcessUsed,
    AbiMismatch,
    Containment,
    WorkerExited(std::process::ExitStatus),
    Io(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidArgument => output.write_str("invalid simulation input"),
            Self::Unsupported(detail) => write!(output, "unsupported simulation input {detail}"),
            Self::Limit => output.write_str("simulation limit reached"),
            Self::Cancelled => output.write_str("simulation cancelled"),
            Self::Timeout => output.write_str("simulation timed out"),
            Self::Native(detail) => write!(output, "native engine error {detail}"),
            Self::ProcessUsed => output.write_str("native process already used"),
            Self::AbiMismatch => output.write_str("NHSPICE ABI version mismatch"),
            Self::Containment => output.write_str("worker resource limits could not be applied"),
            Self::WorkerExited(status) => write!(output, "worker exited with {status}"),
            Self::Io(error) => write!(output, "worker I/O: {error}"),
        }
    }
}

impl std::error::Error for Error {}
impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub struct Worker(PathBuf);

impl Worker {
    pub fn new(path: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self(path.as_ref().canonicalize()?))
    }
}

pub struct Session<'a> {
    worker: &'a Worker,
    timeout: Duration,
}

impl<'a> Session<'a> {
    pub fn new(worker: &'a Worker, timeout: Duration) -> Self {
        Self { worker, timeout }
    }

    pub fn run(&mut self, request: Request<'_>, stop: &AtomicBool) -> Result<Vec<Sample>, Error> {
        const GRACE: Duration = Duration::from_millis(100);
        const POLL: Duration = Duration::from_millis(5);
        if stop.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        if self.timeout.is_zero()
            || !(1..=63).contains(&request.output_node.len())
            || request.netlist.is_empty()
            || request.max_samples == 0
        {
            return Err(Error::InvalidArgument);
        }
        if request.netlist.len() > MAX_DECK_BYTES || request.max_samples > MAX_SAMPLES {
            return Err(Error::Limit);
        }
        if let Analysis::Transient { step, stop } = request.analysis {
            if !step.is_finite() || !stop.is_finite() || step < 1e-15 || stop < step || stop > 10.0
            {
                return Err(Error::InvalidArgument);
            }
            if stop / step > f64::from(MAX_SAMPLES) {
                return Err(Error::Limit);
            }
        }

        let mut message =
            Vec::with_capacity(request.netlist.len() + request.output_node.len() + 36);
        local::write_request(&mut message, request)?;
        let mut child = Command::new(&self.worker.0)
            .arg("--standalone-job")
            .env("OMP_NUM_THREADS", "1")
            .env("OMP_THREAD_LIMIT", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let mut input = child.stdin.take().expect("child stdin is piped");
        let output = child.stdout.take().expect("child stdout is piped");
        let (cancel_tx, cancel_rx) = mpsc::channel();
        let writer = thread::spawn(move || -> io::Result<()> {
            input.write_all(&message)?;
            if cancel_rx.recv().is_ok() {
                let _ = input.write_all(&[1]);
            }
            Ok(())
        });
        let reader = thread::spawn(move || -> io::Result<Vec<u8>> {
            let mut data = Vec::new();
            output
                .take(local::MAX_RESPONSE + 1)
                .read_to_end(&mut data)?;
            if data.len() as u64 > local::MAX_RESPONSE {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "worker response too large",
                ));
            }
            Ok(data)
        });
        let start = Instant::now();
        let mut grace = None;
        let mut stopped = None;
        let exit = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Err(error) => {
                    terminate(&mut child)?;
                    break Err(error);
                }
                Ok(None) => {}
            }
            if grace.is_none() {
                let reason = if stop.load(Ordering::Acquire) {
                    Some(Error::Cancelled)
                } else if start.elapsed() >= self.timeout {
                    Some(Error::Timeout)
                } else {
                    None
                };
                if let Some(reason) = reason {
                    let _ = cancel_tx.send(());
                    stopped = Some(reason);
                    grace = Some(Instant::now());
                }
            } else if grace.is_some_and(|since| since.elapsed() >= GRACE) {
                break terminate(&mut child);
            }
            thread::sleep(POLL);
        };
        drop(cancel_tx);
        let sent = writer
            .join()
            .map_err(|_| io::Error::other("worker writer panicked"))?;
        let received = reader
            .join()
            .map_err(|_| io::Error::other("worker reader panicked"))?;
        let status = exit?;
        if let Some(reason) = stopped {
            return Err(reason);
        }
        if !status.success() {
            return Err(Error::WorkerExited(status));
        }
        sent?;
        local::read_response(&received?, request.max_samples)?
    }
}

fn terminate(child: &mut Child) -> io::Result<std::process::ExitStatus> {
    match child.kill() {
        Ok(()) => child.wait(),
        Err(error) => child.try_wait()?.ok_or(error),
    }
}
