//! What SIGINT and SIGTERM do. Observing a stop request and ending a command
//! are separate, because the modes end differently: a service that is asked
//! to stop shuts down and exits 0 or 1, and a command ends by the signal.
//!
//! [`Stop`] is the observation and enforces nothing. [`Ending`] is the
//! command's policy, built on a `Stop` of its own.
//!
//! A signal is recorded by its handler, before the handler returns, so what
//! a program reads from a `Stop` never lags behind a signal it has already
//! handled. No thread stands between the two.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use signal_hook::SigId;
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::flag;
use signal_hook::iterator::Signals;
use signal_hook::low_level::{emulate_default_handler, unregister};

use crate::Exit;

#[derive(Debug, Default)]
struct Requests {
    /// SIGINT was handled.
    interrupt: Arc<AtomicBool>,
    /// SIGTERM was handled.
    terminate: Arc<AtomicBool>,
    /// The program asked itself to stop.
    within: AtomicBool,
}

/// A request to stop, and the one flag a program's cancellation reads.
/// Clones share the request.
#[derive(Clone, Debug, Default)]
pub struct Stop(Arc<Requests>);

impl Stop {
    /// A stop that nothing has requested and no signal reaches.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Handle SIGINT and SIGTERM for the rest of the process by recording
    /// them. Nothing else happens: there is no budget, a further signal
    /// only records itself, and the program decides how it ends.
    ///
    /// # Errors
    ///
    /// Returns the error of installing the handlers.
    pub fn observe() -> io::Result<Self> {
        let stop = Self::new();
        stop.record_signals()?;
        Ok(stop)
    }

    /// Have the handlers of SIGINT and SIGTERM record the signal.
    fn record_signals(&self) -> io::Result<()> {
        flag::register(SIGINT, Arc::clone(&self.0.interrupt))?;
        flag::register(SIGTERM, Arc::clone(&self.0.terminate))?;
        Ok(())
    }

    /// Request the stop from within the process, as a dropped connection or
    /// a failed write does.
    pub fn request(&self) {
        self.0.within.store(true, Ordering::SeqCst);
    }

    /// Whether a stop was requested, by a signal or from within.
    #[must_use]
    pub fn is_requested(&self) -> bool {
        self.signal().is_some() || self.is_requested_within()
    }

    fn is_requested_within(&self) -> bool {
        self.0.within.load(Ordering::SeqCst)
    }

    /// The signal that requested the stop, if one did. When both have been
    /// handled this is SIGTERM: their order is not recorded. Under an
    /// [`Ending`] a further signal ends the process from its handler, so both
    /// are recorded only when the two handlers run at the same time, or
    /// after the command has crossed its commit point.
    #[must_use]
    pub fn signal(&self) -> Option<i32> {
        if self.0.terminate.load(Ordering::SeqCst) {
            Some(SIGTERM)
        } else if self.0.interrupt.load(Ordering::SeqCst) {
            Some(SIGINT)
        } else {
            None
        }
    }
}

/// A command's ending. Once installed, the first SIGINT or SIGTERM is
/// recorded in [`Ending::stop`] and starts the shutdown budget. The command
/// stops its work, cleans up, attempts its report and calls [`Ending::end`],
/// which ends it by that signal. If the budget runs out first, or a further
/// signal arrives, the command is ended at once, whatever is unfinished.
///
/// A command whose operation has a point of no return crosses it with
/// [`Ending::commit`], after which no signal ends it.
#[derive(Debug)]
pub struct Ending {
    stop: Stop,
    /// A signal has been handled while the policy was armed.
    shutting_down: Arc<AtomicBool>,
    /// The handlers' actions that set `shutting_down`.
    arming: [SigId; 2],
    /// The command has crossed its commit point.
    committed: Arc<AtomicBool>,
}

impl Ending {
    /// How long a command has, from the signal, to stop its work, clean up
    /// and report.
    pub const BUDGET: Duration = Duration::from_secs(5);

