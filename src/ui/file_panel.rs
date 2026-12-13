//! The remote file panel (T8.2): path bar, up / home / refresh, hidden-files toggle, filter,
//! and the folder's list (icon, name, size, modified, permissions, owner) with sortable
//! columns. Only the rows on screen are laid out, so folders with thousands of entries stay
//! smooth; sorting and filtering happen once per change, not per frame.
//!
//! This is the view and its state; listing the folder (SFTP, in the background) is the app's.

use std::time::SystemTime;

use eframe::egui::{self, FontId, Pos2, Rect, Sense, Vec2};
use egui_phosphor::regular as ph;

use crate::transfer::{Entry, EntryKind, join, parent};
use crate::ui::glass;
use crate::ui::theme::Theme;

const ROW_H: f32 = 22.0;
const PAD: f32 = 10.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Size,
    Modified,
    Mode,
    Owner,
}

/// What the user asked the panel to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelAction {
    /// List this folder (absolute, or `~` for the home folder).
    Open(String),
    Refresh,
    /// Turn "follow the terminal's folder" on or off.
    ToggleFollow,
    /// Download this file or folder (absolute path); the app asks where to. `scp`: this once
    /// over SCP instead of SFTP.
    Download {
        path: String,
        scp: bool,
    },
    /// Upload into the folder shown: files, or a whole `folder`; `scp` as above.
    Upload {
        folder: bool,
        scp: bool,
    },
    /// Something to do with an entry of the folder shown (by name).
    Entry {
        name: String,
        op: EntryOp,
    },
    /// Create something in the folder shown.
    NewFolder,
    NewFile,
}

/// What the row menu offers besides downloading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryOp {
    /// Open in an editor; saves go back to the server.
    Edit,
    Rename,
    Delete,
    CopyPath,
    Permissions,
    Properties,
}

/// Whether the listing is in, coming, or failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Ready,
    Loading,
    /// Waiting for something other than the listing (the connection).
    Note(String),
    Error(String),
}

/// What the empty list says instead of nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EmptyHint {
    /// The folder has no entries at all.
    Empty,
    /// Every entry is a hidden (dot) file: how many.
    OnlyHidden(usize),
    /// Nothing matches the filter; `hidden` hidden files would.
    NoMatch { hidden: usize },
}

impl EmptyHint {
    fn text(self) -> String {
        let files = |n: usize| format!("{n} hidden file{}", if n == 1 { "" } else { "s" });
        match self {
            Self::Empty => "This folder is empty".to_owned(),
            Self::OnlyHidden(n) => format!("Only {} here", files(n)),
            Self::NoMatch { hidden: 0 } => "Nothing matches the filter".to_owned(),
            Self::NoMatch { hidden: 1 } => "Only 1 hidden file matches the filter".to_owned(),
            Self::NoMatch { hidden } => format!("Only {} match the filter", files(hidden)),
        }
    }

    /// Whether "Show hidden files" would bring something into view.
    fn can_show_hidden(self) -> bool {
        matches!(self, Self::OnlyHidden(n) | Self::NoMatch { hidden: n } if n > 0)
    }
}

/// An entry with its columns already in words.
struct Row {
    entry: Entry,
    size: String,
    modified: String,
    mode: String,
}

/// One session's file browser.
pub struct Browser {
    /// The folder listed (empty until the first listing arrives).
    pub path: String,
    path_edit: String,
    rows: Vec<Row>,
    /// Rows shown, in order: filtered and sorted.
    view: Vec<usize>,
    pub show_hidden: bool,
    pub filter: String,
    sort: SortKey,
    ascending: bool,
    selected: Option<String>,
    pub status: Status,
    /// Said after the item count when the files come another way than SFTP ("SCP").
    pub via: Option<&'static str>,
    /// Rows laid out in the last frame (tests: the list is virtualised).
    #[cfg(test)]
    drawn: usize,
}

impl Default for Browser {
    fn default() -> Self {
        Self {
            path: String::new(),
            path_edit: String::new(),
            rows: Vec::new(),
            view: Vec::new(),
            show_hidden: false,
            filter: String::new(),
            sort: SortKey::Name,
            ascending: true,
            selected: None,
            status: Status::Loading,
            via: None,
            #[cfg(test)]
            drawn: 0,
        }
    }
}

impl Browser {
    /// A folder's listing arrived.
    pub fn set_listing(&mut self, path: String, entries: Vec<Entry>) {
        if path != self.path {
            self.selected = None;
            self.filter.clear();
        }
        self.path_edit.clone_from(&path);
        self.path = path;
        self.rows = entries
            .into_iter()
            .map(|entry| Row {
                size: if entry.kind == EntryKind::Dir {
                    String::new()
                } else {
                    human_size(entry.size)
                },
                modified: entry.modified.map(local_time).unwrap_or_default(),
                mode: mode_text(entry.kind, entry.mode),
                entry,
            })
            .collect();
        self.status = Status::Ready;
        self.update_view();
    }

