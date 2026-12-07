//! Learns when Windows ends the session. Windows tells a process that loads `user32.dll`, as this
//! one does, of a sign-out or shutdown only through its top-level windows, never through the
//! console, so a hidden window listens for it.

use std::io;
use std::sync::mpsc;
use std::thread;

use tokio::sync::Notify;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, RegisterClassW,
    WM_ENDSESSION, WM_QUERYENDSESSION, WNDCLASSW,
};

static ENDING: Notify = Notify::const_new();

/// Resolves when the user signs out or Windows shuts down. Windows may end the process as soon as
/// its window answers, so the window never answers, and the caller has the few seconds until
/// Windows gives up on it to finish.
pub(crate) fn session_ends() -> io::Result<impl Future<Output = ()>> {
    let (created, creation) = mpsc::channel();
    thread::Builder::new()
        .name("session end".to_string())
        .spawn(move || listen(&created))?;
    creation
        .recv()
        .map_err(|_| io::Error::other("the window that learns of a sign-out did not start"))??;
    Ok(ENDING.notified())
}

fn listen(created: &mpsc::Sender<io::Result<()>>) {
    let class: Vec<u16> = "fair-witness session end\0".encode_utf16().collect();
    // Windows names the window when it waits for it at a sign-out.
    let title: Vec<u16> = "fair-witness\0".encode_utf16().collect();
    // SAFETY: the names outlive the window, and every pointer is valid or null.
    let window = unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let mut description: WNDCLASSW = std::mem::zeroed();
        description.lpfnWndProc = Some(window_procedure);
        description.hInstance = instance;
        description.lpszClassName = class.as_ptr();
        RegisterClassW(&description);
        // A top-level window without `WS_VISIBLE`, since message-only windows get no broadcasts.
        CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        )
    };
    if window.is_null() {
        let _ = created.send(Err(io::Error::last_os_error()));
        return;
    }
    let _ = created.send(Ok(()));
    // SAFETY: `message` is valid for each call, and the window belongs to this thread.
    unsafe {
        let mut message: MSG = std::mem::zeroed();
        while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
            DispatchMessageW(&message);
        }
    }
}

unsafe extern "system" fn window_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION if wparam != 0 => {
            ENDING.notify_one();
            loop {
                thread::park();
            }
        }
        // SAFETY: the arguments are the ones Windows passed.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}
