#[cfg(windows)]
mod session_end;

use std::io;

use anyhow::Result;

/// Resolves on Ctrl+C or on SIGTERM.
#[cfg(unix)]
pub(crate) fn signalled() -> Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    let interrupted = tokio::signal::ctrl_c();
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupted => {}
        }
    })
}

/// Resolves on Ctrl+C, when the console window closes, when the user signs out or when Windows
/// shuts down. Windows ends the process a few seconds after the last three, so the caller has
/// that long to finish.
#[cfg(windows)]
pub(crate) fn signalled() -> Result<impl Future<Output = ()>> {
    // tokio's handler holds off the end of the process after a close until the caller is done.
    let mut closed = tokio::signal::windows::ctrl_close()?;
    // Without the window, a sign-out still ends the process, only without warning, which costs
    // less than not starting at all.
    let session_ends = session_end::session_ends()
        .inspect_err(|e| {
            eprintln!(
                "Could not listen for a sign-out or shutdown, so either stops fair-witness without \
                 warning: {e}"
            );
        })
        .ok();
    let interrupted = tokio::signal::ctrl_c();
    Ok(async move {
        let session_ends = async {
            match session_ends {
                Some(ends) => ends.await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = closed.recv() => {}
            () = session_ends => {}
            _ = interrupted => {}
        }
    })
}

/// Resolves when stdin closes, on Ctrl+C or on SIGTERM.
pub(crate) fn stop_requested() -> Result<impl Future<Output = ()>> {
    let signalled = signalled()?;
    let stdin_closed =
        tokio::task::spawn_blocking(|| io::copy(&mut io::stdin().lock(), &mut io::sink()));
    Ok(async move {
        tokio::select! {
            () = signalled => {}
            _ = stdin_closed => {}
        }
    })
}
