use nhspice::{local, Sample};
use nhspice_sys as native;
use std::{
    ffi::c_void,
    io::{self, Read, Write},
    process::ExitCode,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
};

unsafe extern "C" fn cancelled(user: *mut c_void) -> i32 {
    // The worker keeps the Arc alive during the synchronous call.
    i32::from(unsafe { &*user.cast::<AtomicBool>() }.load(Ordering::Acquire))
}

fn serve(mut output: impl Write) -> io::Result<()> {
    let input = local::read_request(&mut io::stdin().lock())?;
    let cancel = Arc::new(AtomicBool::new(false));
    let listener = Arc::clone(&cancel);
    thread::spawn(move || {
        // EOF also means the supervisor closed the input before this job finished.
        let _ = io::stdin().lock().read_exact(&mut [0]);
        listener.store(true, Ordering::Release);
    });

    let mut detail = [0; local::MAX_DIAGNOSTIC];
    let mut raw = vec![
        native::Sample {
            seconds: 0.0,
            volts: 0.0
        };
        input.max_samples as usize
    ];
    let mut count = 0;
    let (kind, step, stop) = input.analysis.fields();
    // All pointers are valid for the duration of this synchronous call. The
    // callback only reads the live atomic and neither allocates nor unwinds.
    let status = unsafe {
        if native::nhspice_abi_version() != native::ABI_V1 {
            7
        } else if native::nhspice_limit_worker_v1() != 0 {
            8
        } else {
            native::nhspice_run_v1(
                input.netlist.as_ptr().cast(),
                input.netlist.len() as u32,
                input.output_node.as_ptr().cast(),
                input.output_node.len() as u32,
                kind,
                step,
                stop,
                raw.as_mut_ptr(),
                input.max_samples,
                &mut count,
                Some(cancelled),
                Arc::as_ptr(&cancel).cast_mut().cast(),
                detail.as_mut_ptr().cast(),
                detail.len() as u32,
            )
        }
    };
    let points: Vec<_> = if status == 0 {
        raw.get(..count as usize)
            .ok_or(io::Error::other("invalid native sample count"))?
            .iter()
            .map(|point| Sample {
                seconds: point.seconds,
                volts: point.volts,
            })
            .collect()
    } else {
        Vec::new()
    };
    let detail_len = detail
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(detail.len());
    local::write_response(&mut output, status, &detail[..detail_len], &points)
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--standalone-job"))
        || args.next().is_some()
    {
        eprintln!("expected a matching NHSPICE standalone client");
        return ExitCode::from(2);
    }
    if let Err(error) = serve(io::stdout().lock()) {
        eprintln!("NHSPICE worker: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
