//! Typed standalone NHSPICE client. Each admitted job runs in a new process.

#[doc(hidden)]
pub mod local;

#[doc(hidden)]
pub mod csep;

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
    CleanupUnconfirmed(io::Error),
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
            Self::CleanupUnconfirmed(error) => {
                write!(output, "worker cleanup unconfirmed: {error}")
            }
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

pub struct Worker {
    executable: PathBuf,
    directory: PathBuf,
}

impl Worker {
    pub fn new(path: impl AsRef<Path>) -> io::Result<Self> {
        let executable = path.as_ref().canonicalize()?;
        if !executable.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "worker path is not a file",
            ));
        }
        let directory = executable
            .parent()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "worker has no install directory",
                )
            })?
            .to_path_buf();
        Ok(Self {
            executable,
            directory,
        })
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.executable);
        command
            .arg("--standalone-job")
            .current_dir(&self.directory)
            .env("OMP_NUM_THREADS", "1")
            .env("OMP_THREAD_LIMIT", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        // Keep the existing package/build library search path contract. Clear
        // ambient initialization and loader injection overrides across this edge.
        for key in [
            "SPICE_USERINIT_DIR",
            "SPICE_LIB_DIR",
            "SPICE_SCRIPTS",
            "SPICE_NO_DATASEG_CHECK",
            "NGSPICE_INPUT_DIR",
            "NGSPICE_OSDI_DIR",
            "LD_PRELOAD",
            "LD_AUDIT",
            "LD_DEBUG",
            "LD_DEBUG_OUTPUT",
            "LD_PROFILE",
            "LD_PROFILE_OUTPUT",
            "OMP_DISPLAY_ENV",
        ] {
            command.env_remove(key);
        }
        command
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
        let start = Instant::now();
        let mut child = self.worker.command().spawn()?;
        let (Some(mut input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(abort(
                &mut child,
                io::Error::other("worker pipes not available"),
            ));
        };
        let (cancel_tx, cancel_rx) = mpsc::channel();
        let writer = spawn_pipe(move || {
            input.write_all(&message)?;
            if cancel_rx.recv().is_ok() {
                // The child may already have exited. Reaping decides whether cleanup succeeded.
                let _ = input.write_all(&[1]);
            }
            Ok(())
        })
        .map_err(|error| abort(&mut child, error))?;
        let response_limit =
            12 + (16 * u64::from(request.max_samples)).max(local::MAX_DIAGNOSTIC as u64);
        let reader = spawn_pipe(move || {
            let mut data = Vec::new();
            output.take(response_limit + 1).read_to_end(&mut data)?;
            if data.len() as u64 > response_limit {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "worker response too large",
                ));
            }
            Ok(data)
        })
        .map_err(|error| abort(&mut child, error))?;

        let exit = wait_for_job(&mut child, &cancel_tx, stop, start, self.timeout);
        drop(cancel_tx);
        let status = exit?;
        if !status.success() {
            return Err(Error::WorkerExited(status));
        }

        // Both results share the same drain budget. A stuck pipe must not prevent
        // a bounded return after the child has exited.
        let drain_start = Instant::now();
        let sent = finish_pipe(writer, drain_start)?;
        let received = finish_pipe(reader, drain_start)?;
        if let Some(reason) = stop_reason(stop, start, self.timeout) {
            return Err(reason);
        }
        sent?;
        let outcome = local::read_response(&received?, request.max_samples)?;
        stop_reason(stop, start, self.timeout).map_or(outcome, Err)
    }
}

const POLL: Duration = Duration::from_millis(5);
const CANCELLATION_GRACE: Duration = Duration::from_millis(100);
const REAP_LIMIT: Duration = Duration::from_secs(1);
const DRAIN_LIMIT: Duration = Duration::from_secs(1);

fn stop_reason(stop: &AtomicBool, start: Instant, timeout: Duration) -> Option<Error> {
    if stop.load(Ordering::Acquire) {
        Some(Error::Cancelled)
    } else if start.elapsed() >= timeout {
        Some(Error::Timeout)
    } else {
        None
    }
}

fn wait_for_job(
    child: &mut Child,
    cancel: &mpsc::Sender<()>,
    stop: &AtomicBool,
    start: Instant,
    timeout: Duration,
) -> Result<std::process::ExitStatus, Error> {
    let mut stopped = None;
    loop {
        // A Stop observed before accepting a completed result wins the race.
        if stopped.is_none() {
            if let Some(reason) = stop_reason(stop, start, timeout) {
                let _ = cancel.send(());
                stopped = Some((reason, Instant::now()));
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                return match stopped {
                    Some((reason, _)) => Err(reason),
                    None => stop_reason(stop, start, timeout).map_or(Ok(status), Err),
                };
            }
            Err(error) => return Err(abort(child, error)),
            Ok(None) => {}
        }
        match stopped {
            Some((reason, since)) if since.elapsed() >= CANCELLATION_GRACE => {
                force_reap(child)?;
                return Err(reason);
            }
            _ => {}
        }
        thread::sleep(POLL);
    }
}

fn abort(child: &mut Child, error: io::Error) -> Error {
    match force_reap(child) {
        Ok(()) => Error::Io(error),
        Err(reap_error) => reap_error,
    }
}

