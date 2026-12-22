//! Windows session events the vault reacts to: the workstation locks (Win+L), the session is
//! disconnected (Remote Desktop, switch user), or the PC goes to sleep. The same hidden window
//! carries the notification area icon (T11.8): its menu opens a bookmark or a shell.
//!
//! eframe doesn't pass these messages on, so a hidden top-level window on its own thread
//! receives them (a top-level window, because power broadcasts skip message-only windows).

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use eframe::egui;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OsEvent {
    /// Win+L, switch user, Remote Desktop disconnect.
    SessionLocked,
    /// Sleep or hibernate.
    Suspending,
    /// The notification area icon or its menu was used.
    Tray(TrayEvent),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayEvent {
    /// The icon was clicked: bring the window up.
    Show,
    /// A bookmark (by id) was picked from the menu.
    Bookmark(String),
    /// "New shell".
    NewShell,
}

/// What the notification area shows: the icon at all, and the bookmarks in its menu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrayMenu {
    pub shown: bool,
    /// `(id, label)`, in the order shown; at most [`TRAY_MAX_BOOKMARKS`].
    pub bookmarks: Vec<(String, String)>,
}

/// Bookmarks the tray menu lists at most (a menu taller than the screen helps nobody).
pub const TRAY_MAX_BOOKMARKS: usize = 40;

/// The app's handle on the icon: give it a [`TrayMenu`] whenever the setting or the bookmarks
/// change. Dropping it (the app closing) takes the icon away.
pub struct Tray {
    menu: Arc<Mutex<TrayMenu>>,
    /// The hidden window, once it exists (0 before, and if it never does).
    hwnd: Arc<AtomicIsize>,
    /// The icon is in the tray now (set by the window thread).
    added: Arc<AtomicBool>,
}

impl Tray {
    /// Whether the icon is in the notification area right now.
    #[allow(dead_code)] // diagnostics and tests
    pub fn shown(&self) -> bool {
        self.added.load(Ordering::Acquire)
    }

    pub fn set(&self, menu: TrayMenu) {
        *self.menu.lock().unwrap_or_else(|e| e.into_inner()) = menu;
        imp::post_sync(self.hwnd.load(Ordering::Acquire));
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.menu.lock().unwrap_or_else(|e| e.into_inner()).shown = false;
        // Synchronously: the process may exit right after, and a stale icon would stay in the
        // tray until the pointer passes over it.
        imp::send_sync(self.hwnd.load(Ordering::Acquire));
    }
}

/// The window class; probes find the window by it.
pub const WINDOW_CLASS: &str = "climinal-os-events";