    /// The entry `name` of the folder listed.
    pub fn entry(&self, name: &str) -> Option<&Entry> {
        self.rows.iter().map(|r| &r.entry).find(|e| e.name == name)
    }

    /// Names of the entries shown, in order.
    #[cfg(test)]
    pub fn shown(&self) -> impl Iterator<Item = &str> {
        self.view.iter().map(|&i| self.rows[i].entry.name.as_str())
    }

    /// Why the list shows nothing, once a listing is in (`None` while rows show).
    fn empty_hint(&self) -> Option<EmptyHint> {
        if self.status != Status::Ready || !self.view.is_empty() {
            return None;
        }
        if self.rows.is_empty() {
            return Some(EmptyHint::Empty);
        }
        let filter = self.filter.trim().to_lowercase();
        // Hidden files that would show with "Show hidden files" (and match the filter).
        let hidden = if self.show_hidden {
            0
        } else {
            self.rows
                .iter()
                .map(|r| &r.entry.name)
                .filter(|n| n.starts_with('.'))
                .filter(|n| filter.is_empty() || n.to_lowercase().contains(&filter))
                .count()
        };
        Some(if filter.is_empty() {
            EmptyHint::OnlyHidden(hidden)
        } else {
            EmptyHint::NoMatch { hidden }
        })
    }

    fn update_view(&mut self) {
        let filter = self.filter.trim().to_lowercase();
        let mut view: Vec<usize> = (0..self.rows.len())
            .filter(|&i| {
                let name = &self.rows[i].entry.name;
                (self.show_hidden || !name.starts_with('.'))
                    && (filter.is_empty() || name.to_lowercase().contains(&filter))
            })
            .collect();
        let rows = &self.rows;
        let (key, ascending) = (self.sort, self.ascending);
        view.sort_by(|&a, &b| {
            let (a, b) = (&rows[a].entry, &rows[b].entry);
            // Folders first, whichever way the column sorts.
            let folders = (b.kind == EntryKind::Dir).cmp(&(a.kind == EntryKind::Dir));
            let by_name = || natural_lower(&a.name).cmp(&natural_lower(&b.name));
            let order = match key {
                SortKey::Name => by_name(),
                SortKey::Size => a.size.cmp(&b.size).then_with(by_name),
                SortKey::Modified => a.modified.cmp(&b.modified).then_with(by_name),
                SortKey::Mode => a.mode.cmp(&b.mode).then_with(by_name),
                SortKey::Owner => a.owner.cmp(&b.owner).then_with(by_name),
            };
            folders.then(if ascending { order } else { order.reverse() })
        });
        self.view = view;
    }

    pub fn sort_by(&mut self, key: SortKey) {
        if self.sort == key {
            self.ascending = !self.ascending;
        } else {
            self.sort = key;
            self.ascending = true;
        }
        self.update_view();
    }

    /// Where the path bar's text leads: `~` stays, a relative path is taken from the folder
    /// shown.
    fn target(&self, typed: &str) -> Option<String> {
        let typed = typed.trim();
        if typed.is_empty() {
            return None;
        }
        Some(
            if typed == "~" || typed.starts_with('/') || self.path.is_empty() {
                typed.to_owned()
            } else {
                join(&self.path, typed)
            },
        )
    }
}

fn natural_lower(s: &str) -> String {
    s.to_lowercase()
}

/// `1.5 KB`, `320 B`, `2.0 GB`.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut size = bytes as f64 / 1024.0;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if size < 10.0 {
        format!("{size:.1} {}", UNITS[unit])
    } else {
        format!("{size:.0} {}", UNITS[unit])
    }
}

/// `drwxr-xr-x`, as `ls -l` shows it.
pub fn mode_text(kind: EntryKind, mode: Option<u32>) -> String {
    let Some(mode) = mode else {
        return String::new();
    };
    let mut s = String::with_capacity(10);
    s.push(match kind {
        EntryKind::Dir => 'd',
        EntryKind::Symlink => 'l',
        EntryKind::File => '-',
        EntryKind::Other => '?',
    });
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 7;
        s.push(if bits & 4 != 0 { 'r' } else { '-' });
        s.push(if bits & 2 != 0 { 'w' } else { '-' });
        s.push(if bits & 1 != 0 { 'x' } else { '-' });
    }
    s
}

/// `2026-12-11 23:52` in the computer's time zone.
pub fn local_time(t: SystemTime) -> String {
    let Ok(since) = t.duration_since(SystemTime::UNIX_EPOCH) else {
        return String::new();
    };
    let secs = since.as_secs();
    let (y, m, d) = civil_from_days(i64::try_from(secs / 86_400).unwrap_or(0));
    let (hh, mm) = ((secs % 86_400) / 3600, (secs % 3600) / 60);
    let utc = (y, m, d, hh as u16, mm as u16);
    let (y, m, d, hh, mm) = to_local(utc).unwrap_or(utc);
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}")
}

