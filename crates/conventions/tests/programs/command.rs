//! A command under the command signal policy, for `tests/signals.rs`. Its
//! argument says what it is doing when the signal arrives.

use std::thread::sleep;
use std::time::Duration;

use weforge_conventions::{Ending, Exit, output};

fn main() -> Exit {
    let doing = std::env::args().nth(1).unwrap_or_default();
    let Ok(ending) = Ending::install() else {
        return Exit::Failed;
    };
    let _ = output::diagnostic("command", "ready");
    match doing.as_str() {
        // Works until it is asked to stop, then reports the interruption.
        "working" => {
            while !ending.stop().is_requested() {
                sleep(Duration::from_millis(10));
            }
            let _ = output::stdout("interrupted\n");
            ending.end(Exit::Failed)
        }
        // Has finished its work and delivers its ordinary result.
        "finished" => {
            let exit = output::finish("command", output::stdout("result\n"), Exit::Done);
            ending.end(exit)
        }
        // Is asked to stop and starts a cleanup that never returns.
        "cleaning-up" => {
            while !ending.stop().is_requested() {
                sleep(Duration::from_millis(10));
            }
            let _ = output::diagnostic("command", "cleaning up");
            loop {
                sleep(Duration::from_secs(3600));
            }
        }
        // Handles a signal and reaches its ending with nothing in between:
        // `raise` returns once the handler has run.
        "signalled-as-it-ends" => {
            let signal = match std::env::args().nth(2).as_deref() {
                Some("INT") => signal_hook::consts::SIGINT,
                _ => signal_hook::consts::SIGTERM,
            };
            let _ = signal_hook::low_level::raise(signal);
            ending.end(Exit::Done)
        }
        // Crosses its commit point, is then signalled, and takes longer
        // than the budget to finish what it committed to.
        "committed" => {
            if !ending.commit() {
                ending.end(Exit::Failed)
            }
            let _ = output::diagnostic("command", "committed");
            while !ending.stop().is_requested() {
                sleep(Duration::from_millis(10));
            }
            sleep(Ending::BUDGET + Duration::from_millis(500));
            ending.end(Exit::Done)
        }
        // Handles a signal and only then reaches its commit point.
        "commit-refused" => {
            let _ = signal_hook::low_level::raise(signal_hook::consts::SIGTERM);
            if ending.commit() {
                return Exit::Done;
            }
            let _ = output::diagnostic("command", "refused");
            ending.end(Exit::Failed)
        }
        // Asks itself to stop, reaches its commit point, and then starts a
        // cleanup that never returns.
        "commit-refused-within" => {
            ending.stop().request();
            if ending.commit() {
                return Exit::Done;
            }
            let _ = output::diagnostic("command", "refused");
            loop {
                sleep(Duration::from_secs(3600));
            }
        }
        _ => Exit::Usage,
    }
}