fn force_reap(child: &mut Child) -> Result<(), Error> {
    // kill() may race with natural exit. Always try to collect process status.
    let kill_error = child.kill().err();
    let start = Instant::now();
    loop {
        if child
            .try_wait()
            .map_err(Error::CleanupUnconfirmed)?
            .is_some()
        {
            return Ok(());
        }
        if start.elapsed() >= REAP_LIMIT {
            return Err(Error::CleanupUnconfirmed(kill_error.unwrap_or_else(|| {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    "worker exit not observed after termination",
                )
            })));
        }
        thread::sleep(POLL);
    }
}

fn spawn_pipe<T: Send + 'static>(
    operation: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<mpsc::Receiver<io::Result<T>>> {
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new().spawn(move || {
        let _ = sender.send(operation());
    })?;
    Ok(receiver)
}

fn finish_pipe<T>(
    result: mpsc::Receiver<io::Result<T>>,
    start: Instant,
) -> Result<io::Result<T>, Error> {
    match result.recv_timeout(DRAIN_LIMIT.saturating_sub(start.elapsed())) {
        Ok(value) => Ok(value),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(Error::Io(io::Error::other("worker pipe failed")))
        }
        Err(mpsc::RecvTimeoutError::Timeout) => Err(Error::CleanupUnconfirmed(io::Error::new(
            io::ErrorKind::TimedOut,
            "worker pipe did not close after process exit",
        ))),
    }
}

#[cfg(test)]
mod supervisor_tests {
    use super::*;

    #[test]
    fn configured_worker_must_be_a_file() {
        let directory = std::env::current_dir().unwrap();
        assert!(
            matches!(Worker::new(directory), Err(error) if error.kind() == io::ErrorKind::InvalidInput)
        );
    }

    #[test]
    fn worker_uses_its_install_directory_and_clears_startup_overrides() {
        let executable = std::env::current_exe().unwrap();
        let worker = Worker::new(executable).unwrap();
        let command = worker.command();
        assert_eq!(command.get_current_dir(), worker.executable.parent());
        assert!(command
            .get_envs()
            .any(|(key, value)| key == "SPICE_USERINIT_DIR" && value.is_none()));
        assert!(command
            .get_envs()
            .any(|(key, value)| key == "LD_PRELOAD" && value.is_none()));
    }

    #[test]
    fn observed_stop_precedes_an_exited_child() {
        let (cancel, _) = mpsc::channel();
        let mut child = fixture("exit");
        assert!(child.wait().unwrap().success());
        let result = wait_for_job(
            &mut child,
            &cancel,
            &AtomicBool::new(true),
            Instant::now(),
            Duration::from_secs(5),
        );
        assert!(matches!(result, Err(Error::Cancelled)));
    }

    #[test]
    fn sends_cooperative_stop_to_child_and_reaps() {
        let (cancel, requested) = mpsc::channel();
        let mut child = fixture("cooperative");
        let mut stdout = io::BufReader::new(child.stdout.take().unwrap());
        assert!(std::io::BufRead::lines(&mut stdout)
            .map_while(Result::ok)
            .any(|line| line.contains("cooperative fixture ready")));
        let mut input = child.stdin.take().unwrap();
        let sender = thread::spawn(move || {
            requested.recv().unwrap();
            input.write_all(&[1]).unwrap();
        });
        let result = wait_for_job(
            &mut child,
            &cancel,
            &AtomicBool::new(true),
            Instant::now(),
            Duration::from_secs(5),
        );
        sender.join().unwrap();
        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(child.try_wait().unwrap().unwrap().success());
    }

    #[test]
    fn terminates_unresponsive_child_after_grace() {
        let (cancel, _) = mpsc::channel();
        let mut child = fixture("unresponsive");
        let result = wait_for_job(
            &mut child,
            &cancel,
            &AtomicBool::new(false),
            Instant::now(),
            Duration::from_millis(5),
        );
        assert!(matches!(result, Err(Error::Timeout)));
        assert!(!child.try_wait().unwrap().unwrap().success());
    }

    #[test]
    fn inactive_pipe_reports_unconfirmed_cleanup_when_drain_budget_expires() {
        let (_sender, receiver) = mpsc::channel::<io::Result<()>>();
        let result = finish_pipe(receiver, Instant::now() - DRAIN_LIMIT);
        assert!(
            matches!(result, Err(Error::CleanupUnconfirmed(error)) if error.kind() == io::ErrorKind::TimedOut)
        );
    }
    fn fixture(mode: &str) -> Child {
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "supervisor_tests::fixture_child", "--nocapture"])
            .env("NHSPICE_SUPERVISOR_FIXTURE", mode)
            .stdin(Stdio::piped())
            .stdout(if mode == "cooperative" {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .spawn()
            .unwrap()
    }

    #[test]
    fn fixture_child() {
        match std::env::var("NHSPICE_SUPERVISOR_FIXTURE").as_deref() {
            Ok("unresponsive") => thread::sleep(Duration::from_secs(15)),
            Ok("cooperative") => {
                println!("cooperative fixture ready");
                let mut signal = [0];
                io::stdin().read_exact(&mut signal).unwrap();
                assert_eq!(signal, [1]);
            }
            _ => {}
        }
    }
}