/// Days since 1970-01-01 to (year, month, day) (H. Hinnant's algorithm).
fn civil_from_days(days: i64) -> (u16, u16, u16) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (
        u16::try_from(y).unwrap_or(0),
        u16::try_from(m).unwrap_or(1),
        u16::try_from(d).unwrap_or(1),
    )
}

type Civil = (u16, u16, u16, u16, u16);

/// UTC to the local time zone (with its daylight saving rules for that date).
#[allow(unsafe_code)]
fn to_local((y, m, d, hh, mm): Civil) -> Option<Civil> {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::Time::SystemTimeToTzSpecificLocalTime;
    let utc = SYSTEMTIME {
        wYear: y,
        wMonth: m,
        wDayOfWeek: 0,
        wDay: d,
        wHour: hh,
        wMinute: mm,
        wSecond: 0,
        wMilliseconds: 0,
    };
    let mut local = utc;
    // SAFETY: both pointers are to live SYSTEMTIMEs; a null zone means the current one.
    let ok = unsafe {
        SystemTimeToTzSpecificLocalTime(std::ptr::null(), &raw const utc, &raw mut local)
    };
    (ok != 0).then_some((
        local.wYear,
        local.wMonth,
        local.wDay,
        local.wHour,
        local.wMinute,
    ))
}

/// Which columns fit: (size, modified, permissions, owner) widths, 0 when hidden.
fn columns(width: f32) -> [f32; 4] {
    let mut cols = [62.0, 112.0, 80.0, 64.0];
    // The name keeps at least this much; the rightmost columns go first.
    let min_name = 120.0;
    for i in (0..4).rev() {
        if width - cols.iter().sum::<f32>() >= min_name {
            break;
        }
        cols[i] = 0.0;
    }
    cols
}

