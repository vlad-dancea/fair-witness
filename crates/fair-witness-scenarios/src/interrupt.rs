//! What a signal does to the runner. It stops the scripts, waits for the runs that already ended
//! to be saved, marks the results interrupted and exits. The scripts run in process groups of
//! their own, which Ctrl+C in the terminal does not reach, so the runner kills them itself.
//!
//! The scripts that are running and the runs that ended without being saved sit under one lock,
//! so that no code takes two locks in an order that could deadlock.

use std::process::{Command, Stdio};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use anyhow::{Result, bail};

#[cfg(unix)]
use std::mem;
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use std::thread;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use anyhow::Context;

#[cfg(unix)]
use crate::output::{Output, Status};

/// The process groups of the scripts that are running, until a signal stops them.
enum Scripts {
    Running(Vec<u32>),
    #[cfg_attr(
        not(unix),
        expect(dead_code, reason = "only a signal on Unix stops the scripts")
    )]
    Stopping,
}

struct State {
    scripts: Scripts,
    /// How many runs that ended before a signal stopped the scripts are not saved yet, which the
    /// signal waits for.
    unsaved: usize,
}

static STATE: Mutex<State> = Mutex::new(State {
    scripts: Scripts::Running(Vec::new()),
    unsaved: 0,
});
/// Notified when a run is saved.
static SAVED: Condvar = Condvar::new();

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Starts a script with `spawn`, which gives back what it started and the id of the process group
/// the script leads. Fails once the runner is stopping. The lock is held while starting, so that
/// the signal cannot miss the new group.
pub(crate) fn start_script<T>(spawn: impl FnOnce() -> Result<(T, u32)>) -> Result<T> {
    let mut state = state();
    let Scripts::Running(groups) = &mut state.scripts else {
        bail!("the runner is stopping");
    };
    let (started, group) = spawn()?;
    groups.push(group);
    Ok(started)
}

/// Kills the script of process group `group` and everything it started, while its leader has not
/// been reaped yet. The lock is held, so that a signal in between cannot miss the group.
pub(crate) fn kill_script(group: u32) {
    let mut state = state();
    kill_group(group);
    if let Scripts::Running(groups) = &mut state.scripts {
        groups.retain(|running| *running != group);
    }
}

/// Whether a signal has stopped the scripts, so that a run that ends from here on may have been
/// cut short.
pub(crate) fn stopping() -> bool {
    matches!(state().scripts, Scripts::Stopping)
}

/// Counts a run that has just ended as unsaved, unless a signal has stopped the scripts, which may
/// have cut it short. Call `run_saved` once it is saved.
pub(crate) fn run_ended() -> bool {
    let mut state = state();
    if matches!(state.scripts, Scripts::Stopping) {
        return false;
    }
    state.unsaved += 1;
    true
}

/// Says that a run counted by `run_ended` is saved, or that saving it failed.
pub(crate) fn run_saved() {
    state().unsaved -= 1;
    SAVED.notify_all();
}

fn kill_group(group: u32) {
    let _ = Command::new("kill")
        .args(["-s", "KILL", "--", &format!("-{group}")])
        .stderr(Stdio::null())
        .status();
}

/// When the runner is stopped, stops the scripts that are running, waits for the runs that ended
/// to be saved, marks the results as interrupted and exits with the code of the signal.
#[cfg(unix)]
pub(crate) fn save_on_signal(output: Arc<Mutex<Output>>) -> Result<()> {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

    let mut signals = signal_hook::iterator::Signals::new([SIGINT, SIGTERM, SIGHUP])
        .context("could not listen for signals")?;
    thread::spawn(move || {
        if let Some(signal) = signals.forever().next() {
            // Before anything waits for the output, so that a disk that stalls cannot keep the
            // scripts running. The runs they were in are not saved, as `run_ended` says.
            stop_scripts();
            drop(
                SAVED
                    .wait_while(state(), |state| state.unsaved > 0)
                    .unwrap_or_else(PoisonError::into_inner),
            );
            // Held until the exit, so that the runner does not mark its results finished.
            let mut output = output.lock().unwrap_or_else(PoisonError::into_inner);
            // Says nothing unless saving failed, and then waits at most a second for stderr,
            // since a stderr that blocks would keep the runner from exiting.
            if output.results.status == Status::Running
                && let Err(e) = output.end(Status::Interrupted)
            {
                let (said, heard) = std::sync::mpsc::channel();
                thread::spawn(move || {
                    eprintln!("\nerror: {e:#}");
                    let _ = said.send(());
                });
                let _ = heard.recv_timeout(Duration::from_secs(1));
            }
            std::process::exit(128 + signal);
        }
    });
    Ok(())
}

/// Stops every script that is running, with what it started, and any script that would start
/// later.
#[cfg(unix)]
fn stop_scripts() {
    let scripts = mem::replace(&mut state().scripts, Scripts::Stopping);
    if let Scripts::Running(groups) = scripts {
        for group in groups {
            kill_group(group);
        }
    }
}
