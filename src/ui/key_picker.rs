//! The key picker: the known keys (with fingerprints, so look-alike keys can be told apart) plus
//! "Browse…". A dropdown in the bookmark editor ([`show`]); the menu of the sidebar's key button
//! ([`choices`]).

use eframe::egui::{self, RichText};

use crate::keys::catalog::{KeyCatalog, KeyInfo, KeySource};
use crate::ui::theme::Theme;

/// What happened in the picker this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Picked {
    pub changed: bool,
    /// "Browse…" was clicked: open a file dialog, then [`KeyCatalog::add_file`] and select it.
    pub browse: bool,
}

const AUTOMATIC: &str = "Automatic (agent, default keys)";

/// One line per key: name, type, short fingerprint.
fn line(info: &KeyInfo) -> String {
    let place = match info.source {
        KeySource::Vault(_) => " · vault",
        KeySource::File(_) => "",
    };
    format!(
        "{}  ·  {}  ·  {}{place}",
        info.name(),
        info.kind(),
        info.short_fingerprint()
    )
}

/// What `selected` logs in with, in words.
pub fn label(selected: Option<&KeySource>, catalog: &KeyCatalog) -> String {
    match selected {
        None => AUTOMATIC.to_owned(),
        Some(source) => match catalog.find(source) {
            Some(info) => line(info),
            None => match source {
                KeySource::Vault(name) => format!("{name} · vault (unlock to use)"),
                KeySource::File(_) => format!("{} (not found)", source.name()),
            },
        },
    }
}

pub fn show(
    ui: &mut egui::Ui,
    id_salt: &str,
    selected: &mut Option<KeySource>,
    catalog: &KeyCatalog,
    theme: &Theme,
) -> Picked {
    let mut picked = Picked::default();
    let text = label(selected.as_ref(), catalog);
    let full = selected
        .as_ref()
        .and_then(|s| catalog.find(s))
        .and_then(|i| i.fingerprint.clone());
    let combo = crate::ui::dialog::dropdown(id_salt, theme)
        .selected_text(text)
        .width(ui.available_width())
        .truncate()
        .height(320.0)
        .show_ui(ui, |ui| {
            ui.set_min_width(420.0);
            picked = choices(ui, selected, catalog, theme);
        });
    if let Some(fp) = full {
        combo.response.on_hover_text(fp);
    }
    if let Some(e) = &catalog.browse_error {
        ui.label(RichText::new(e).small().color(theme.danger.color()));
    }
    picked
}

/// The choices, for a menu or a dropdown: Automatic, each known key, then "Browse…".
pub fn choices(
    ui: &mut egui::Ui,
    selected: &mut Option<KeySource>,
    catalog: &KeyCatalog,
    theme: &Theme,
) -> Picked {
    let mut picked = Picked::default();
    if ui.selectable_label(selected.is_none(), AUTOMATIC).clicked() {
        picked.changed = selected.is_some();
        *selected = None;
    }
    let mut any = false;
    for info in catalog.keys() {
        any = true;
        let on = selected.as_ref() == Some(&info.source);
        let label = (
            RichText::new(info.name()).strong(),
            RichText::new(format!("  {}  ", info.kind())).color(theme.text_dim.color()),
            RichText::new(info.short_fingerprint())
                .monospace()
                .color(theme.text_dim.color()),
            match info.source {
                KeySource::Vault(_) => RichText::new("  vault").small().color(theme.accent.color()),
                KeySource::File(_) => RichText::new(""),
            },
        );
        let r = ui.selectable_label(on, label);
        let r = match &info.fingerprint {
            Some(fp) => r.on_hover_text(format!("{fp}\n{}", info.source.place())),
            None => r,
        };
        if r.clicked() && !on {
            *selected = Some(info.source.clone());
            picked.changed = true;
        }
    }
    if catalog.scanning() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new("Looking in ~/.ssh…").color(theme.text_dim.color()));
        });
    } else if !any {
        ui.label(RichText::new("No keys found in ~/.ssh").color(theme.text_dim.color()));
    }
    ui.separator();
    if ui.button("Browse…").clicked() {
        picked.browse = true;
        ui.close();
    }
    picked
}
