//! Motion: the short fades and slides (hover, switches, a dialog opening, a tab growing in, the
//! pane focus ring moving). All of it follows Windows' "Animation effects" switch (Settings >
//! Accessibility > Visual effects): off there, every animation jumps to its end at once.
//!
//! Nothing here runs while idle: egui repaints only while a value is between its ends.

use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui;

/// The usual length of a fade or slide.
pub const SECS: f32 = 0.12;

/// Windows' setting, read by the app now and then (`refresh_from_windows`).
static ENABLED: AtomicBool = AtomicBool::new(true);

/// A context whose animations are off whatever Windows says (tests, `set_off`).
fn off_key() -> egui::Id {
    egui::Id::unique("climinal-motion-off")
}

/// Whether animations run for this context.
pub fn enabled(ctx: &egui::Context) -> bool {
    ENABLED.load(Ordering::Relaxed) && !ctx.data(|d| d.get_temp::<bool>(off_key())).unwrap_or(false)
}

/// Turns this context's animations off (or on again) regardless of Windows (tests click where
/// things will be once they have moved).
#[cfg(test)]
pub fn set_off(ctx: &egui::Context, off: bool) {
    ctx.data_mut(|d| d.insert_temp(off_key(), off));
}

/// Takes Windows' "Animation effects" setting over. Cheap; the app calls it about once a second.
pub fn refresh_from_windows() {
    ENABLED.store(windows_animations_enabled(), Ordering::Relaxed);
}

/// `secs` while animations are on, 0 when off (egui then jumps to the target).
pub fn secs(ctx: &egui::Context, secs: f32) -> f32 {
    if enabled(ctx) { secs } else { 0.0 }
}

/// `ctx.animate_bool_with_time`, gated by the setting.
pub fn animate(ctx: &egui::Context, id: egui::Id, value: bool, secs: f32) -> f32 {
    ctx.animate_bool_with_time(id, value, self::secs(ctx, secs))
}

/// A value that starts at 0 on the first frame `id` is drawn (or drawn again after a gap) and
/// goes to 1 over `secs`: a fade or a grow-in. Call it every frame the thing is drawn.
pub fn appear(ctx: &egui::Context, id: egui::Id, secs: f32) -> f32 {
    if newly_drawn(ctx, id) && enabled(ctx) {
        // Seed at 0, then animate towards 1 from there.
        ctx.animate_bool_with_time(id, false, 0.0);
    }
    animate(ctx, id, true, secs)
}

/// Marks `id` as drawn this frame without animating: what is on screen when a view first opens
/// doesn't fade in.
pub fn settle(ctx: &egui::Context, id: egui::Id) {
    newly_drawn(ctx, id);
    ctx.animate_bool_with_time(id, true, 0.0);
}

/// True when `id` wasn't drawn last frame (bookkeeping by pass number).
fn newly_drawn(ctx: &egui::Context, id: egui::Id) -> bool {
    let key = id.with("motion-pass");
    let pass = ctx.cumulative_pass_nr();
    let last = ctx.data(|d| d.get_temp::<u64>(key));
    ctx.data_mut(|d| d.insert_temp(key, pass));
    last.is_none_or(|p| p + 1 < pass)
}

/// Windows' "Animation effects" (`SPI_GETCLIENTAREAANIMATION`); on when it can't be read.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn windows_animations_enabled() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
    };
    let mut on: i32 = 1;
    // SAFETY: a plain query; the buffer is a BOOL as the parameter asks for.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            std::ptr::from_mut(&mut on).cast(),
            0,
        )
    };
    ok == 0 || on != 0
}

#[cfg(not(windows))]
pub fn windows_animations_enabled() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs a frame at `time` and returns what `f` gives.
    fn frame<R>(ctx: &egui::Context, time: f64, f: impl FnOnce(&egui::Context) -> R) -> R {
        let input = egui::RawInput {
            time: Some(time),
            ..Default::default()
        };
        let mut f = Some(f);
        let mut r = None;
        let mut out = ctx.run_ui(input, |ui| {
            if let Some(f) = f.take() {
                r = Some(f(ui.ctx()));
            }
        });
        out.textures_delta.clear();
        r.unwrap()
    }

    #[test]
    fn appearing_ramps_up_and_a_gap_starts_it_over() {
        let ctx = egui::Context::default();
        let id = egui::Id::unique("thing");
        let first = frame(&ctx, 0.0, |c| appear(c, id, SECS));
        assert!(first < 0.5, "starts near 0, got {first}");
        let mut last = first;
        let mut t = 0.0;
        for _ in 0..40 {
            t += 0.02;
            let v = frame(&ctx, t, |c| appear(c, id, SECS));
            assert!(v >= last, "never goes back ({v} after {last})");
            last = v;
        }
        assert_eq!(last, 1.0);
        // Still drawn: stays at 1.
        assert_eq!(frame(&ctx, t + 0.02, |c| appear(c, id, SECS)), 1.0);
        // Not drawn for a frame, then drawn again: fades in again.
        frame(&ctx, t + 0.04, |_| ());
        assert!(frame(&ctx, t + 0.06, |c| appear(c, id, SECS)) < 0.5);
    }

    #[test]
    fn off_means_instant() {
        let ctx = egui::Context::default();
        set_off(&ctx, true);
        assert!(!enabled(&ctx));
        assert_eq!(secs(&ctx, SECS), 0.0);
        let id = egui::Id::unique("thing");
        assert_eq!(frame(&ctx, 0.0, |c| appear(c, id, SECS)), 1.0);
        assert_eq!(frame(&ctx, 0.1, |c| animate(c, id, false, SECS)), 0.0);
        set_off(&ctx, false);
        assert!(enabled(&ctx));
    }

    #[test]
    fn settled_things_do_not_fade_in() {
        let ctx = egui::Context::default();
        let id = egui::Id::unique("thing");
        frame(&ctx, 0.0, |c| settle(c, id));
        assert_eq!(frame(&ctx, 0.02, |c| appear(c, id, SECS)), 1.0);
    }

    #[test]
    fn windows_setting_reads() {
        // Only that the query works; the value is whatever this machine has.
        let _ = windows_animations_enabled();
    }
}