/// Draws the panel into `rect` (its glass is drawn by the caller). `title` names what it
/// shows (the connection). `follow`: whether it follows the terminal's folder, `None` when
/// the shell doesn't report it. `offer_scp`: menus offer "via SCP" (the panel uses SFTP).
pub fn show(
    ui: &mut egui::Ui,
    rect: Rect,
    browser: &mut Browser,
    title: &str,
    follow: Option<bool>,
    offer_scp: bool,
    theme: &Theme,
) -> Vec<PanelAction> {
    let mut actions = Vec::new();
    let inner = rect.shrink2(Vec2::new(PAD, 8.0));
    ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
        // Title and buttons.
        ui.horizontal(|ui| {
            ui.set_height(28.0);
            ui.label(
                egui::RichText::new(format!("{}  Files", ph::FOLDER_SIMPLE))
                    .size(15.0)
                    .color(theme.text.color()),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if glass::icon_button(ui, ph::ARROW_CLOCKWISE, "Refresh", theme).clicked() {
                    actions.push(PanelAction::Refresh);
                }
                let (icon, tip) = match follow {
                    Some(true) => (ph::LINK, "Following the terminal's folder (click to stop)"),
                    _ => (ph::LINK_BREAK, "Follow the terminal's folder"),
                };
                let follow_button = ui
                    .add_enabled_ui(follow.is_some(), |ui| {
                        glass::icon_button(ui, icon, tip, theme)
                    })
                    .inner
                    .on_disabled_hover_text(
                        "The shell doesn't report its folder. Tick \"File panel follows the \
                         shell's folder\" in the bookmark (bash and zsh).",
                    );
                if follow == Some(true) {
                    ui.painter().rect_stroke(
                        follow_button.rect.shrink(1.0),
                        theme.radius_widget,
                        egui::Stroke::new(1.0, theme.accent.color()),
                        egui::StrokeKind::Inside,
                    );
                }
                if follow_button.clicked() {
                    actions.push(PanelAction::ToggleFollow);
                }
                let (eye, tip) = if browser.show_hidden {
                    (ph::EYE, "Hide hidden files")
                } else {
                    (ph::EYE_SLASH, "Show hidden files")
                };
                if glass::icon_button(ui, eye, tip, theme).clicked() {
                    browser.show_hidden = !browser.show_hidden;
                    browser.update_view();
                }
                if glass::icon_button(ui, ph::HOUSE, "Home folder", theme).clicked() {
                    actions.push(PanelAction::Open("~".into()));
                }
                let can_up = !browser.path.is_empty() && browser.path != "/";
                let up = ui.add_enabled_ui(can_up, |ui| {
                    glass::icon_button(ui, ph::ARROW_UP, "Up one folder", theme)
                });
                if up.inner.clicked() {
                    actions.push(PanelAction::Open(parent(&browser.path)));
                }
                // The connection's name takes what the buttons leave, cut short if need be.
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(title)
                                .small()
                                .color(theme.text_faint.color()),
                        )
                        .truncate(),
                    );
                });
            });
        });
        // Path bar (Enter opens what was typed; leaving it puts the real path back), then
        // download and upload.
        let ready = !browser.path.is_empty();
        let path = ui
            .horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let new = ui
                        .add_enabled_ui(ready, |ui| {
                            glass::icon_button(ui, ph::PLUS, "New folder or file", theme)
                        })
                        .inner;
                    egui::Popup::menu(&new).show(|ui| {
                        if ui
                            .button(format!("{}  New folder…", ph::FOLDER_SIMPLE_PLUS))
                            .clicked()
                        {
                            actions.push(PanelAction::NewFolder);
                        }
                        if ui.button(format!("{}  New file…", ph::FILE_PLUS)).clicked() {
                            actions.push(PanelAction::NewFile);
                        }
                    });
                    let upload = ui
                        .add_enabled_ui(ready, |ui| {
                            glass::icon_button(
                                ui,
                                ph::UPLOAD_SIMPLE,
                                "Upload to this folder",
                                theme,
                            )
                        })
                        .inner;
                    egui::Popup::menu(&upload).show(|ui| {
                        if ui.button(format!("{}  Files…", ph::FILES)).clicked() {
                            actions.push(PanelAction::Upload {
                                folder: false,
                                scp: false,
                            });
                        }
                        if ui
                            .button(format!("{}  A folder…", ph::FOLDER_SIMPLE))
                            .clicked()
                        {
                            actions.push(PanelAction::Upload {
                                folder: true,
                                scp: false,
                            });
                        }
                        if offer_scp {
                            ui.separator();
                            if ui
                                .button(format!("{}  Files via SCP…", ph::FILES))
                                .clicked()
                            {
                                actions.push(PanelAction::Upload {
                                    folder: false,
                                    scp: true,
                                });
                            }
                            if ui
                                .button(format!("{}  A folder via SCP…", ph::FOLDER_SIMPLE))
                                .clicked()
                            {
                                actions.push(PanelAction::Upload {
                                    folder: true,
                                    scp: true,
                                });
                            }
                        }
                    });
                    let selected = browser
                        .selected
                        .as_ref()
                        .filter(|_| ready)
                        .map(|name| join(&browser.path, name));
                    let tip = if selected.is_some() {
                        "Download the selected item"
                    } else {
                        "Select a file or folder to download"
                    };
                    let download = ui
                        .add_enabled_ui(selected.is_some(), |ui| {
                            glass::icon_button(ui, ph::DOWNLOAD_SIMPLE, tip, theme)
                        })
                        .inner;
                    if download.clicked()
                        && let Some(path) = selected
                    {
                        actions.push(PanelAction::Download { path, scp: false });
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut browser.path_edit)
                            .font(egui::TextStyle::Monospace)
                            .hint_text("/path/to/folder")
                            .desired_width(f32::INFINITY),
                    )
                })
                .inner
            })
            .inner;
        if path.lost_focus() {
            if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                if let Some(target) = browser.target(&browser.path_edit) {
                    actions.push(PanelAction::Open(target));
                }
            } else {
                browser.path_edit.clone_from(&browser.path);
            }
        }
        let filter = ui.add(
            egui::TextEdit::singleline(&mut browser.filter)
                .hint_text(format!("{}  Filter", ph::MAGNIFYING_GLASS))
                .desired_width(f32::INFINITY),
        );
        if (filter.has_focus() || filter.lost_focus())
            && ui.input(|i| i.key_pressed(egui::Key::Escape))
        {
            browser.filter.clear();
        }
        if filter.changed() || ui.input(|i| i.key_pressed(egui::Key::Escape)) && filter.lost_focus()
        {
            browser.update_view();
        }
        ui.add_space(4.0);
        let cols = columns(ui.available_width());
        header_row(ui, browser, cols, theme);
        let footer_h = 20.0;
        let list_h = (ui.available_height() - footer_h).max(ROW_H);
        #[cfg(test)]
        {
            browser.drawn = 0;
        }
        let mut open = None;
        let mut download = None;
        let mut entry_op = None;
        let list = egui::ScrollArea::vertical()
            .id_salt("climinal-file-list")
            .max_height(list_h)
            .auto_shrink([false, false])
            .show_rows(ui, ROW_H, browser.view.len(), |ui, range| {
                for i in range {
                    let row = &browser.rows[browser.view[i]];
                    if let Some(target) =
                        list_row(ui, row, &browser.selected, cols, offer_scp, theme)
                    {
                        match target {
                            RowClick::Select => browser.selected = Some(row.entry.name.clone()),
                            RowClick::Open => open = Some(row.entry.name.clone()),
                            RowClick::Download { scp } => {
                                browser.selected = Some(row.entry.name.clone());
                                download = Some((row.entry.name.clone(), scp));
                            }
                            RowClick::Op(op) => {
                                browser.selected = Some(row.entry.name.clone());
                                entry_op = Some((row.entry.name.clone(), op));
                            }
                        }
                    }
                    #[cfg(test)]
                    {
                        browser.drawn += 1;
                    }
                }
            });
        if let Some(hint) = browser.empty_hint() {
            // An empty list that only hides its files looks like an empty folder: say which.
            let area = Rect::from_center_size(
                list.inner_rect.center(),
                Vec2::new(list.inner_rect.width(), 64.0),
            );
            // A child that takes no room in the panel's layout (the footer stays put).
            let mut ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(area)
                    .layout(egui::Layout::top_down(egui::Align::Center)),
            );
            ui.label(egui::RichText::new(hint.text()).color(theme.text_dim.color()));
            if hint.can_show_hidden() {
                ui.add_space(6.0);
                if glass::button(&mut ui, Some(ph::EYE), "Show hidden files", theme).clicked() {
                    browser.show_hidden = true;
                    browser.update_view();
                }
            }
        }
        if let Some(name) = open {
            actions.push(PanelAction::Open(join(&browser.path, &name)));
        }
        if let Some((name, scp)) = download {
            actions.push(PanelAction::Download {
                path: join(&browser.path, &name),
                scp,
            });
        }
        if let Some((name, op)) = entry_op {
            actions.push(PanelAction::Entry { name, op });
        }
        // Status line.
        let (text, color) = match &browser.status {
            Status::Loading => ("Loading…".to_owned(), theme.text_dim.color()),
            Status::Note(n) => (n.clone(), theme.text_dim.color()),
            Status::Error(e) => (e.clone(), theme.danger.color()),
            Status::Ready => {
                let n = browser.view.len();
                let hidden = browser.rows.len() - n;
                let mut t = format!("{n} item{}", if n == 1 { "" } else { "s" });
                if hidden > 0 {
                    t.push_str(&format!(" ({hidden} hidden or filtered)"));
                }
                if let Some(via) = browser.via {
                    t.push_str(&format!(" · via {via}"));
                }
                (t, theme.text_faint.color())
            }
        };
        ui.add(egui::Label::new(egui::RichText::new(text).small().color(color)).truncate());
    });
    actions
}