/// Starts watching. Events arrive on the receiver; `ctx` is repainted for each one.
pub fn watch(ctx: egui::Context) -> (mpsc::Receiver<OsEvent>, Tray) {
    let (tx, rx) = mpsc::channel();
    let tray = Tray {
        menu: Arc::new(Mutex::new(TrayMenu::default())),
        hwnd: Arc::new(AtomicIsize::new(0)),
        added: Arc::new(AtomicBool::new(false)),
    };
    let (menu, hwnd, added) = (
        Arc::clone(&tray.menu),
        Arc::clone(&tray.hwnd),
        Arc::clone(&tray.added),
    );
    let spawned = std::thread::Builder::new()
        .name("os events".into())
        .spawn(move || imp::run(tx, ctx, menu, hwnd, added));
    if let Err(e) = spawned {
        tracing::warn!("cannot watch for Windows lock and sleep: {e}");
    }
    (rx, tray)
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

/// Menu command ids: the fixed entries, then the bookmarks from [`MENU_BOOKMARK_BASE`].
const MENU_SHOW: usize = 1;
const MENU_NEW_SHELL: usize = 2;
const MENU_BOOKMARK_BASE: usize = 100;

/// What a chosen menu command means.
fn tray_command(cmd: usize, menu: &TrayMenu) -> Option<TrayEvent> {
    match cmd {
        MENU_SHOW => Some(TrayEvent::Show),
        MENU_NEW_SHELL => Some(TrayEvent::NewShell),
        c if c >= MENU_BOOKMARK_BASE => menu
            .bookmarks
            .get(c - MENU_BOOKMARK_BASE)
            .map(|(id, _)| TrayEvent::Bookmark(id.clone())),
        _ => None,
    }
}

struct Sink {
    tx: mpsc::Sender<OsEvent>,
    ctx: egui::Context,
    menu: Arc<Mutex<TrayMenu>>,
    /// The icon is in the tray now (shared with [`Tray::shown`]).
    added: Arc<AtomicBool>,
}

thread_local! {
    /// Where the window procedure delivers events (it runs on the watcher thread).
    static SINK: RefCell<Option<Sink>> = const { RefCell::new(None) };
}

#[allow(unsafe_code)]
mod imp {
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::RemoteDesktop::{
        NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
    };
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_SETVERSION,
        NIN_SELECT, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
        DispatchMessageW, GetCursorPos, GetMessageW, IDI_APPLICATION, LoadIconW, MF_GRAYED,
        MF_SEPARATOR, MF_STRING, MSG, PostMessageW, RegisterClassW, RegisterWindowMessageW,
        SendMessageW, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
        TrackPopupMenu, TranslateMessage, WM_APP, WM_CONTEXTMENU, WM_LBUTTONUP, WM_NULL,
        WM_RBUTTONUP, WNDCLASSW,
    };

    use super::*;

    /// The icon's callback message, and the app's "the menu changed".
    const WM_TRAY: u32 = WM_APP + 1;
    const WM_SYNC: u32 = WM_APP + 2;
    const ICON_ID: u32 = 1;

    thread_local! {
        /// Explorer's "I restarted, add your icons again" message, registered by name.
        static WM_TASKBAR_CREATED: u32 = {
            let name: Vec<u16> = "TaskbarCreated".encode_utf16().chain([0]).collect();
            // SAFETY: a NUL-terminated string that outlives the call.
            unsafe { RegisterWindowMessageW(name.as_ptr()) }
        };
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    /// Asks the window thread to look at the menu again (no-op before the window exists: it
    /// reads the menu when it comes up).
    pub fn post_sync(hwnd: isize) {
        if hwnd != 0 {
            // SAFETY: posting to a window of ours; a dead window makes this a no-op.
            unsafe { PostMessageW(hwnd as HWND, WM_SYNC, 0, 0) };
        }
    }

    /// Like [`post_sync`] but waits until it is done.
    pub fn send_sync(hwnd: isize) {
        if hwnd != 0 {
            // SAFETY: as above; the window thread is in its message loop, not waiting on us.
            unsafe { SendMessageW(hwnd as HWND, WM_SYNC, 0, 0) };
        }
    }

    pub fn run(
        tx: mpsc::Sender<OsEvent>,
        ctx: egui::Context,
        menu: Arc<Mutex<TrayMenu>>,
        shared_hwnd: Arc<AtomicIsize>,
        added: Arc<AtomicBool>,
    ) {
        SINK.with(|s| {
            *s.borrow_mut() = Some(Sink {
                tx,
                ctx,
                menu,
                added,
            })
        });
        let class = wide(WINDOW_CLASS);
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
            shared_hwnd.store(hwnd as isize, Ordering::Release);
            sync_icon(hwnd);
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
        // SAFETY: all-zero is a valid NOTIFYICONDATAW.
        let mut d: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        d.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        d.hWnd = hwnd;
        d.uID = ICON_ID;
        d
    }

    /// Adds or removes the icon as the shared menu says.
    unsafe fn sync_icon(hwnd: HWND) {
        let (shown, added) = SINK.with(|s| {
            let s = s.borrow();
            let s = s.as_ref();
            (
                s.is_some_and(|s| s.menu.lock().unwrap_or_else(|e| e.into_inner()).shown),
                s.is_some_and(|s| s.added.load(Ordering::Acquire)),
            )
        });
        if shown == added {
            return;
        }
        let ok = if shown {
            // SAFETY: resource 1 is the exe's icon (build.rs); the stock icon if a build lacks it.
            let mut icon = unsafe { LoadIconW(GetModuleHandleW(null()), 1 as _) };
            if icon.is_null() {
                icon = unsafe { LoadIconW(null_mut(), IDI_APPLICATION) };
            }
            let mut d = icon_data(hwnd);
            d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
            d.uCallbackMessage = WM_TRAY;
            d.hIcon = icon;
            let tip = wide("climinal");
            d.szTip[..tip.len()].copy_from_slice(&tip);
            // SAFETY: `d` is fully initialised for NIM_ADD.
            let added = unsafe { Shell_NotifyIconW(NIM_ADD, &d) } != 0;
            if added {
                d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                // SAFETY: the same data, now with the version in the union.
                unsafe { Shell_NotifyIconW(NIM_SETVERSION, &d) };
            }
            added
        } else {
            let d = icon_data(hwnd);
            // SAFETY: hWnd + uID name the icon to delete.
            unsafe { Shell_NotifyIconW(NIM_DELETE, &d) != 0 }
        };
        if ok {
            SINK.with(|s| {
                if let Some(s) = s.borrow().as_ref() {
                    s.added.store(shown, Ordering::Release);
                }
            });
        } else {
            let err = std::io::Error::last_os_error();
            #[cfg(test)]
            eprintln!("notification area icon not changed (shown={shown}): {err}");
            tracing::debug!(shown, "notification area icon not changed: {err}");
        }
    }

    /// The popup menu at the pointer; returns what was picked.
    unsafe fn popup(hwnd: HWND, x: i32, y: i32) -> Option<TrayEvent> {
        let menu = SINK.with(|s| {
            s.borrow()
                .as_ref()
                .map(|s| s.menu.lock().unwrap_or_else(|e| e.into_inner()).clone())
        })?;
        // SAFETY: menu handles of ours, destroyed below; strings outlive their AppendMenuW.
        unsafe {
            let h = CreatePopupMenu();
            if h.is_null() {
                return None;
            }
            let strings: Vec<Vec<u16>> = menu.bookmarks.iter().map(|(_, l)| wide(l)).collect();
            let open = wide("Open climinal");
            AppendMenuW(h, MF_STRING, MENU_SHOW, open.as_ptr());
            AppendMenuW(h, MF_SEPARATOR, 0, null());
            if strings.is_empty() {
                let none = wide("No bookmarks yet");
                AppendMenuW(h, MF_STRING | MF_GRAYED, 0, none.as_ptr());
            }
            for (i, label) in strings.iter().enumerate() {
                AppendMenuW(h, MF_STRING, MENU_BOOKMARK_BASE + i, label.as_ptr());
            }
            AppendMenuW(h, MF_SEPARATOR, 0, null());
            let shell = wide("New shell");
            AppendMenuW(h, MF_STRING, MENU_NEW_SHELL, shell.as_ptr());
            // Without this the menu stays when the user clicks elsewhere (a Windows rule for
            // menus of windows that are not in front); WM_NULL after it is the other half.
            SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                h,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
                x,
                y,
                0,
                hwnd,
                null(),
            );
            PostMessageW(hwnd, WM_NULL, 0, 0);
            DestroyMenu(h);
            tray_command(cmd as usize, &menu)
        }
    }

    fn deliver(event: OsEvent) {
        SINK.with(|s| {
            if let Some(s) = &*s.borrow() {
                let _ = s.tx.send(event);
                s.ctx.request_repaint();
            }
        });
    }

    unsafe extern "system" fn window_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_SYNC || WM_TASKBAR_CREATED.with(|m| *m == msg) {
            if msg != WM_SYNC {
                // Explorer came back without our icon: add it again.
                SINK.with(|s| {
                    if let Some(s) = s.borrow().as_ref() {
                        s.added.store(false, Ordering::Release);
                    }
                });
            }
            // SAFETY: on the window's own thread.
            unsafe { sync_icon(hwnd) };
            return 0;
        }
        if msg == WM_TRAY {
            // NOTIFYICON_VERSION_4: the event is the low word of lparam, the pointer is in wparam.
            let event = (lparam & 0xffff) as u32;
            let (mut x, mut y) = (
                (wparam & 0xffff) as i16 as i32,
                (wparam >> 16) as i16 as i32,
            );
            match event {
                NIN_SELECT | WM_LBUTTONUP => deliver(OsEvent::Tray(TrayEvent::Show)),
                WM_CONTEXTMENU | WM_RBUTTONUP => {
                    if event == WM_RBUTTONUP {
                        let mut p = POINT { x: 0, y: 0 };
                        // SAFETY: `p` is a valid POINT to write to.
                        if unsafe { GetCursorPos(&mut p) } != 0 {
                            (x, y) = (p.x, p.y);
                        }
                    }
                    // SAFETY: on the window's own thread.
                    if let Some(picked) = unsafe { popup(hwnd, x, y) } {
                        deliver(OsEvent::Tray(picked));
                    }
                }
                _ => {}
            }
            return 0;
        }
        if let Some(event) = event_for(msg, wparam) {
            tracing::info!(?event, "Windows session event");
            deliver(event);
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

    #[test]
    fn menu_commands_map_to_tray_events() {
        let menu = TrayMenu {
            shown: true,
            bookmarks: vec![("b1".into(), "web-1".into()), ("b2".into(), "db".into())],
        };
        assert_eq!(tray_command(MENU_SHOW, &menu), Some(TrayEvent::Show));
        assert_eq!(
            tray_command(MENU_NEW_SHELL, &menu),
            Some(TrayEvent::NewShell)
        );
        assert_eq!(
            tray_command(MENU_BOOKMARK_BASE + 1, &menu),
            Some(TrayEvent::Bookmark("b2".into()))
        );
        assert_eq!(tray_command(MENU_BOOKMARK_BASE + 2, &menu), None);
        assert_eq!(tray_command(0, &menu), None, "the menu was dismissed");
    }

    /// The icon comes and goes with the menu's `shown`, with no window of ours in front
    /// (a hidden window and a tray icon need no desktop interaction).
    #[test]
    fn the_icon_follows_the_menu() {
        let (_rx, tray) = watch(egui::Context::default());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while tray.hwnd.load(Ordering::Acquire) == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_ne!(tray.hwnd.load(Ordering::Acquire), 0, "the window came up");
        let until = |want: bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while tray.shown() != want && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            tray.shown() == want
        };
        assert!(!tray.shown());
        tray.set(TrayMenu {
            shown: true,
            bookmarks: vec![("b1".into(), "web-1".into())],
        });
        assert!(until(true), "the icon was added");
        tray.set(TrayMenu::default());
        assert!(until(false), "the icon was removed");
        // Dropping the handle with the icon shown takes it away too.
        tray.set(TrayMenu {
            shown: true,
            bookmarks: Vec::new(),
        });
        assert!(until(true));
        let added = Arc::clone(&tray.added);
        drop(tray);
        assert!(!added.load(Ordering::Acquire), "gone with the handle");
    }
}
