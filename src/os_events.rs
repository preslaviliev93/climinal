//! Windows session events the vault reacts to: the workstation locks (Win+L), the session is
//! disconnected (Remote Desktop, switch user), or the PC goes to sleep.
//!
//! eframe doesn't pass these messages on, so a hidden top-level window on its own thread
//! receives them (a top-level window, because power broadcasts skip message-only windows).

use std::cell::RefCell;
use std::sync::mpsc;

use eframe::egui;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsEvent {
    /// Win+L, switch user, Remote Desktop disconnect.
    SessionLocked,
    /// Sleep or hibernate.
    Suspending,
}

/// The window class; probes find the window by it.
pub const WINDOW_CLASS: &str = "climinal-os-events";

/// Starts watching. Events arrive on the receiver; `ctx` is repainted for each one.
pub fn watch(ctx: egui::Context) -> mpsc::Receiver<OsEvent> {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("os events".into())
        .spawn(move || imp::run(tx, ctx));
    if let Err(e) = spawned {
        tracing::warn!("cannot watch for Windows lock and sleep: {e}");
    }
    rx
}

/// What a window message means for us.
fn event_for(msg: u32, wparam: usize) -> Option<OsEvent> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        PBT_APMSUSPEND, WM_POWERBROADCAST, WM_WTSSESSION_CHANGE, WTS_CONSOLE_DISCONNECT,
        WTS_REMOTE_DISCONNECT, WTS_SESSION_LOCK,
    };
    let code = u32::try_from(wparam).ok()?;
    match msg {
        WM_WTSSESSION_CHANGE
            if [
                WTS_SESSION_LOCK,
                WTS_CONSOLE_DISCONNECT,
                WTS_REMOTE_DISCONNECT,
            ]
            .contains(&code) =>
        {
            Some(OsEvent::SessionLocked)
        }
        WM_POWERBROADCAST if code == PBT_APMSUSPEND => Some(OsEvent::Suspending),
        _ => None,
    }
}

thread_local! {
    /// Where the window procedure delivers events (it runs on the watcher thread).
    static SINK: RefCell<Option<(mpsc::Sender<OsEvent>, egui::Context)>> = const { RefCell::new(None) };
}

#[allow(unsafe_code)]
mod imp {
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::RemoteDesktop::{
        NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, RegisterClassW,
        TranslateMessage, WNDCLASSW,
    };

    use super::*;

    pub fn run(tx: mpsc::Sender<OsEvent>, ctx: egui::Context) {
        SINK.with(|s| *s.borrow_mut() = Some((tx, ctx)));
        let class: Vec<u16> = WINDOW_CLASS.encode_utf16().chain([0]).collect();
        // SAFETY: plain Win32 calls with valid, NUL-terminated strings that outlive them; the
        // window and its procedure live on this thread, which runs the message loop.
        unsafe {
            let instance = GetModuleHandleW(null());
            let wc = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                ..std::mem::zeroed()
            };
            if RegisterClassW(&wc) == 0 {
                tracing::warn!(
                    "cannot register the OS events window: {}",
                    std::io::Error::last_os_error()
                );
                return;
            }
            // Top-level but never shown: no taskbar button, no Alt+Tab entry.
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                class.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            if hwnd.is_null() {
                tracing::warn!(
                    "cannot create the OS events window: {}",
                    std::io::Error::last_os_error()
                );
                return;
            }
            if WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) == 0 {
                tracing::warn!(
                    "no Windows lock notifications: {}",
                    std::io::Error::last_os_error()
                );
            }
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    unsafe extern "system" fn window_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if let Some(event) = event_for(msg, wparam) {
            tracing::info!(?event, "Windows session event");
            SINK.with(|s| {
                if let Some((tx, ctx)) = &*s.borrow() {
                    let _ = tx.send(event);
                    ctx.request_repaint();
                }
            });
        }
        // SAFETY: the default handling for every message.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND, WM_POWERBROADCAST, WM_WTSSESSION_CHANGE,
        WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
    };

    #[test]
    fn messages_map_to_events() {
        let lock = WTS_SESSION_LOCK as usize;
        assert_eq!(
            event_for(WM_WTSSESSION_CHANGE, lock),
            Some(OsEvent::SessionLocked)
        );
        assert_eq!(
            event_for(WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK as usize),
            None
        );
        assert_eq!(
            event_for(WM_POWERBROADCAST, PBT_APMSUSPEND as usize),
            Some(OsEvent::Suspending)
        );
        assert_eq!(
            event_for(WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC as usize),
            None
        );
        assert_eq!(event_for(0x0100, lock), None);
    }
}