fn header_row(ui: &mut egui::Ui, browser: &mut Browser, cols: [f32; 4], theme: &Theme) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 20.0), Sense::hover());
    let painter = ui.painter_at(rect);
    let font = FontId::proportional(12.0);
    let mut right = rect.right() - 4.0;
    let mut cells = Vec::new();
    for (key, label, w) in [
        (SortKey::Owner, "Owner", cols[3]),
        (SortKey::Mode, "Perms", cols[2]),
        (SortKey::Modified, "Modified", cols[1]),
        (SortKey::Size, "Size", cols[0]),
    ] {
        if w > 0.0 {
            cells.push((
                key,
                label,
                Rect::from_min_max(
                    Pos2::new(right - w, rect.top()),
                    Pos2::new(right, rect.bottom()),
                ),
            ));
            right -= w;
        }
    }
    cells.push((
        SortKey::Name,
        "Name",
        Rect::from_min_max(
            Pos2::new(rect.left() + 4.0, rect.top()),
            Pos2::new(right, rect.bottom()),
        ),
    ));
    for (key, label, cell) in cells {
        let resp = ui.interact(
            cell,
            ui.scope_id().with(("file-col", label)),
            Sense::click(),
        );
        let active = browser.sort == key;
        let arrow = match (active, browser.ascending) {
            (false, _) => "",
            (true, true) => " ▲",
            (true, false) => " ▼",
        };
        let color = if active || resp.hovered() {
            theme.text.color()
        } else {
            theme.text_dim.color()
        };
        painter.text(
            Pos2::new(cell.left() + 2.0, cell.center().y),
            egui::Align2::LEFT_CENTER,
            format!("{label}{arrow}"),
            font.clone(),
            color,
        );
        if resp.clicked() {
            browser.sort_by(key);
        }
    }
    painter.hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        egui::Stroke::new(1.0, theme.widget_rim.color()),
    );
}

enum RowClick {
    Select,
    Open,
    /// "Download…" (or "Download via SCP…") from its menu.
    Download {
        scp: bool,
    },
    /// Another item of its menu.
    Op(EntryOp),
}

