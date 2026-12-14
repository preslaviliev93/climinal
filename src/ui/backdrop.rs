//! The OS-level glass backdrop (Windows 11 Acrylic / Mica) and fallback detection.
//! See docs/ARCHITECTURE.md → "Visual design".

use raw_window_handle::HasWindowHandle;

/// What the window ended up with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backdrop {
    /// Blurred desktop behind the window (strongest glass).
    Acrylic,
    /// Wallpaper-tinted material (subtler).
    Mica,
    /// No OS backdrop: draw an opaque window.
    Solid(SolidReason),
}

impl Backdrop {
    pub fn is_glass(self) -> bool {
        !matches!(self, Backdrop::Solid(_))
    }

    pub fn label(self) -> &'static str {
        match self {
            Backdrop::Acrylic => "Acrylic",
            Backdrop::Mica => "Mica",
            Backdrop::Solid(r) => r.label(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SolidReason {
    /// The user chose `backdrop = "none"`.
    UserChoice,
    /// Windows older than 11 22H2 (or not Windows at all).
    UnsupportedOs,
    /// "Transparency effects" is turned off in Windows settings.
    TransparencyOff,
    /// Running over Remote Desktop, where the blur is expensive or unavailable.
    RemoteSession,
    /// The DWM call failed.
    ApplyFailed,
}

impl SolidReason {
    pub fn label(self) -> &'static str {
        match self {
            SolidReason::UserChoice => "Solid (chosen)",
            SolidReason::UnsupportedOs => "Solid (needs Windows 11 22H2+)",
            SolidReason::TransparencyOff => "Solid (transparency effects off)",
            SolidReason::RemoteSession => "Solid (remote desktop)",
            SolidReason::ApplyFailed => "Solid (backdrop failed)",
        }
    }
}

/// Windows 11 22H2: first build with the DWM system-backdrop API that doesn't lag on resize.
const MIN_BUILD_SYSTEM_BACKDROP: u32 = 22621;

/// The system facts that decide whether glass is possible.
#[derive(Debug, Clone, Copy)]
pub struct SystemInfo {
    /// Windows build number, if running on Windows.
    pub windows_build: Option<u32>,
    pub remote_session: bool,
    pub transparency_effects: bool,
}

impl SystemInfo {
    pub fn current() -> Self {
        #[cfg(windows)]
        {
            Self {
                windows_build: win::windows_build(),
                remote_session: win::is_remote_session(),
                transparency_effects: win::transparency_effects_enabled(),
            }
        }
        #[cfg(not(windows))]
        {
            Self {
                windows_build: None,
                remote_session: false,
                transparency_effects: false,
            }
        }
    }
}

/// Decides what the window should get from the user's preference ("auto" | "acrylic" | "mica" |
/// "none") and the system, without applying anything.
pub fn decide(preference: &str) -> Backdrop {
    decide_with(preference, SystemInfo::current())
}

pub fn decide_with(preference: &str, sys: SystemInfo) -> Backdrop {
    if preference.eq_ignore_ascii_case("none") {
        return Backdrop::Solid(SolidReason::UserChoice);
    }
    if sys
        .windows_build
        .is_none_or(|b| b < MIN_BUILD_SYSTEM_BACKDROP)
    {
        return Backdrop::Solid(SolidReason::UnsupportedOs);
    }
    if sys.remote_session {
        return Backdrop::Solid(SolidReason::RemoteSession);
    }
    if !sys.transparency_effects {
        return Backdrop::Solid(SolidReason::TransparencyOff);
    }
    if preference.eq_ignore_ascii_case("mica") {
        Backdrop::Mica
    } else {
        Backdrop::Acrylic
    }
}

/// How far (in points) a maximized undecorated window hangs past the screen edges.
/// Windows keeps the invisible resize frame outside the monitor when maximizing, so content must
/// be inset by this much or the title bar and buttons get clipped.
pub fn maximized_inset(pixels_per_point: f32) -> f32 {
    #[cfg(windows)]
    {
        win::frame_thickness_px(pixels_per_point * 96.0) / pixels_per_point
    }
    #[cfg(not(windows))]
    {
        let _ = pixels_per_point;
        0.0
    }
}

/// Applies the decided backdrop to the native window. Falls back to solid if the call fails.
pub fn apply(window: &impl HasWindowHandle, wanted: Backdrop, dark: bool) -> Backdrop {
    #[cfg(windows)]
    win::remember_main(window);
    apply_to(window, wanted, dark)
}

fn apply_to(window: &impl HasWindowHandle, wanted: Backdrop, dark: bool) -> Backdrop {
    if wanted.is_glass() {
        set_dark_mode(window, dark);
    }
    let result = match wanted {
        Backdrop::Acrylic => window_vibrancy::apply_acrylic(window, None),
        Backdrop::Mica => window_vibrancy::apply_mica(window, Some(dark)),
        Backdrop::Solid(_) => return wanted,
    };
    match result {
        Ok(()) => {
            #[cfg(windows)]
            win::round_corners(window);
            wanted
        }
        Err(e) => {
            tracing::warn!(error = %e, "cannot apply window backdrop, falling back to solid");
            Backdrop::Solid(SolidReason::ApplyFailed)
        }
    }
}

/// Changes a running window's backdrop from `from` to `to` (the window must have been created
/// transparent for glass to show). Returns what it got.
pub fn switch(window: &impl HasWindowHandle, from: Backdrop, to: Backdrop, dark: bool) -> Backdrop {
    let cleared = match from {
        Backdrop::Acrylic => window_vibrancy::clear_acrylic(window),
        Backdrop::Mica => window_vibrancy::clear_mica(window),
        Backdrop::Solid(_) => Ok(()),
    };
    if let Err(e) = cleared {
        tracing::warn!(error = %e, "cannot clear the window backdrop");
    }
    apply(window, to, dark)
}

/// Tells DWM whether the window is dark. The glass (Acrylic and Mica) is tinted by this, not
/// by Windows' app mode, so a light theme on a dark Windows needs it to get light glass.
pub fn set_dark_mode(window: &impl HasWindowHandle, dark: bool) {
    #[cfg(windows)]
    win::set_dark_mode(window, dark);
    #[cfg(not(windows))]
    let _ = (window, dark);
}

/// A dialog opened as a window of its own (titled `title`, made by this thread) gets the main
/// window's glass and belongs to it (or to the dialog it opened over): it stays above it, has no
/// taskbar button and minimizes with it. False while the window isn't there yet.
pub fn adopt_dialog(title: &str, wanted: Backdrop, dark: bool) -> bool {
    #[cfg(windows)]
    {
        win::adopt_dialog(title, wanted, dark)
    }
    #[cfg(not(windows))]
    {
        let _ = (title, wanted, dark);
        false
    }
}

/// Undecorated windows don't get Windows 11's rounded corners automatically; ask DWM for them.
/// Also used for solid windows.
pub fn round_corners(window: &impl HasWindowHandle) {
    #[cfg(windows)]
    win::round_corners(window);
    #[cfg(not(windows))]
    let _ = window;
}

// Win32 FFI needs `unsafe`; it is confined to this module, and each block has a SAFETY note.
#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
        DwmSetWindowAttribute,
    };
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
    };
    use windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXPADDEDBORDER, SM_CXSIZEFRAME, SM_REMOTESESSION,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn reg_dword(root: HKEY, key: &str, value: &str) -> Option<u32> {
        let (key, value) = (wide(key), wide(value));
        let mut data: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        // SAFETY: valid null-terminated UTF-16 strings and a correctly sized output buffer.
        let rc = unsafe {
            RegGetValueW(
                root,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut data as *mut u32).cast(),
                &mut size,
            )
        };
        (rc == 0).then_some(data)
    }

    fn reg_string(root: HKEY, key: &str, value: &str) -> Option<String> {
        let (key, value) = (wide(key), wide(value));
        let mut buf = [0u16; 64];
        let mut size = std::mem::size_of_val(&buf) as u32;
        // SAFETY: valid null-terminated UTF-16 strings; `size` is the buffer size in bytes.
        let rc = unsafe {
            RegGetValueW(
                root,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if rc != 0 {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }

    pub fn windows_build() -> Option<u32> {
        reg_string(
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
            "CurrentBuildNumber",
        )?
        .trim()
        .parse()
        .ok()
    }

    pub fn transparency_effects_enabled() -> bool {
        // Missing value means the default, which is "on".
        reg_dword(
            HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "EnableTransparency",
        )
        .is_none_or(|v| v != 0)
    }

    pub fn is_remote_session() -> bool {
        // SAFETY: plain query with a valid constant.
        unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 }
    }

    pub fn frame_thickness_px(dpi: f32) -> f32 {
        let dpi = dpi.round() as u32;
        // SAFETY: plain queries with valid constants.
        let px = unsafe {
            GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi)
                + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
        };
        px.max(0) as f32
    }

    pub fn set_dark_mode(window: &impl HasWindowHandle, dark: bool) {
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(h) = handle.as_raw() else {
            return;
        };
        let value: i32 = dark.into();
        // SAFETY: `h.hwnd` is the live window handle; the attribute takes a 4-byte BOOL.
        unsafe {
            DwmSetWindowAttribute(
                h.hwnd.get() as _,
                DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                (&value as *const i32).cast(),
                std::mem::size_of::<i32>() as u32,
            );
        }
    }

    use std::cell::RefCell;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumThreadWindows, GWLP_HWNDPARENT, GetWindowTextW, IsWindow, SetWindowLongPtrW,
    };

    /// The main window's handle, once its backdrop is applied.
    static MAIN: AtomicIsize = AtomicIsize::new(0);

    thread_local! {
        /// Dialog windows adopted so far, the newest last (dead ones are dropped on the way).
        static DIALOGS: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
    }

    fn hwnd_of(window: &impl HasWindowHandle) -> Option<isize> {
        match window.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
            _ => None,
        }
    }

    pub fn remember_main(window: &impl HasWindowHandle) {
        if let Some(h) = hwnd_of(window) {
            MAIN.store(h, Ordering::Relaxed);
        }
    }

    /// This thread's top-level window titled `title`.
    fn find_by_title(title: &str) -> Option<isize> {
        struct Search {
            want: Vec<u16>,
            found: isize,
        }
        unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> i32 {
            // SAFETY: `lparam` is the `Search` passed below, alive for the whole enumeration.
            let search = unsafe { &mut *(lparam as *mut Search) };
            let mut buf = [0u16; 256];
            // SAFETY: `hwnd` comes from the enumeration; the buffer length is passed.
            let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
            if len > 0 && buf[..len as usize] == search.want[..] {
                search.found = hwnd as isize;
                return 0;
            }
            1
        }
        let mut search = Search {
            want: title.encode_utf16().collect(),
            found: 0,
        };
        // SAFETY: the callback only reads window text and writes into `search`, which outlives
        // the call.
        unsafe {
            EnumThreadWindows(
                GetCurrentThreadId(),
                Some(each),
                &mut search as *mut Search as LPARAM,
            );
        }
        (search.found != 0).then_some(search.found)
    }

    pub fn adopt_dialog(title: &str, wanted: super::Backdrop, dark: bool) -> bool {
        let Some(hwnd) = find_by_title(title) else {
            return false;
        };
        let owner = DIALOGS.with(|d| {
            let mut d = d.borrow_mut();
            // SAFETY: IsWindow accepts any value and only says whether it is a live window.
            d.retain(|&h| h != hwnd && unsafe { IsWindow(h as HWND) } != 0);
            let owner = d.last().copied().unwrap_or(MAIN.load(Ordering::Relaxed));
            d.push(hwnd);
            owner
        });
        if owner != 0 {
            // SAFETY: both are live top-level windows of this thread; setting the owner keeps the
            // dialog above it and off the taskbar.
            unsafe {
                SetWindowLongPtrW(hwnd as HWND, GWLP_HWNDPARENT, owner);
            }
        }
        let Some(raw) = std::num::NonZeroIsize::new(hwnd) else {
            return false;
        };
        let raw = RawWindowHandle::Win32(raw_window_handle::Win32WindowHandle::new(raw));
        // SAFETY: the handle is a live window of this thread for the duration of these calls.
        let handle = unsafe { raw_window_handle::WindowHandle::borrow_raw(raw) };
        super::apply_to(&handle, wanted, dark);
        true
    }

    pub fn round_corners(window: &impl HasWindowHandle) {
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(h) = handle.as_raw() else {
            return;
        };
        let pref = DWMWCP_ROUND;
        // SAFETY: `h.hwnd` is the live window handle; the attribute takes a 4-byte enum value.
        unsafe {
            DwmSetWindowAttribute(
                h.hwnd.get() as _,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                (&pref as *const i32).cast(),
                std::mem::size_of::<i32>() as u32,
            );
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn reads_windows_build() {
            let build = super::windows_build().expect("build number readable");
            assert!(build >= 10_000, "unexpected build {build}");
        }

        #[test]
        fn frame_thickness_is_plausible() {
            let px = super::frame_thickness_px(96.0);
            assert!((4.0..=16.0).contains(&px), "unexpected frame {px}px");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIN11: SystemInfo = SystemInfo {
        windows_build: Some(26100),
        remote_session: false,
        transparency_effects: true,
    };

    #[test]
    fn auto_picks_acrylic_on_capable_windows() {
        assert_eq!(decide_with("auto", WIN11), Backdrop::Acrylic);
        assert_eq!(decide_with("mica", WIN11), Backdrop::Mica);
    }

    #[test]
    fn user_can_force_solid() {
        assert_eq!(
            decide_with("none", WIN11),
            Backdrop::Solid(SolidReason::UserChoice)
        );
    }

    #[test]
    fn falls_back_when_unsupported() {
        let win10 = SystemInfo {
            windows_build: Some(19045),
            ..WIN11
        };
        assert_eq!(
            decide_with("auto", win10),
            Backdrop::Solid(SolidReason::UnsupportedOs)
        );
        let off = SystemInfo {
            transparency_effects: false,
            ..WIN11
        };
        assert_eq!(
            decide_with("acrylic", off),
            Backdrop::Solid(SolidReason::TransparencyOff)
        );
        let rdp = SystemInfo {
            remote_session: true,
            ..WIN11
        };
        assert_eq!(
            decide_with("auto", rdp),
            Backdrop::Solid(SolidReason::RemoteSession)
        );
        let other_os = SystemInfo {
            windows_build: None,
            ..WIN11
        };
        assert_eq!(
            decide_with("auto", other_os),
            Backdrop::Solid(SolidReason::UnsupportedOs)
        );
    }
}
