//! Run a command on a real pseudo-terminal. Kept apart from `support` so the
//! native suite can include it without the default suite's fixtures.

use std::{
    io::{Read, Write},
    os::fd::FromRawFd,
    process::Command,
    time::{Duration, Instant},
};

/// Run `command` with stdin, stdout and stderr on one pseudo-terminal. Each
/// step writes its input once the output so far contains its text (an empty
/// text matches at once). Returns the exit code and everything written.
pub fn run(mut command: Command, steps: &[(&str, &[u8])], limit: Duration) -> (i32, String) {
    let (mut master, mut slave) = (0, 0);
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        },
        0
    );
    let mut stream = unsafe { std::fs::File::from_raw_fd(master) };
    let slave = unsafe { std::fs::File::from_raw_fd(slave) };
    let flags = unsafe { libc::fcntl(master, libc::F_GETFL) };
    assert_eq!(
        unsafe { libc::fcntl(master, libc::F_SETFL, flags | libc::O_NONBLOCK) },
        0
    );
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