fn list_row(
    ui: &mut egui::Ui,
    row: &Row,
    selected: &Option<String>,
    cols: [f32; 4],
    offer_scp: bool,
    theme: &Theme,
) -> Option<RowClick> {
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_H), Sense::click());
    let painter = ui.painter_at(rect);
    let e = &row.entry;
    let is_selected = selected.as_deref() == Some(e.name.as_str());
    if is_selected {
        painter.rect_filled(rect, theme.radius_widget, theme.widget_active.color());
    } else if resp.hovered() {
        painter.rect_filled(rect, theme.radius_widget, theme.widget_hover.color());
    }
    let mid = rect.center().y;
    let (icon, icon_color) = match e.kind {
        EntryKind::Dir => (ph::FOLDER, theme.accent.color()),
        EntryKind::Symlink => (ph::LINK_SIMPLE, theme.text_dim.color()),
        EntryKind::File => (ph::FILE, theme.text_dim.color()),
        EntryKind::Other => (ph::FILE_DASHED, theme.text_faint.color()),
    };
    painter.text(
        Pos2::new(rect.left() + 12.0, mid),
        egui::Align2::CENTER_CENTER,
        icon,
        FontId::proportional(14.0),
        icon_color,
    );
    let small = FontId::proportional(12.0);
    let mut right = rect.right() - 4.0;
    let owner = e.owner.as_deref().unwrap_or_default();
    for (text, w, align_right) in [
        (owner, cols[3], false),
        (row.mode.as_str(), cols[2], false),
        (row.modified.as_str(), cols[1], false),
        (row.size.as_str(), cols[0], true),
    ] {
        if w <= 0.0 {
            continue;
        }
        let cell = Rect::from_min_max(
            Pos2::new(right - w, rect.top()),
            Pos2::new(right, rect.bottom()),
        );
        right -= w;
        let galley = elided(ui, text, small.clone(), theme.text_dim.color(), w - 8.0);
        let x = if align_right {
            cell.right() - 8.0 - galley.size().x
        } else {
            cell.left() + 2.0
        };
        painter.galley(
            Pos2::new(x, mid - galley.size().y / 2.0),
            galley,
            theme.text_dim.color(),
        );
    }
    let name_left = rect.left() + 26.0;
    let galley = elided(
        ui,
        &e.name,
        FontId::proportional(13.0),
        theme.text.color(),
        (right - name_left - 6.0).max(10.0),
    );
    painter.galley(
        Pos2::new(name_left, mid - galley.size().y / 2.0),
        galley,
        theme.text.color(),
    );
    let opens = matches!(e.kind, EntryKind::Dir | EntryKind::Symlink);
    let mut download = None;
    let mut op = None;
    resp.context_menu(|ui| {
        if e.kind != EntryKind::Other {
            if ui
                .button(format!("{}  Download…", ph::DOWNLOAD_SIMPLE))
                .clicked()
            {
                download = Some(false);
                ui.close();
            }
            if offer_scp
                && ui
                    .button(format!("{}  Download via SCP…", ph::DOWNLOAD_SIMPLE))
                    .clicked()
            {
                download = Some(true);
                ui.close();
            }
            ui.separator();
        }
        if matches!(e.kind, EntryKind::File | EntryKind::Symlink)
            && ui.button(format!("{}  Edit", ph::NOTE_PENCIL)).clicked()
        {
            op = Some(EntryOp::Edit);
            ui.close();
        }
        for (icon, label, what) in [
            (ph::PENCIL_SIMPLE, "Rename…", EntryOp::Rename),
            (ph::COPY, "Copy path", EntryOp::CopyPath),
            (ph::LOCK_KEY, "Permissions…", EntryOp::Permissions),
            (ph::INFO, "Properties", EntryOp::Properties),
        ] {
            if ui.button(format!("{icon}  {label}")).clicked() {
                op = Some(what);
                ui.close();
            }
        }
        ui.separator();
        if ui
            .button(
                egui::RichText::new(format!("{}  Delete…", ph::TRASH)).color(theme.danger.color()),
            )
            .clicked()
        {
            op = Some(EntryOp::Delete);
            ui.close();
        }
    });
    if let Some(scp) = download {
        Some(RowClick::Download { scp })
    } else if let Some(op) = op {
        Some(RowClick::Op(op))
    } else if resp.double_clicked() && opens {
        Some(RowClick::Open)
    } else if resp.double_clicked() && e.kind == EntryKind::File {
        // A file opens in the editor, as in Explorer.
        Some(RowClick::Op(EntryOp::Edit))
    } else if resp.clicked() || resp.secondary_clicked() {
        Some(RowClick::Select)
    } else {
        None
    }
}

