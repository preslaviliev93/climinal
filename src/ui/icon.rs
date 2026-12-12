//! The app icon at runtime.

use std::sync::Arc;

use eframe::egui;
use raw_window_handle::HasWindowHandle;

/// 256 px PNG, used by eframe for the window (and on non-Windows platforms).
pub fn window_icon() -> Option<Arc<egui::IconData>> {
    match eframe::icon_data::from_png_bytes(include_bytes!("../../assets/icon/climinal-256.png")) {
        Ok(icon) => Some(Arc::new(icon)),
        Err(e) => {
            tracing::warn!("cannot decode the app icon: {e}");
            None
        }
    }
}

/// The icon as an egui texture, for drawing in our own title bar (48 px, shown at ~18 pt so it
/// stays sharp up to 250% scaling).
pub fn titlebar_texture(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let icon =
        eframe::icon_data::from_png_bytes(include_bytes!("../../assets/icon/climinal-48.png"))
            .ok()?;
    let image = egui::ColorImage::from_rgba_unmultiplied(
        [icon.width as usize, icon.height as usize],
        &icon.rgba,
    );
    Some(ctx.load_texture("app-icon", image, egui::TextureOptions::LINEAR))
}

/// On Windows, replace the window's icons with the hand-tuned layers of the `.ico` embedded in the
/// exe (resource ID 1, see build.rs), at the exact sizes Windows asks for. A single scaled PNG
/// looks blurry at 16-32 px in the taskbar and title bar.
pub fn use_exe_icon(window: &impl HasWindowHandle) {
    #[cfg(windows)]
    win::use_exe_icon(window);
    #[cfg(not(windows))]
    let _ = window;
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW, SM_CXICON,
        SM_CXSMICON, SendMessageW, WM_SETICON,
    };

    const APP_ICON_ID: u16 = 1;

    pub fn use_exe_icon(window: &impl HasWindowHandle) {
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(h) = handle.as_raw() else {
            return;
        };
        let hwnd = h.hwnd.get() as _;
        for (which, metric) in [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)] {
            // SAFETY: GetModuleHandleW(null) is this exe; MAKEINTRESOURCE(1) is passed as an
            // integer pointer as the API expects; the HWND is live for the duration of the call.
            unsafe {
                let size = GetSystemMetrics(metric);
                let icon = LoadImageW(
                    GetModuleHandleW(std::ptr::null()),
                    APP_ICON_ID as usize as *const u16,
                    IMAGE_ICON,
                    size,
                    size,
                    LR_DEFAULTCOLOR,
                );
                if icon.is_null() {
                    tracing::debug!(size, "no embedded icon resource (debug build without rc?)");
                    continue;
                }
                SendMessageW(hwnd, WM_SETICON, which as usize, icon as isize);
            }
        }
    }
}
