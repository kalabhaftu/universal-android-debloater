use std::{
    cell::RefCell,
    io::{self, Read},
    process::{Command, Output, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

thread_local! {
    static CANCELLATION: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

pub fn with_cancellation<T>(flag: Arc<AtomicBool>, work: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            CANCELLATION.with(|slot| slot.replace(None));
        }
    }
    CANCELLATION.with(|slot| slot.replace(Some(flag)));
    let _reset = Reset;
    work()
}

pub fn is_cancelled() -> bool {
    CANCELLATION.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
    })
}

pub fn output(command: &mut Command) -> io::Result<Output> {
    capture(command, None)
}

pub fn output_timeout(command: &mut Command, duration: Duration) -> io::Result<Output> {
    capture(command, Some(Instant::now() + duration))
}

fn capture(command: &mut Command, deadline: Option<Instant>) -> io::Result<Output> {
    let cancelled = || io::Error::new(io::ErrorKind::Interrupted, "Operation cancelled");
    if is_cancelled() {
        return Err(cancelled());
    }
    if deadline.is_none() && CANCELLATION.with(|slot| slot.borrow().is_none()) {
        return command.output();
    }

    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let read = |mut pipe: Box<dyn Read + Send>| {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes).map(|_| bytes)
        })
    };
    let stdout = read(Box::new(child.stdout.take().expect("piped stdout")));
    let stderr = read(Box::new(child.stderr.take().expect("piped stderr")));
    let result = loop {
        if is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            break Err(cancelled());
        }
        if deadline.is_some_and(|limit| Instant::now() >= limit) {
            let _ = child.kill();
            let _ = child.wait();
            break Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "ADB command timed out",
            ));
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => thread::sleep(Duration::from_millis(30)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(error);
            }
        }
    };
    let join = |reader: thread::JoinHandle<io::Result<Vec<u8>>>| {
        reader
            .join()
            .map_err(|_| io::Error::other("ADB output reader stopped"))?
    };
    let stdout = join(stdout);
    let stderr = join(stderr);
    Ok(Output {
        status: result?,
        stdout: stdout?,
        stderr: stderr?,
    })
}