fn elided(
    ui: &egui::Ui,
    text: &str,
    font: FontId,
    color: egui::Color32,
    max_width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::single_section(
        text.to_owned(),
        egui::TextFormat::simple(font, color),
    );
    job.wrap = egui::text::TextWrapping {
        max_width,
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    ui.fonts_mut(|f| f.layout_job(job))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn entry(name: &str, kind: EntryKind, size: u64, secs: u64) -> Entry {
        Entry {
            name: name.into(),
            kind,
            size,
            modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)),
            mode: Some(0o644),
            owner: Some("me".into()),
            group: None,
        }
    }

    #[test]
    fn folders_come_first_and_columns_sort_both_ways() {
        let mut b = Browser::default();
        b.set_listing(
            "/home/me".into(),
            vec![
                entry("b.txt", EntryKind::File, 300, 30),
                entry("Docs", EntryKind::Dir, 0, 10),
                entry(".profile", EntryKind::File, 10, 20),
                entry("a.txt", EntryKind::File, 200, 40),
                entry("bin", EntryKind::Dir, 0, 50),
            ],
        );
        let shown = |b: &Browser| b.shown().collect::<Vec<_>>().join(" ");
        assert_eq!(shown(&b), "bin Docs a.txt b.txt");
        b.sort_by(SortKey::Name);
        assert_eq!(shown(&b), "Docs bin b.txt a.txt");
        b.sort_by(SortKey::Size);
        assert_eq!(shown(&b), "bin Docs a.txt b.txt");
        b.sort_by(SortKey::Modified);
        b.sort_by(SortKey::Modified);
        assert_eq!(shown(&b), "bin Docs a.txt b.txt");
        b.show_hidden = true;
        b.sort_by(SortKey::Name);
        assert_eq!(shown(&b), "bin Docs .profile a.txt b.txt");
        b.filter = "TXT".into();
        b.update_view();
        assert_eq!(shown(&b), "a.txt b.txt");
        // A new folder starts unfiltered; a refresh of the same one keeps the filter.
        b.set_listing(
            "/home/me".into(),
            vec![entry("c.txt", EntryKind::File, 1, 1)],
        );
        assert_eq!(shown(&b), "c.txt");
        b.set_listing("/tmp".into(), vec![entry("x", EntryKind::File, 1, 1)]);
        assert_eq!((shown(&b), b.filter.as_str()), ("x".into(), ""));
    }

    #[test]
    fn an_empty_list_says_why() {
        let mut b = Browser::default();
        assert_eq!(b.empty_hint(), None, "still loading");
        b.set_listing("/opt".into(), vec![]);
        assert_eq!(b.empty_hint(), Some(EmptyHint::Empty));
        assert_eq!(EmptyHint::Empty.text(), "This folder is empty");
        // Root's home on many servers: only dot files.
        b.set_listing(
            "/root".into(),
            vec![
                entry(".bashrc", EntryKind::File, 10, 1),
                entry(".ssh", EntryKind::Dir, 0, 1),
            ],
        );
        let hint = b.empty_hint().unwrap();
        assert_eq!(hint, EmptyHint::OnlyHidden(2));
        assert_eq!(hint.text(), "Only 2 hidden files here");
        assert!(hint.can_show_hidden());
        b.filter = "ssh".into();
        b.update_view();
        assert_eq!(b.empty_hint(), Some(EmptyHint::NoMatch { hidden: 1 }));
        assert_eq!(
            EmptyHint::NoMatch { hidden: 1 }.text(),
            "Only 1 hidden file matches the filter"
        );
        b.filter = "nope".into();
        b.update_view();
        let hint = b.empty_hint().unwrap();
        assert_eq!(hint, EmptyHint::NoMatch { hidden: 0 });
        assert!(!hint.can_show_hidden());
        b.filter.clear();
        b.show_hidden = true;
        b.update_view();
        assert_eq!(b.empty_hint(), None, "the files show");
    }

    #[test]
    fn columns_read_like_ls() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(50 * 1024 * 1024), "50 MB");
        assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3.0 GB");
        assert_eq!(mode_text(EntryKind::Dir, Some(0o755)), "drwxr-xr-x");
        assert_eq!(mode_text(EntryKind::File, Some(0o640)), "-rw-r-----");
        assert_eq!(mode_text(EntryKind::Symlink, Some(0o777)), "lrwxrwxrwx");
        assert_eq!(mode_text(EntryKind::File, None), "");
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_433), (2025, 12, 11));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        // Local time: the date part is right whatever the zone (noon UTC).
        let noon = SystemTime::UNIX_EPOCH + Duration::from_secs(20_433 * 86_400 + 12 * 3600);
        assert!(
            local_time(noon).starts_with("2025-12-11 "),
            "{}",
            local_time(noon)
        );
        let b = Browser {
            path: "/home/me".into(),
            ..Default::default()
        };
        assert_eq!(b.target("logs"), Some("/home/me/logs".into()));
        assert_eq!(b.target(" /var/log "), Some("/var/log".into()));
        assert_eq!(b.target("~"), Some("~".into()));
        assert_eq!(b.target("  "), None);
        // Narrow panels drop the rightmost columns first.
        assert_eq!(columns(500.0), [62.0, 112.0, 80.0, 64.0]);
        assert_eq!(columns(320.0), [62.0, 112.0, 0.0, 0.0]);
        assert_eq!(columns(200.0), [62.0, 0.0, 0.0, 0.0]);
    }

    /// 5,000 entries: only the rows on screen are laid out, and a frame (scrolling included)
    /// stays well under a 60 Hz budget even in a debug build.
    #[test]
    fn a_big_folder_is_virtualised() {
        let mut b = Browser::default();
        let entries = (0..5000)
            .map(|i| entry(&format!("file-{i:05}.log"), EntryKind::File, i * 10, i))
            .collect();
        b.set_listing("/var/big".into(), entries);
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
        ctx.set_fonts(fonts);
        let theme = Theme::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(420.0, 800.0));
        let mut slowest = Duration::ZERO;
        for frame in 0..30 {
            let mut input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            if frame > 2 {
                input
                    .events
                    .push(egui::Event::PointerMoved(Pos2::new(200.0, 400.0)));
                input.events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: Vec2::new(0.0, -2000.0),
                    modifiers: egui::Modifiers::NONE,
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                });
            }
            let started = std::time::Instant::now();
            let mut out = ctx.run_ui(input, |ui| {
                show(ui, screen, &mut b, "test", None, true, &theme);
            });
            out.textures_delta.clear();
            if frame > 3 {
                slowest = slowest.max(started.elapsed());
            }
            assert!(b.drawn <= 45, "frame {frame}: {} rows laid out", b.drawn);
        }
        assert!(slowest < Duration::from_millis(50), "{slowest:?}");
        assert!(b.drawn > 20);
    }

    /// Where text containing `needle` was drawn.
    fn find_text(shapes: &[egui::epaint::ClippedShape], needle: &str) -> Option<Rect> {
        fn walk(shape: &egui::Shape, needle: &str) -> Option<Rect> {
            match shape {
                egui::Shape::Text(t) if t.galley.text().contains(needle) => {
                    Some(Rect::from_min_size(t.pos, t.galley.size()))
                }
                egui::Shape::Vec(v) => v.iter().find_map(|s| walk(s, needle)),
                _ => None,
            }
        }
        shapes.iter().find_map(|c| walk(&c.shape, needle))
    }

    /// A pretend user: frames of the panel with pointer clicks, what it asked for, and where
    /// things were drawn.
    struct Harness {
        ctx: egui::Context,
        browser: Browser,
        screen: Rect,
        shapes: Vec<egui::epaint::ClippedShape>,
    }

    impl Harness {
        fn new(browser: Browser) -> Self {
            let ctx = egui::Context::default();
            let mut fonts = egui::FontDefinitions::default();
            egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
            ctx.set_fonts(fonts);
            let mut h = Self {
                ctx,
                browser,
                screen: Rect::from_min_size(Pos2::ZERO, Vec2::new(420.0, 600.0)),
                shapes: Vec::new(),
            };
            h.frame(Vec::new());
            h.frame(Vec::new());
            h
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> Vec<PanelAction> {
            let theme = Theme::default();
            let input = egui::RawInput {
                screen_rect: Some(self.screen),
                events,
                ..Default::default()
            };
            let mut actions = Vec::new();
            let (browser, screen) = (&mut self.browser, self.screen);
            let mut out = self.ctx.run_ui(input, |ui| {
                actions = show(ui, screen, browser, "test", None, false, &theme);
            });
            out.textures_delta.clear();
            self.shapes = out.shapes;
            actions
        }

        /// Clicks the middle of the text `needle` (`secondary`: the right button).
        fn click(&mut self, needle: &str, secondary: bool) -> Vec<PanelAction> {
            let at = find_text(&self.shapes, needle)
                .unwrap_or_else(|| panic!("{needle:?} isn't on screen"))
                .center();
            let button = if secondary {
                egui::PointerButton::Secondary
            } else {
                egui::PointerButton::Primary
            };
            let press = |pressed| egui::Event::PointerButton {
                pos: at,
                button,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let mut actions = self.frame(vec![egui::Event::PointerMoved(at), press(true)]);
            actions.extend(self.frame(vec![press(false)]));
            actions.extend(self.frame(Vec::new()));
            actions
        }
    }

    #[test]
    fn the_menus_offer_the_file_operations() {
        let mut b = Browser::default();
        b.set_listing(
            "/srv".into(),
            vec![
                entry("alpha.txt", EntryKind::File, 5, 1),
                entry("logs", EntryKind::Dir, 0, 1),
            ],
        );
        let mut h = Harness::new(b);
        for (item, op) in [
            ("Edit", EntryOp::Edit),
            ("Rename…", EntryOp::Rename),
            ("Copy path", EntryOp::CopyPath),
            ("Permissions…", EntryOp::Permissions),
            ("Properties", EntryOp::Properties),
            ("Delete…", EntryOp::Delete),
        ] {
            assert!(h.click("alpha.txt", true).is_empty());
            let actions = h.click(item, false);
            assert_eq!(
                actions,
                [PanelAction::Entry {
                    name: "alpha.txt".into(),
                    op
                }],
                "{item}"
            );
            assert!(
                find_text(&h.shapes, item).is_none(),
                "the menu closed after {item}"
            );
        }
        // Folders have the menu too, with Download first.
        h.click("logs", true);
        assert_eq!(
            h.click("Download…", false),
            [PanelAction::Download {
                path: "/srv/logs".into(),
                scp: false
            }]
        );
        assert!(
            find_text(&h.shapes, "via SCP").is_none(),
            "SCP isn't offered here"
        );
        // The + button: a new folder or file in the folder shown.
        h.click(ph::PLUS, false);
        assert_eq!(h.click("New folder…", false), [PanelAction::NewFolder]);
        h.click(ph::PLUS, false);
        assert_eq!(h.click("New file…", false), [PanelAction::NewFile]);
        assert_eq!(
            h.browser.entry("logs").map(|e| e.kind),
            Some(EntryKind::Dir)
        );
    }
}
