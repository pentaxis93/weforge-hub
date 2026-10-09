#![allow(clippy::unwrap_used)]

mod support;

#[cfg(target_os = "linux")]
use std::fs;
use support::Fixture;

#[test]
fn native_processes_have_closed_stdin_and_bounded_runtime() {
    use std::time::{Duration, Instant};
    let f = Fixture::new();
    let env = f.env();
    let out = env
        .processes
        .execute(
            &f.parent,
            "sh",
            &["-c", "read answer; printf '%s' $?"],
            Duration::from_secs(1),
        )
        .unwrap();
    assert_eq!(out.stdout, "1");
    let start = Instant::now();
    let error = env
        .processes
        .execute(&f.parent, "sleep", &["30"], Duration::from_millis(50))
        .err()
        .unwrap();
    assert_eq!(error.code, "tool-failed");
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn native_output_is_captured_through_pipes_not_files() {
    let f = Fixture::new();
    let out = f.env().processes.execute(&f.parent, "sh", &["-c",
        "if [ -p /dev/fd/1 ] && [ -p /dev/fd/2 ]; then printf memory-only; else printf filesystem-backed; fi; printf swordfish-secret >&2"],
        std::time::Duration::from_secs(2)).unwrap();
    assert_eq!(out.stdout, "memory-only");
}

#[test]
fn native_output_overflow_is_drained_but_never_accepted_as_complete() {
    let f = Fixture::new();
    let result = f.env().processes.execute(
        &f.parent,
        "sh",
        &[
            "-c",
            "head -c 4194304 /dev/zero & head -c 4194304 /dev/zero >&2 & wait",
        ],
        std::time::Duration::from_secs(3),
    );
    assert!(
        result.is_err(),
        "truncated output must not be mistaken for complete native readback"
    );
    assert_eq!(result.err().unwrap().code, "tool-failed");
}

#[test]
fn descendant_held_output_obeys_deadline_and_group_cleanup() {
    let f = Fixture::new();
    let start = std::time::Instant::now();
    let result = f.env().processes.execute(
        &f.parent,
        "sh",
        &["-c", "sleep 30 & printf '%s' $! > \"$HOME/descendant-pid\""],
        std::time::Duration::from_millis(100),
    );
    assert_eq!(result.err().unwrap().code, "tool-failed");
    assert!(start.elapsed() < std::time::Duration::from_secs(2));
    #[cfg(target_os = "linux")]
    {
        let pid = fs::read_to_string(f.home.join("descendant-pid")).unwrap();
        // An orphan may await PID 1 reaping; a zombie is already stopped.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            match fs::read_to_string(format!("/proc/{pid}/stat")) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Ok(process_status)
                    if process_status.split_once(") ").unwrap().1.starts_with('Z') =>
                {
                    break;
                }
                _ if std::time::Instant::now() >= deadline => {
                    panic!("descendant still running after cleanup")
                }
                _ => std::thread::sleep(std::time::Duration::from_millis(5)),
            }
        }
    }
}