    /// Handle SIGINT and SIGTERM as a command does, for the rest of the
    /// process.
    ///
    /// # Errors
    ///
    /// Returns the error of installing the handlers or starting the budget's
    /// thread.
    pub fn install() -> io::Result<Self> {
        let stop = Stop::new();
        let shutting_down = Arc::new(AtomicBool::new(false));
        // A handler runs its actions in the order they were registered.
        // First: once a shutdown has begun, this signal is a further one,
        // and ends the process from within the handler.
        for signal in [SIGINT, SIGTERM] {
            flag::register_conditional_default(signal, Arc::clone(&shutting_down))?;
        }
        // Then the signal is recorded, and the shutdown has begun.
        stop.record_signals()?;
        let arming = [
            flag::register(SIGINT, Arc::clone(&shutting_down))?,
            flag::register(SIGTERM, Arc::clone(&shutting_down))?,
        ];
        let committed = Arc::new(AtomicBool::new(false));
        // Last, the handler wakes the thread that enforces the budget. The
        // thread decides nothing about which signal arrived: it reads what
        // the handler recorded.
        let mut signals = Signals::new([SIGINT, SIGTERM])?;
        let recorded = stop.clone();
        let begun = Arc::clone(&shutting_down);
        thread::Builder::new()
            .name("ending".to_owned())
            .spawn(move || {
                let Some(woken_by) = signals.forever().next() else {
                    return;
                };
                thread::sleep(Self::BUDGET);
                // A signal handled before the commit point began a
                // shutdown, and this is its budget. One handled after it
                // began none, and the committed command finishes.
                if begun.load(Ordering::SeqCst) {
                    end_by(recorded.signal().unwrap_or(woken_by));
                }
            })?;
        Ok(Self {
            stop,
            shutting_down,
            arming,
            committed,
        })
    }

    /// The stop request the command's work reads.
    #[must_use]
    pub fn stop(&self) -> &Stop {
        &self.stop
    }

    /// Cross the command's commit point: the point after which its
    /// operation is carried through whatever arrives, because its outcome is
    /// decided. Returns whether the command crossed it.
    ///
    /// A stop requested before the commit refuses it, whether by a signal or
    /// from within: the command is still cancelled, the policy stays as it
    /// was, and a signal ends the command as usual.
    /// Once the commit is made the policy is disarmed. A signal is still
    /// recorded, but neither a further signal nor the end of the budget ends
    /// the command, and [`Ending::end`] exits as the command chose.
    #[must_use]
    pub fn commit(&self) -> bool {
        if self.stop.is_requested_within() {
            return false;
        }
        // From here a handler records its signal without beginning a
        // shutdown, so `shutting_down` can only have been set by a signal
        // handled before this point. Such a signal refuses the commit, and
        // its shutdown has already begun: a further one still ends the
        // command at once.
        for action in self.arming {
            unregister(action);
        }
        if self.shutting_down.load(Ordering::SeqCst) {
            return false;
        }
        self.committed.store(true, Ordering::SeqCst);
        true
    }

    /// End the command: by the signal it has handled, if any, and otherwise
    /// with `exit`. This is the command's last check. A signal handled
    /// before it, however shortly, ends the command; one that arrives after
    /// it finds a command that has finished. A command that has crossed its
    /// commit point exits with `exit` whatever was handled since.
    pub fn end(&self, exit: Exit) -> ! {
        if self.committed.load(Ordering::SeqCst) {
            exit.exit()
        }
        match self.stop.signal() {
            Some(signal) => end_by(signal),
            None => exit.exit(),
        }
    }
}

/// Restore `signal`'s default disposition and raise it, so that the signal
/// is what ends the process.
fn end_by(signal: i32) -> ! {
    let _ = emulate_default_handler(signal);
    // Not reached for SIGINT or SIGTERM: when the signal cannot be raised,
    // the emulation aborts the process.
    Exit::Failed.exit()
}

#[cfg(test)]
mod tests {
    use super::Stop;

    #[test]
    fn a_stop_nothing_requested_is_not_requested() {
        let stop = Stop::new();
        assert!(!stop.is_requested());
        assert_eq!(stop.signal(), None);
    }

    #[test]
    fn a_request_from_within_reaches_every_clone_and_names_no_signal() {
        let stop = Stop::new();
        let clone = stop.clone();
        clone.request();
        assert!(stop.is_requested());
        assert_eq!(stop.signal(), None);
    }
}
