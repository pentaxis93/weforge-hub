//! A service that only observes the stop request, for `tests/signals.rs`. Its
//! argument is how it chooses to exit once it is asked to stop.

use std::thread::sleep;
use std::time::Duration;

use weforge_conventions::{Exit, Stop, output};

fn main() -> Exit {
    let exit = match std::env::args().nth(1).as_deref() {
        Some("done") => Exit::Done,
        Some("failed") => Exit::Failed,
        _ => return Exit::Usage,
    };
    let Ok(stop) = Stop::observe() else {
        return Exit::Failed;
    };
    let _ = output::diagnostic("observer", "ready");
    while !stop.is_requested() {
        sleep(Duration::from_millis(10));
    }
    // Its shutdown leaves time for a further signal, which changes nothing.
    sleep(Duration::from_millis(400));
    let _ = output::diagnostic(
        "observer",
        &format!("stopped by signal {:?}", stop.signal()),
    );
    exit
}
