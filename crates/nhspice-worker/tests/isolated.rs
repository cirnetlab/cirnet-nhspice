use nhspice::{Analysis, Error, Request, Session, Worker};
use std::{sync::atomic::AtomicBool, time::Duration};

fn request(netlist: &str) -> Request<'_> {
    Request {
        netlist,
        output_node: "out",
        analysis: Analysis::OperatingPoint,
        max_samples: 128,
    }
}

fn divider() -> &'static str {
    "V1 in 0 10\nR1 in out 2000\nR2 out 0 3000"
}

fn worker() -> Worker {
    Worker::new(env!("CARGO_BIN_EXE_nhspice-worker")).unwrap()
}

#[test]
fn native_voltage_and_fresh_processes() {
    let worker = worker();
    let mut session = Session::new(&worker, Duration::from_secs(5));
    let stop = AtomicBool::new(false);
    let first = session.run(request(divider()), &stop).unwrap();
    let second = session
        .run(request("V1 in 0 20\nR1 in out 1000\nR2 out 0 1000"), &stop)
        .unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].seconds, 0.0);
    assert!((first[0].volts - 6.0).abs() < 1e-10);
    assert!((second[0].volts - 10.0).abs() < 1e-10);
}

#[test]
fn forwards_native_rejection_and_can_run_again() {
    let worker = worker();
    let mut session = Session::new(&worker, Duration::from_secs(5));
    let stop = AtomicBool::new(false);
    assert!(matches!(
        session.run(request(".include outside.lib"), &stop),
        Err(Error::Unsupported(_))
    ));
    assert!(session.run(request(divider()), &stop).is_ok());
}

#[test]
fn cancellation_before_spawn_has_typed_result() {
    let worker = worker();
    let mut session = Session::new(&worker, Duration::from_secs(5));
    let stop = AtomicBool::new(true);
    assert!(matches!(
        session.run(request(divider()), &stop),
        Err(Error::Cancelled)
    ));
}

#[test]
fn deadline_reaps_worker_and_session_remains_available() {
    let worker = worker();
    let stop = AtomicBool::new(false);
    let mut expired = Session::new(&worker, Duration::from_nanos(1));
    assert!(matches!(
        expired.run(request(divider()), &stop),
        Err(Error::Timeout)
    ));
    let mut next = Session::new(&worker, Duration::from_secs(5));
    assert!(next.run(request(divider()), &stop).is_ok());
}
