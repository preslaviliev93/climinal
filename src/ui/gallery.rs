//! Developer "theme gallery": every glass component in every theme, with a live theme switcher.
//! Opened with `--gallery` or F12 in debug builds.

use eframe::egui::{self, Rect, Vec2};
use egui_phosphor::regular as icon;

use super::glass;
use super::theme::{Theme, ThemeRegistry};

/// Draws the gallery inside `rect`. Returns a theme name if the user picked another one.
pub fn show(
    ui: &mut egui::Ui,
    rect: Rect,
    theme: &Theme,
    registry: &ThemeRegistry,
) -> Option<String> {
    let mut picked = None;
    glass::panel(ui.painter(), rect, theme);
    let inner = rect.shrink(20.0);
    ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
        ui.horizontal(|ui| {
            ui.heading("Theme gallery");
            ui.add_space(16.0);
            egui::ComboBox::from_id_salt("gallery_theme")
                .selected_text(&theme.name)
                .show_ui(ui, |ui| {
                    for name in registry.names() {
                        if ui.selectable_label(name == theme.name, name).clicked() {
                            picked = Some(name.to_owned());
                        }
                    }
                });
            ui.label(if theme.glass { "glass" } else { "solid" });
        });
        ui.add_space(12.0);

        glass::section_label(ui, "Buttons", theme);
        ui.horizontal(|ui| {
            glass::button(ui, Some(icon::PLUS), "New tab", theme);
            glass::button(ui, Some(icon::PLUGS_CONNECTED), "Connect", theme);
            glass::button(ui, None, "Cancel", theme);
            glass::button(ui, Some(icon::GEAR_SIX), "", theme);
        });
        ui.add_space(12.0);

        glass::section_label(ui, "Tabs", theme);
        ui.horizontal(|ui| {
            glass::tab(ui, icon::TERMINAL_WINDOW, "PowerShell", false, theme);
            glass::tab(ui, icon::HARD_DRIVES, "web-1", true, theme);
            glass::tab(ui, icon::LINUX_LOGO, "Ubuntu (WSL)", false, theme);
        });
        ui.add_space(12.0);

        glass::section_label(ui, "Panels", theme);
        let (row, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 110.0), egui::Sense::hover());
        let w = (row.width() - 20.0) / 3.0;
        for i in 0..3 {
            let r = Rect::from_min_size(
                row.min + Vec2::new(i as f32 * (w + 10.0), 0.0),
                Vec2::new(w, row.height()),
            );
            glass::panel(ui.painter(), r.shrink(4.0), theme);
        }
        ui.add_space(12.0);

        glass::section_label(ui, "Text & colours", theme);
        ui.horizontal(|ui| {
            for (label, c) in [
                ("text", theme.text),
                ("dim", theme.text_dim),
                ("faint", theme.text_faint),
                ("accent", theme.accent),
                ("accent text", theme.accent_fg_hex()),
                ("success", theme.success),
                ("warning", theme.warning),
                ("danger", theme.danger),
            ] {
                ui.colored_label(c.color(), label);
                ui.add_space(8.0);
            }
        });
        ui.add_space(12.0);

        glass::section_label(ui, "egui widgets (themed)", theme);
        ui.horizontal(|ui| {
            let mut text = String::from("user@host:22");
            ui.text_edit_singleline(&mut text);
            let mut on = true;
            ui.checkbox(&mut on, "Save password");
            let _ = ui.button("egui button");
            ui.hyperlink_to("link", "https://example.invalid");
        });
        ui.add_space(12.0);

        glass::section_label(ui, "Terminal area", theme);
        let (term, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 70.0), egui::Sense::hover());
        ui.painter()
            .rect_filled(term, theme.widget_radius(), theme.terminal_background());
        ui.painter().text(
            term.min + Vec2::new(12.0, 12.0),
            egui::Align2::LEFT_TOP,
            "deploy@web-1:~$ htop",
            egui::FontId::monospace(theme.size.body),
            theme.terminal_fg.color(),
        );
    });
    picked
}
