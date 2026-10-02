//! Run a command on a real pseudo-terminal. Kept apart from `support` so the
//! native suite can include it without the default suite's fixtures.

use std::{
    io::{Read, Write},
    process::Command,
    time::{Duration, Instant},
};

/// Run `command` with stdin, stdout and stderr on one pseudo-terminal. Each
/// step writes its input once the output so far contains its text (an empty
/// text matches at once). Returns the exit code and everything written.
pub fn run(mut command: Command, steps: &[(&str, &[u8])], limit: Duration) -> (i32, String) {
    // As openpty does: both ends read-write, and neither becomes the
    // controlling terminal.
    let master =
        rustix::pty::openpt(rustix::pty::OpenptFlags::RDWR | rustix::pty::OpenptFlags::NOCTTY)
            .unwrap();
    rustix::pty::grantpt(&master).unwrap();
    rustix::pty::unlockpt(&master).unwrap();
    let name = rustix::pty::ptsname(&master, Vec::new()).unwrap();
    let slave = std::fs::File::from(
        rustix::fs::open(
            name.as_c_str(),
            rustix::fs::OFlags::RDWR | rustix::fs::OFlags::NOCTTY,
            rustix::fs::Mode::empty(),
        )
        .unwrap(),
    );
    let flags = rustix::fs::fcntl_getfl(&master).unwrap();
    rustix::fs::fcntl_setfl(&master, flags | rustix::fs::OFlags::NONBLOCK).unwrap();
    let mut stream = std::fs::File::from(master);
    let terminal = slave.try_clone().unwrap();
    let mut child = command
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(slave)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + limit;
    let mut result = Vec::new();
    let mut next = 0;
    loop {
        let mut bytes = [0; 4096];
        if let Ok(n) = stream.read(&mut bytes) {
            result.extend_from_slice(&bytes[..n]);
        }
        if next < steps.len() && String::from_utf8_lossy(&result).contains(steps[next].0) {
            stream.write_all(steps[next].1).unwrap();
            next += 1;
        }
        if let Some(status) = child.try_wait().unwrap() {
            while let Ok(n) = stream.read(&mut bytes) {
                if n == 0 {
                    break;
                }
                result.extend_from_slice(&bytes[..n]);
            }
            assert!(
                rustix::termios::tcgetattr(&terminal)
                    .unwrap()
                    .local_modes
                    .contains(rustix::termios::LocalModes::ECHO),
                "the command must leave terminal echo on"
            );
            return (status.code().unwrap(), String::from_utf8(result).unwrap());
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "terminal command did not finish: {}",
                String::from_utf8_lossy(&result)
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
