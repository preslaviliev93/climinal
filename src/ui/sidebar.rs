//! The bookmark tree in the sidebar: folders, search, connect, drag between folders.
//!
//! Draws from the bookmarks it is given and returns [`SidebarAction`]s; the app applies them
//! (changes go through `BookmarkSync`, so nothing here touches files). Only the visible rows are
//! laid out, and rows are rebuilt each frame from the list (a few hundred bookmarks take well
//! under a millisecond), so a search filters as you type.

use std::collections::{HashMap, HashSet};

use eframe::egui::{self, text::LayoutJob};
use egui::{CursorIcon, FontId, Pos2, Rect, Sense, Vec2};
use egui_phosphor::regular as ph;

use crate::config::bookmarks::{
    Bookmark, BookmarkKind, Change, Contents, folder_name, folder_parent, in_folder,
    normalize_folder,
};
use crate::ui::dialog as dlg;
use crate::ui::icon_set::{self, IconCache};
use crate::ui::theme::{Theme, parse_hex};

const ROW_H: f32 = 30.0;
const INDENT: f32 = 16.0;

/// What the user asked for. (A few per frame at most, so the size difference doesn't matter.)
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum SidebarAction {
    /// Open the bookmark (by id) in a new tab.
    Connect(String),
    /// Edit the bookmarks.
    Change(Change),
    /// Open the editor for this bookmark.
    Edit(String),
    /// Open the editor for a new bookmark in this folder.
    New { folder: String },
    /// Choose an icon for this bookmark.
    BookmarkIcon(String),
    /// Choose an icon for this folder.
    FolderIcon(String),
    /// The hide button in the header.
    Hide,
    /// Connect to what was typed in the field (`[ssh://|telnet://][user@]host[:port]`).
    QuickConnect(String),
}

/// A row of the tree.
#[derive(Debug, Clone, PartialEq)]
pub enum Row<'a> {
    Folder {
        path: String,
        depth: usize,
        open: bool,
        /// Bookmarks inside, subfolders included (matching ones while searching).
        count: usize,
    },
    Bookmark {
        bookmark: &'a Bookmark,
        depth: usize,
    },
}

/// Does `b` match the search: its name, host, user or `user@host` contains it, ignoring case and
/// an `ssh://` or `telnet://` in front? `needle` must already be lowercase.
fn matches(b: &Bookmark, needle: &str) -> bool {
    let needle = needle
        .strip_prefix("ssh://")
        .or_else(|| needle.strip_prefix("telnet://"))
        .unwrap_or(needle);
    needle.is_empty()
        || [&b.name, &b.host, &b.user]
            .iter()
            .any(|f| f.to_lowercase().contains(needle))
        || format!("{}@{}", b.user, b.host)
            .to_lowercase()
            .contains(needle)
}

/// The typed text, if it reads as an address to connect to:
/// `[ssh://|telnet://][user@]host[:port]`. A bare name (no scheme, `@`, `.` or `:`) is taken only when
/// `bare` is set, i.e. when no bookmark matches it; otherwise it is a search.
pub fn connect_target(typed: &str, bare: bool) -> Option<&str> {
    let typed = typed.trim();
    let lower = typed.to_ascii_lowercase();
    let rest = ["ssh://", "telnet://"]
        .iter()
        .find(|p| lower.starts_with(*p))
        .map_or(typed, |p| &typed[p.len()..]);
    // The user may itself contain '@' (user@domain@host): the host follows the last one.
    let host_port = match rest.rsplit_once('@') {
        Some((user, host)) if !user.is_empty() => host,
        Some(_) => return None,
        None => rest,
    };
    if host_port.starts_with('[') {
        // An IPv6 address: the parser checks the rest.
        return host_port.contains(']').then_some(typed);
    }
    let host = match host_port.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|c| c.is_ascii_digit()) => host,
        Some(_) => return None,
        None => host_port,
    };
    let host_like = host
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_');
    // A scheme, a user, a port or a dot makes it an address.
    let address = typed.len() != host.len() || host.contains('.');
    (host_like && (address || bare)).then_some(typed)
}

/// The rows to show, in order: in each folder, subfolders first, then bookmarks, both by name.
/// While searching, only matching bookmarks and the folders above them show, all open.
pub fn rows<'a>(contents: &'a Contents, collapsed: &HashSet<String>, filter: &str) -> Vec<Row<'a>> {
    let needle = filter.trim().to_lowercase();
    let searching = !needle.is_empty();

    let mut by_folder: HashMap<&str, Vec<&Bookmark>> = HashMap::new();
    for b in contents.bookmarks.iter().filter(|b| matches(b, &needle)) {
        by_folder.entry(b.folder.as_str()).or_default().push(b);
    }
    let folders = contents.all_folders();
    let mut count: HashMap<&str, usize> = HashMap::new();
    for (folder, list) in &by_folder {
        for f in &folders {
            if in_folder(folder, f) {
                *count.entry(f.as_str()).or_default() += list.len();
            }
        }
    }
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    for f in &folders {
        if searching && !count.contains_key(f.as_str()) {
            continue;
        }
        children.entry(folder_parent(f)).or_default().push(f);
    }
    let by_name = |a: &str, b: &str| a.to_lowercase().cmp(&b.to_lowercase()).then(a.cmp(b));
    for list in children.values_mut() {
        list.sort_by(|a, b| by_name(folder_name(a), folder_name(b)));
    }
    for list in by_folder.values_mut() {
        list.sort_by(|a, b| by_name(&a.name, &b.name));
    }

    let tree = Tree {
        children,
        by_folder,
        count,
        collapsed,
        searching,
    };
    let mut out = Vec::new();
    tree.emit("", 0, &mut out);
    out
}

struct Tree<'a, 'c> {
    children: HashMap<&'c str, Vec<&'c str>>,
    by_folder: HashMap<&'a str, Vec<&'a Bookmark>>,
    count: HashMap<&'c str, usize>,
    collapsed: &'c HashSet<String>,
    searching: bool,
}

impl<'a> Tree<'a, '_> {
    /// The contents of `folder` (subfolders, then bookmarks) at `depth`.
    fn emit(&self, folder: &str, depth: usize, out: &mut Vec<Row<'a>>) {
        for sub in self
            .children
            .get(folder)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            let open = self.searching || !self.collapsed.contains(*sub);
            out.push(Row::Folder {
                path: (*sub).to_owned(),
                depth,
                open,
                count: self.count.get(sub).copied().unwrap_or(0),
            });
            if open {
                self.emit(sub, depth + 1, out);
            }
        }
        for b in self
            .by_folder
            .get(folder)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            out.push(Row::Bookmark { bookmark: b, depth });
        }
    }
}

/// What is being dragged.
#[derive(Debug, Clone, PartialEq)]
enum Dragged {
    Bookmark(String),
    Folder(String),
}

/// The id of the bookmark being dragged out of the sidebar, if one is.
pub fn dragged_bookmark(ctx: &egui::Context) -> Option<String> {
    match egui::DragAndDrop::payload::<Dragged>(ctx)?.as_ref() {
        Dragged::Bookmark(id) => Some(id.clone()),
        Dragged::Folder(_) => None,
    }
}

/// Ends a drag that was dropped outside the sidebar.
pub fn take_dragged(ctx: &egui::Context) {
    egui::DragAndDrop::clear_payload(ctx);
}

#[derive(Debug, Clone, PartialEq)]
enum Selected {
    Bookmark(String),
    Folder(String),
}

#[derive(Debug, Clone)]
enum Dialog {
    NewFolder { parent: String, name: String },
    RenameFolder { path: String, name: String },
    DeleteBookmark { id: String, name: String },
    DeleteFolder { path: String, count: usize },
}

/// Sidebar state kept between frames.
#[derive(Default)]
pub struct Sidebar {
    /// The field at the top: a search, or an address to connect to.
    query: String,
    collapsed: HashSet<String>,
    selected: Option<Selected>,
    /// The bookmark picked with the arrow keys from the field: Enter opens it.
    picked: Option<String>,
    /// The field takes the keyboard on the next frame (a quick connect that failed).
    focus_query: bool,
    dialog: Option<Dialog>,
    /// The dialog's text field takes the keyboard on its first frame.
    focus_dialog: bool,
    /// Scroll the selected row into view on the next frame.
    scroll_to_selected: bool,
    /// The scrolled-to offset and the visible height of the tree, last frame.
    view: (f32, f32),
    /// Where each visible row was drawn last frame (folder path or bookmark name), for tests.
    #[cfg(test)]
    drawn: Vec<(String, Rect)>,
}

impl Sidebar {
    /// Selects a bookmark and opens the folders above it (e.g. after "Save as bookmark").
    pub fn reveal(&mut self, bookmark: &Bookmark) {
        let mut folder = bookmark.folder.as_str();
        while !folder.is_empty() {
            self.collapsed.remove(folder);
            folder = folder_parent(folder);
        }
        self.selected = Some(Selected::Bookmark(bookmark.id.clone()));
        self.scroll_to_selected = true;
    }

    /// Opens `folder` and its parents, selects it and scrolls to it.
    pub fn reveal_folder(&mut self, folder: &str) {
        let mut f = folder;
        while !f.is_empty() {
            self.collapsed.remove(f);
            f = folder_parent(f);
        }
        self.selected = Some(Selected::Folder(folder.to_owned()));
        self.scroll_to_selected = true;
    }

    /// What is typed in the field.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Empties the field (its address was connected to).
    pub fn clear_query(&mut self) {
        self.query.clear();
        self.picked = None;
    }

    /// Gives the field the keyboard on the next frame, to fix what was typed.
    pub fn focus_query(&mut self) {
        self.focus_query = true;
    }

    fn open_dialog(&mut self, dialog: Dialog) {
        self.dialog = Some(dialog);
        self.focus_dialog = true;
    }
}

/// What the sidebar's quick connect needs from the app.
pub struct QuickConnect<'a> {
    /// Why the last quick connect failed, shown under the field.
    pub error: Option<&'a str>,
    /// What quick connect logs in with, in words (the key button's tooltip).
    pub login: &'a str,
    /// A key was chosen, not Automatic: the key button is drawn in the accent colour.
    pub chosen_key: bool,
    /// Draws the login choices in the key button's menu.
    pub menu: &'a mut dyn FnMut(&mut egui::Ui),
}

/// Inside the panel: 10 pt at the sides, 12 pt at the top and bottom.
const PAD: Vec2 = Vec2::new(10.0, 12.0);
const FIELD_H: f32 = 36.0;
const SPACE: f32 = 10.0;

/// The whole sidebar in `rect` (its panel): the header, the field that searches the bookmarks or
/// connects to an address, the tree, and a summary line.
#[allow(clippy::too_many_arguments)] // the app passes its parts; a struct would only rename them
pub fn show(
    ui: &mut egui::Ui,
    rect: Rect,
    state: &mut Sidebar,
    contents: Option<&Contents>,
    error: Option<&str>,
    quick: QuickConnect,
    icons: &IconCache,
    theme: &Theme,
) -> Vec<SidebarAction> {
    let mut actions = Vec::new();
    let inner = rect.shrink2(PAD);
    let header = Rect::from_min_size(inner.min, Vec2::new(inner.width(), 28.0));
    show_header(ui, header, state, contents, theme, &mut actions);
    let Some(contents) = contents else {
        ui.painter().text(
            Pos2::new(inner.left() + 6.0, header.bottom() + SPACE),
            egui::Align2::LEFT_TOP,
            "Bookmarks need a config folder.",
            theme.body_font(),
            theme.text_dim.color(),
        );
        return actions;
    };

    // The field. The arrow keys move through the matching bookmarks from it.
    let field_rect = Rect::from_min_size(
        Pos2::new(inner.left(), header.bottom() + SPACE),
        Vec2::new(inner.width(), FIELD_H),
    );
    let field_id = egui::Id::unique("climinal-sidebar-query");
    let before = rows(contents, &state.collapsed, &state.query);
    if ui.ctx().memory(|m| m.has_focus(field_id)) {
        let (down, up) = ui.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
            )
        });
        if down || up {
            step_pick(state, &before, down);
        }
    }
    let field = query_field(
        ui,
        field_rect,
        field_id,
        state,
        quick.login,
        quick.chosen_key,
        quick.menu,
        theme,
    );
    if field.changed() {
        state.picked = None;
    }
    // The field lets go of the keyboard on Escape; clear it then too.
    if (field.has_focus() || field.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        state.clear_query();
    }

    let rows = rows(contents, &state.collapsed, &state.query);
    let bookmarks: Vec<&Bookmark> = rows
        .iter()
        .filter_map(|r| match r {
            Row::Bookmark { bookmark, .. } => Some(*bookmark),
            Row::Folder { .. } => None,
        })
        .collect();
    if state
        .picked
        .as_ref()
        .is_some_and(|id| !bookmarks.iter().any(|b| &b.id == id))
    {
        state.picked = None;
    }
    let searching = !state.query.trim().is_empty();
    let target = connect_target(&state.query, bookmarks.is_empty()).map(str::to_owned);

    // Enter: the picked bookmark, else the address, else the first match.
    if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
        if let Some(id) = state.picked.clone() {
            actions.push(SidebarAction::Connect(id));
        } else if let Some(target) = &target {
            actions.push(SidebarAction::QuickConnect(target.clone()));
        } else if let Some(first) = bookmarks.first().filter(|_| searching) {
            actions.push(SidebarAction::Connect(first.id.clone()));
        }
    }

    let mut y = field_rect.bottom() + SPACE;
    for e in [quick.error, error].into_iter().flatten() {
        let galley = ui.painter().layout(
            e.to_owned(),
            theme.caption_font(),
            theme.danger.color(),
            inner.width() - 12.0,
        );
        let h = galley.size().y;
        ui.painter().galley(
            Pos2::new(inner.left() + 6.0, y),
            galley,
            theme.danger.color(),
        );
        y += h + 6.0;
    }
    if let Some(target) = &target {
        let row = Rect::from_min_size(
            Pos2::new(inner.left(), y),
            Vec2::new(inner.width(), FIELD_H),
        );
        if connect_row(ui, row, target, state.picked.is_none(), theme) {
            actions.push(SidebarAction::QuickConnect(target.clone()));
        }
        y = row.bottom() + 6.0;
    }
    if searching && !bookmarks.is_empty() {
        ui.painter().text(
            Pos2::new(inner.left() + 10.0, y + 4.0),
            egui::Align2::LEFT_TOP,
            "MATCHING BOOKMARKS",
            theme.small_font(),
            theme.text_dim.color(),
        );
        y += 22.0;
    }

    // The summary line at the bottom, under a rule.
    let footer = Rect::from_min_max(Pos2::new(inner.left(), inner.bottom() - 16.0), inner.max);
    ui.painter().hline(
        footer.x_range(),
        footer.top() - 8.5,
        egui::Stroke::new(1.0, theme.panel_rim.color()),
    );
    let folders = contents.all_folders().len();
    ui.painter().text(
        Pos2::new(footer.left() + 6.0, footer.center().y),
        egui::Align2::LEFT_CENTER,
        format!(
            "{} · {}",
            plural(contents.bookmarks.len(), "bookmark"),
            plural(folders, "folder")
        ),
        theme.caption_font(),
        theme.text_dim.color(),
    );
    ui.painter().text(
        Pos2::new(footer.right() - 6.0, footer.center().y),
        egui::Align2::RIGHT_CENTER,
        "Double-click opens",
        theme.caption_font(),
        theme.text_dim.color(),
    );

    let tree = Rect::from_min_max(
        Pos2::new(inner.left(), y),
        Pos2::new(inner.right(), footer.top() - 16.0),
    );
    ui.scope_builder(egui::UiBuilder::new().max_rect(tree), |ui| {
        tree_view(
            ui,
            state,
            &rows,
            target.is_some(),
            contents,
            icons,
            theme,
            &mut actions,
        );
    });
    dialogs(ui.ctx(), state, Some(contents), &mut actions, theme);
    actions
}

fn plural(n: usize, word: &str) -> String {
    match n {
        1 => format!("1 {word}"),
        n => format!("{n} {word}s"),
    }
}

/// Moves the arrow-key pick one bookmark down or up; up from the first goes back to the field.
fn step_pick(state: &mut Sidebar, rows: &[Row], down: bool) {
    let ids: Vec<&str> = rows
        .iter()
        .filter_map(|r| match r {
            Row::Bookmark { bookmark, .. } => Some(bookmark.id.as_str()),
            Row::Folder { .. } => None,
        })
        .collect();
    let at = state
        .picked
        .as_deref()
        .and_then(|p| ids.iter().position(|id| *id == p));
    let next = match (at, down) {
        (None, true) => ids.first(),
        (Some(i), true) => ids.get(i + 1).or(ids.get(i)),
        (Some(i), false) => i.checked_sub(1).and_then(|i| ids.get(i)),
        (None, false) => None,
    };
    state.picked = next.map(|id| (*id).to_owned());
    if let Some(id) = &state.picked {
        state.selected = Some(Selected::Bookmark(id.clone()));
        state.scroll_to_selected = true;
    }
}

/// A borderless icon button: the glyph brightens and a soft square shows on hover.
fn icon_button(
    ui: &mut egui::Ui,
    rect: Rect,
    id: egui::Id,
    glyph: &str,
    tip: &str,
    color: egui::Color32,
    theme: &Theme,
) -> egui::Response {
    let resp = ui.interact(rect, id, Sense::click());
    let hover = ui
        .ctx()
        .animate_bool_with_time(id.with("hover"), resp.hovered(), 0.12);
    ui.painter().rect_filled(
        rect,
        7.0,
        egui::Color32::TRANSPARENT.lerp_to_gamma(theme.widget_hover.color(), hover),
    );
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        glyph,
        theme.icon_font(theme.size.icon),
        color.lerp_to_gamma(theme.text.color(), hover * 0.6),
    );
    let label = tip.to_owned();
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
    resp.on_hover_text(tip)
}

/// The field: search the bookmarks, or type an address to connect to. A ✕ empties it; the key
/// button picks how quick connect logs in.
#[allow(clippy::too_many_arguments)]
fn query_field(
    ui: &mut egui::Ui,
    rect: Rect,
    id: egui::Id,
    state: &mut Sidebar,
    login: &str,
    chosen_key: bool,
    menu: &mut dyn FnMut(&mut egui::Ui),
    theme: &Theme,
) -> egui::Response {
    let focused = ui.ctx().memory(|m| m.has_focus(id));
    let p = ui.painter();
    p.rect_filled(rect, 9.0, theme.widget_fill.color());
    if focused {
        p.rect_stroke(
            rect.expand(1.0),
            10.0,
            egui::Stroke::new(3.0, theme.accent.color().gamma_multiply(0.35)),
            egui::StrokeKind::Outside,
        );
    }
    p.rect_stroke(
        rect,
        9.0,
        egui::Stroke::new(
            1.0,
            if focused {
                theme.accent.color()
            } else {
                theme.widget_rim.color()
            },
        ),
        egui::StrokeKind::Inside,
    );
    p.text(
        Pos2::new(rect.left() + 18.0, rect.center().y),
        egui::Align2::CENTER_CENTER,
        ph::MAGNIFYING_GLASS,
        theme.icon_font(theme.size.icon),
        theme.text_dim.color(),
    );

    let key = Rect::from_center_size(
        Pos2::new(rect.right() - 18.0, rect.center().y),
        Vec2::splat(28.0),
    );
    let key_color = if chosen_key {
        theme.accent_fg()
    } else {
        theme.text_dim.color()
    };
    let key_resp = icon_button(
        ui,
        key,
        id.with("key"),
        ph::KEY,
        &format!("Quick connect logs in with: {login}"),
        key_color,
        theme,
    );
    egui::Popup::menu(&key_resp)
        .align(egui::RectAlign::BOTTOM_END)
        .width(380.0)
        .show(|ui| {
            // One line per key: name, type, fingerprint.
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            ui.label(
                egui::RichText::new("QUICK CONNECT LOGS IN WITH")
                    .font(theme.small_font())
                    .color(theme.text_dim.color()),
            );
            menu(ui);
        });

    let mut right = key.left() - 2.0;
    if !state.query.is_empty() {
        let clear =
            Rect::from_center_size(Pos2::new(right - 12.0, rect.center().y), Vec2::splat(24.0));
        if icon_button(
            ui,
            clear,
            id.with("clear"),
            ph::X,
            "Clear",
            theme.text_dim.color(),
            theme,
        )
        .clicked()
        {
            state.clear_query();
            ui.ctx().memory_mut(|m| m.request_focus(id));
        }
        right = clear.left() - 2.0;
    }

    let text = Rect::from_min_max(
        Pos2::new(rect.left() + 32.0, rect.top()),
        Pos2::new(right, rect.bottom()),
    );
    let field = ui.put(
        text,
        egui::TextEdit::singleline(&mut state.query)
            .id(id)
            .frame(egui::Frame::NONE)
            .font(theme.body_font())
            .hint_text("Search, or user@host to connect")
            .desired_width(text.width())
            .align(egui::Align2::LEFT_CENTER),
    );
    if std::mem::take(&mut state.focus_query) {
        field.request_focus();
    }
    field
}

/// "Connect to user@host" under the field; `enter` shows that Enter does it. Returns a click.
fn connect_row(ui: &mut egui::Ui, rect: Rect, target: &str, enter: bool, theme: &Theme) -> bool {
    let resp = ui.interact(
        rect,
        egui::Id::unique("climinal-sidebar-connect"),
        Sense::click(),
    );
    let accent = theme.accent.color();
    let p = ui.painter();
    p.rect_filled(
        rect,
        8.0,
        accent.gamma_multiply(if resp.hovered() { 0.2 } else { 0.13 }),
    );
    p.rect_stroke(
        rect,
        8.0,
        egui::Stroke::new(1.0, accent.gamma_multiply(0.35)),
        egui::StrokeKind::Inside,
    );
    p.text(
        Pos2::new(rect.left() + 18.0, rect.center().y),
        egui::Align2::CENTER_CENTER,
        ph::ARROW_RIGHT,
        theme.icon_font(theme.size.icon),
        accent,
    );
    let mut right = rect.right() - 8.0;
    if enter {
        let kbd = ui.painter().layout_no_wrap(
            "Enter".to_owned(),
            theme.small_font(),
            theme.text_dim.color(),
        );
        let chip = Rect::from_min_size(
            Pos2::new(right - kbd.size().x - 12.0, rect.center().y - 9.0),
            Vec2::new(kbd.size().x + 12.0, 18.0),
        );
        ui.painter().rect_stroke(
            chip,
            5.0,
            egui::Stroke::new(1.0, theme.widget_rim.color()),
            egui::StrokeKind::Inside,
        );
        ui.painter().galley(
            chip.center() - kbd.size() / 2.0,
            kbd,
            theme.text_dim.color(),
        );
        right = chip.left() - 8.0;
    }
    let x = rect.left() + 34.0;
    let mut job = LayoutJob::default();
    job.append(
        "Connect to ",
        0.0,
        egui::TextFormat::simple(theme.body_font(), theme.text_dim.color()),
    );
    job.append(
        target,
        0.0,
        egui::TextFormat::simple(theme.body_font(), theme.text.color()),
    );
    job.wrap = egui::text::TextWrapping {
        max_width: (right - x).max(12.0),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    let galley = ui.fonts_mut(|f| f.layout_job(job));
    ui.painter().galley(
        Pos2::new(x, rect.center().y - galley.size().y / 2.0),
        galley,
        theme.text.color(),
    );
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Connect to {target}"))
    });
    resp.clicked()
}

fn show_header(
    ui: &mut egui::Ui,
    rect: Rect,
    state: &mut Sidebar,
    contents: Option<&Contents>,
    theme: &Theme,
    actions: &mut Vec<SidebarAction>,
) {
    let usable = contents.is_some();
    ui.painter().text(
        Pos2::new(rect.left() + 6.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        "Bookmarks",
        theme.title_font(),
        theme.text.color(),
    );
    let button = |ui: &mut egui::Ui, slot: usize, icon: &str, tip: &str| {
        let r = Rect::from_min_size(
            Pos2::new(rect.right() - 28.0 - slot as f32 * 30.0, rect.top()),
            Vec2::splat(28.0),
        );
        let id = egui::Id::unique(("climinal-sidebar-header", slot));
        icon_button(ui, r, id, icon, tip, theme.text_dim.color(), theme).clicked()
    };
    if button(ui, 0, ph::CARET_DOUBLE_LEFT, "Hide the sidebar") {
        actions.push(SidebarAction::Hide);
    }
    if button(ui, 2, ph::PLUS, "New bookmark") && usable {
        let folder = match &state.selected {
            Some(Selected::Folder(f)) => f.clone(),
            Some(Selected::Bookmark(id)) => contents
                .and_then(|c| c.get(id))
                .map(|b| b.folder.clone())
                .unwrap_or_default(),
            None => String::new(),
        };
        actions.push(SidebarAction::New { folder });
    }
    if button(ui, 1, ph::FOLDER_PLUS, "New folder") && usable {
        let parent = match &state.selected {
            Some(Selected::Folder(f)) => f.clone(),
            _ => String::new(),
        };
        state.open_dialog(Dialog::NewFolder {
            parent,
            name: String::new(),
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn tree_view(
    ui: &mut egui::Ui,
    state: &mut Sidebar,
    rows: &[Row],
    connectable: bool,
    contents: &Contents,
    icons: &IconCache,
    theme: &Theme,
    actions: &mut Vec<SidebarAction>,
) {
    #[cfg(test)]
    state.drawn.clear();
    let area = ui.available_rect_before_wrap();
    if rows.is_empty() && !connectable {
        let text = if !state.query.trim().is_empty() {
            "No bookmarks match."
        } else {
            "No bookmarks yet.\nClick + above, or right-click a tab\nand choose \"Save as bookmark\"."
        };
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            ui.label(egui::RichText::new(text).color(theme.text_dim.color()));
        });
    }
    // The space around the rows: drop to the top level, right-click for a new folder.
    // Registered before the rows, so the rows (on top) get their own clicks.
    let background = ui.interact(
        area,
        egui::Id::unique("climinal-bookmark-tree-bg"),
        Sense::click(),
    );
    let painter = ui.painter_at(area);
    ui.spacing_mut().item_spacing.y = 0.0;
    let mut scroll = egui::ScrollArea::vertical().auto_shrink([false, false]);
    if std::mem::take(&mut state.scroll_to_selected) {
        let index = rows.iter().position(|r| match (r, &state.selected) {
            (Row::Bookmark { bookmark, .. }, Some(Selected::Bookmark(id))) => &bookmark.id == id,
            (Row::Folder { path, .. }, Some(Selected::Folder(f))) => path == f,
            _ => false,
        });
        let (offset, height) = state.view;
        if let Some(y) = index.map(|i| i as f32 * ROW_H)
            && (y < offset || y + ROW_H > offset + height)
        {
            // Out of sight: bring it in, with a couple of rows of context above it.
            scroll = scroll.vertical_scroll_offset((y - 2.0 * ROW_H).max(0.0));
        }
    }
    let shown = scroll.show_rows(ui, ROW_H, rows.len(), |ui, range| {
        for row in &rows[range] {
            tree_row(ui, row, state, contents, icons, theme, &painter, actions);
        }
    });
    state.view = (shown.state.clamped_offset().y, shown.inner_rect.height());

    // Rows took drops on them above; what is left landed on the background.
    if let Some(dragged) = background.dnd_release_payload::<Dragged>() {
        drop_into(&dragged, "", contents, state, actions);
    }
    if background.clicked() {
        state.selected = None;
    }
    background.context_menu(|ui| {
        if ui.button("New bookmark…").clicked() {
            actions.push(SidebarAction::New {
                folder: String::new(),
            });
        }
        if ui.button("New folder…").clicked() {
            state.open_dialog(Dialog::NewFolder {
                parent: String::new(),
                name: String::new(),
            });
        }
    });
    if egui::DragAndDrop::has_payload_of_type::<Dragged>(ui.ctx()) {
        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
    }
}

#[allow(clippy::too_many_arguments)]
fn tree_row(
    ui: &mut egui::Ui,
    row: &Row,
    state: &mut Sidebar,
    contents: &Contents,
    icons: &IconCache,
    theme: &Theme,
    painter: &egui::Painter,
    actions: &mut Vec<SidebarAction>,
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_H), Sense::hover());
    let (id, depth, selected, target) = match row {
        Row::Folder { path, depth, .. } => (
            egui::Id::unique(("climinal-bookmark-folder", path)),
            *depth,
            state.selected == Some(Selected::Folder(path.clone())),
            path.as_str(),
        ),
        Row::Bookmark { bookmark, depth } => (
            egui::Id::unique(("climinal-bookmark", &bookmark.id)),
            *depth,
            state.selected == Some(Selected::Bookmark(bookmark.id.clone())),
            bookmark.folder.as_str(),
        ),
    };
    let resp = ui.interact(rect, id, Sense::click_and_drag());
    #[cfg(test)]
    state.drawn.push((
        match row {
            Row::Folder { path, .. } => path.clone(),
            Row::Bookmark { bookmark, .. } => bookmark.name.clone(),
        },
        rect,
    ));
    resp.dnd_set_drag_payload(match row {
        Row::Folder { path, .. } => Dragged::Folder(path.clone()),
        Row::Bookmark { bookmark, .. } => Dragged::Bookmark(bookmark.id.clone()),
    });
    let drop_here = resp
        .dnd_hover_payload::<Dragged>()
        .is_some_and(|d| can_drop(&d, target, contents));
    if let Some(dragged) = resp.dnd_release_payload::<Dragged>() {
        drop_into(&dragged, target, contents, state, actions);
    }

    // Look: a raised pill under the selected row, a soft one on hover, a line per level.
    let hover = ui
        .ctx()
        .animate_bool_with_time(id.with("hover"), resp.hovered(), 0.12);
    let shape_r = rect.shrink2(Vec2::new(0.0, 0.5));
    if selected {
        painter.rect_filled(
            shape_r.translate(Vec2::new(0.0, 1.0)),
            8.0,
            theme.panel_shadow.color().gamma_multiply(0.5),
        );
        painter.rect_filled(shape_r, 8.0, theme.raised_fill.color());
        painter.hline(
            (shape_r.left() + 8.0)..=(shape_r.right() - 8.0),
            shape_r.top() + 0.5,
            egui::Stroke::new(1.0, theme.panel_highlight.color()),
        );
    } else {
        painter.rect_filled(
            shape_r,
            8.0,
            theme.widget_fill.color().gamma_multiply(hover),
        );
    }
    if drop_here {
        painter.rect_stroke(
            shape_r,
            8.0,
            egui::Stroke::new(1.5, theme.accent_fg()),
            egui::StrokeKind::Inside,
        );
    }
    for level in 0..depth {
        painter.vline(
            rect.left() + 15.5 + level as f32 * INDENT,
            rect.y_range(),
            egui::Stroke::new(1.0, theme.panel_rim.color().gamma_multiply(0.7)),
        );
    }
    let mid = rect.center().y;
    let right = rect.right() - 8.0;
    let (name, detail) = match row {
        Row::Folder {
            path, open, count, ..
        } => {
            let mut x = rect.left() + 8.0 + depth as f32 * INDENT;
            painter.text(
                Pos2::new(x + 5.0, mid),
                egui::Align2::CENTER_CENTER,
                if *open {
                    ph::CARET_DOWN
                } else {
                    ph::CARET_RIGHT
                },
                theme.icon_font(theme.size.icon_tiny),
                theme.text_dim.color(),
            );
            x += 18.0;
            // A folder shows an icon only when one was chosen for it.
            let style = contents.folder_icons.get(path);
            if let Some(chosen) = style.and_then(|s| s.icon.as_deref()) {
                let color = style
                    .and_then(|s| s.color.as_deref())
                    .and_then(icon_set::parse_color)
                    .map_or(theme.accent_fg(), |c| theme.readable_icon(c));
                icons.resolve(ui.ctx(), Some(chosen), ph::FOLDER).paint(
                    painter,
                    Pos2::new(x + 7.5, mid),
                    15.0,
                    color,
                );
                x += 23.0;
            }
            // The count in a pill at the right.
            let n = ui.painter().layout_no_wrap(
                count.to_string(),
                theme.small_font(),
                theme.text_dim.color(),
            );
            let pill = Rect::from_min_max(
                Pos2::new(right - (n.size().x + 12.0).max(18.0), mid - 9.0),
                Pos2::new(right, mid + 9.0),
            );
            painter.rect_filled(pill, 9.0, theme.widget_fill.color());
            painter.galley(pill.center() - n.size() / 2.0, n, theme.text_dim.color());
            ((x, folder_name(path).to_owned(), pill.left() - 8.0), None)
        }
        Row::Bookmark { bookmark, .. } => {
            let x = rect.left() + 12.0 + depth as f32 * INDENT;
            let color = bookmark
                .icon_color
                .as_deref()
                .and_then(parse_hex)
                .map_or(theme.accent_fg(), |c| theme.readable_icon(c.color()));
            icons
                .resolve(ui.ctx(), bookmark.icon.as_deref(), kind_icon(bookmark))
                .paint(painter, Pos2::new(x + 7.5, mid), 15.0, color);
            (
                (x + 23.0, bookmark.name.clone(), right),
                Some(address(bookmark)),
            )
        }
    };
    // The name comes first; the address gets what is left, at most 110 pt (and hides when that is
    // too little).
    let (x, name, name_right) = name;
    let room = (name_right - x).max(12.0);
    let name_galley = elided(ui, name, theme.body_font(), theme.text.color(), room);
    let detail_room = (room - name_galley.size().x - 10.0).min(110.0);
    painter.galley(
        Pos2::new(x, mid - name_galley.size().y / 2.0),
        name_galley,
        theme.text.color(),
    );
    if let Some(detail) = detail
        && detail_room >= 36.0
    {
        let detail_galley = elided(
            ui,
            detail,
            theme.caption_font(),
            theme.text_dim.color(),
            detail_room,
        );
        painter.galley(
            Pos2::new(
                right - detail_galley.size().x,
                mid - detail_galley.size().y / 2.0,
            ),
            detail_galley,
            theme.text_dim.color(),
        );
    }

    // Behaviour.
    match row {
        Row::Folder { path, .. } => {
            if resp.clicked() {
                state.selected = Some(Selected::Folder(path.clone()));
                if !state.collapsed.remove(path) {
                    state.collapsed.insert(path.clone());
                }
            }
            resp.context_menu(|ui| folder_menu(ui, path, row, state, actions));
        }
        Row::Bookmark { bookmark, .. } => {
            if resp.double_clicked() {
                actions.push(SidebarAction::Connect(bookmark.id.clone()));
            } else if resp.clicked() || resp.secondary_clicked() {
                state.selected = Some(Selected::Bookmark(bookmark.id.clone()));
            }
            if !resp.dragged() {
                let tip = match bookmark.kind {
                    BookmarkKind::Local => format!("{}\nDouble-click to open", bookmark.name),
                    _ => format!(
                        "{}\n{}\nDouble-click to connect",
                        bookmark.name,
                        address(bookmark)
                    ),
                };
                resp.clone().on_hover_text_at_pointer(tip);
            }
            resp.context_menu(|ui| bookmark_menu(ui, bookmark, state, actions));
        }
    }
    if resp.dragged() {
        // What is being carried, next to the pointer.
        if let Some(p) = ui.ctx().pointer_interact_pos() {
            let label = match row {
                Row::Folder { path, .. } => format!("{}  {}", ph::FOLDER, folder_name(path)),
                Row::Bookmark { bookmark, .. } => {
                    format!("{}  {}", glyph_of(bookmark), bookmark.name)
                }
            };
            egui::Area::new(id.with("drag-ghost"))
                .order(egui::Order::Tooltip)
                .fixed_pos(p + Vec2::new(14.0, 6.0))
                .interactable(false)
                .show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| ui.label(label));
                });
        }
    }
}

fn bookmark_menu(
    ui: &mut egui::Ui,
    bookmark: &Bookmark,
    state: &mut Sidebar,
    actions: &mut Vec<SidebarAction>,
) {
    ui.set_min_width(170.0);
    if ui.button("Connect").clicked() {
        actions.push(SidebarAction::Connect(bookmark.id.clone()));
    }
    ui.add_enabled(false, egui::Button::new("Connect in split"))
        .on_disabled_hover_text("Split panes come in a later version.");
    ui.separator();
    if ui.button("Edit…").clicked() {
        actions.push(SidebarAction::Edit(bookmark.id.clone()));
    }
    if ui.button("Change icon…").clicked() {
        actions.push(SidebarAction::BookmarkIcon(bookmark.id.clone()));
    }
    let fav = if bookmark.favourite {
        "Remove from favourites"
    } else {
        "Add to favourites"
    };
    if ui
        .button(fav)
        .on_hover_text("Favourites are listed on the start page.")
        .clicked()
    {
        let mut b = bookmark.clone();
        b.favourite = !b.favourite;
        actions.push(SidebarAction::Change(Change::Update(b)));
    }
    if ui.button("Duplicate").clicked() {
        let mut copy = bookmark.clone();
        copy.id = crate::config::bookmarks::new_id();
        copy.name = format!("{} (copy)", bookmark.name);
        // Saved passwords stay with the original.
        copy.password_saved = false;
        copy.passphrase_saved = false;
        state.selected = Some(Selected::Bookmark(copy.id.clone()));
        actions.push(SidebarAction::Change(Change::Add(copy)));
    }
    if ui.button("Delete…").clicked() {
        state.open_dialog(Dialog::DeleteBookmark {
            id: bookmark.id.clone(),
            name: bookmark.name.clone(),
        });
    }
    ui.separator();
    if ui.button("New folder…").clicked() {
        state.open_dialog(Dialog::NewFolder {
            parent: bookmark.folder.clone(),
            name: String::new(),
        });
    }
}

fn folder_menu(
    ui: &mut egui::Ui,
    path: &str,
    row: &Row,
    state: &mut Sidebar,
    actions: &mut Vec<SidebarAction>,
) {
    ui.set_min_width(170.0);
    if ui.button("New bookmark…").clicked() {
        actions.push(SidebarAction::New {
            folder: path.to_owned(),
        });
    }
    if ui.button("New folder…").clicked() {
        state.open_dialog(Dialog::NewFolder {
            parent: path.to_owned(),
            name: String::new(),
        });
    }
    if ui.button("Rename…").clicked() {
        state.open_dialog(Dialog::RenameFolder {
            path: path.to_owned(),
            name: folder_name(path).to_owned(),
        });
    }
    if ui.button("Change icon…").clicked() {
        actions.push(SidebarAction::FolderIcon(path.to_owned()));
    }
    if ui.button("Delete…").clicked() {
        let count = match row {
            Row::Folder { count, .. } => *count,
            Row::Bookmark { .. } => 0,
        };
        state.open_dialog(Dialog::DeleteFolder {
            path: path.to_owned(),
            count,
        });
    }
}

/// Can `dragged` be dropped into `folder`?
fn can_drop(dragged: &Dragged, folder: &str, contents: &Contents) -> bool {
    match dragged {
        Dragged::Bookmark(id) => contents.get(id).is_some_and(|b| b.folder != folder),
        Dragged::Folder(path) => folder_parent(path) != folder && !in_folder(folder, path),
    }
}

fn drop_into(
    dragged: &Dragged,
    folder: &str,
    contents: &Contents,
    state: &mut Sidebar,
    actions: &mut Vec<SidebarAction>,
) {
    if !can_drop(dragged, folder, contents) {
        return;
    }
    match dragged {
        Dragged::Bookmark(id) => {
            let Some(b) = contents.get(id) else { return };
            // The folder it leaves stays, even if this empties it.
            if !b.folder.is_empty() {
                actions.push(SidebarAction::Change(Change::AddFolder(b.folder.clone())));
            }
            let mut moved = b.clone();
            moved.folder = folder.to_owned();
            state.reveal(&moved);
            actions.push(SidebarAction::Change(Change::Update(moved)));
        }
        Dragged::Folder(path) => {
            let to = join(folder, folder_name(path));
            state.collapsed.remove(folder);
            state.selected = Some(Selected::Folder(to.clone()));
            actions.push(SidebarAction::Change(Change::MoveFolder {
                from: path.clone(),
                to,
            }));
        }
    }
}

fn join(parent: &str, name: &str) -> String {
    normalize_folder(&format!("{parent}/{name}"))
}

/// Why a folder name can't be used (in `parent`), if it can't.
fn folder_name_problem(
    name: &str,
    parent: &str,
    contents: &Contents,
    except: Option<&str>,
) -> Option<&'static str> {
    let name = name.trim();
    if name.is_empty() {
        return Some("Enter a name");
    }
    if name.contains(['/', '\\']) {
        return Some("A name can't contain / or \\");
    }
    let path = join(parent, name);
    let taken = contents
        .all_folders()
        .iter()
        .any(|f| f.eq_ignore_ascii_case(&path) && Some(f.as_str()) != except);
    taken.then_some("There is already a folder with that name")
}

fn dialogs(
    ctx: &egui::Context,
    state: &mut Sidebar,
    contents: Option<&Contents>,
    actions: &mut Vec<SidebarAction>,
    theme: &Theme,
) {
    let (Some(dialog), Some(contents)) = (state.dialog.as_mut(), contents) else {
        state.dialog = None;
        return;
    };
    let focus = std::mem::take(&mut state.focus_dialog);
    let (title, primary, danger, glyph) = match &*dialog {
        Dialog::NewFolder { .. } => ("New folder".to_owned(), "Create", false, ph::FOLDER_PLUS),
        Dialog::RenameFolder { .. } => (
            "Rename folder".to_owned(),
            "Rename",
            false,
            ph::PENCIL_SIMPLE,
        ),
        Dialog::DeleteBookmark { name, .. } => {
            (format!("Delete \"{name}\"?"), "Delete", true, ph::TRASH)
        }
        Dialog::DeleteFolder { path, .. } => (
            format!("Delete \"{}\"?", folder_name(path)),
            "Delete",
            true,
            ph::TRASH,
        ),
    };
    let subtitle = match &*dialog {
        Dialog::NewFolder { parent, .. } if !parent.is_empty() => format!("In {parent}"),
        Dialog::RenameFolder { path, .. } => path.clone(),
        _ => String::new(),
    };
    let icon_color = if danger {
        theme.danger
    } else {
        theme.accent_fg_hex()
    };
    let mut ready = true;
    let mut clicked = dlg::Actions::default();
    let shown = dlg::Dialog::new("bookmark-folder", title, theme)
        .width(360.0)
        .subtitle(subtitle)
        .danger(danger)
        .icon(dlg::glyph(glyph, icon_color.color(), theme))
        .show(ctx, |ui, part| match part {
            dlg::Part::Body => ready = dialog_body(ui, dialog, contents, focus, theme),
            dlg::Part::Footer => {
                let kind = if danger {
                    dlg::Kind::Danger
                } else {
                    dlg::Kind::Primary
                };
                clicked = dlg::actions(ui, Some("Cancel"), primary, kind, ready, theme);
            }
        });
    let mut close = clicked.cancel || shown.close;
    let mut done: Option<Vec<Change>> = None;
    let mut select = None;
    if (clicked.primary || shown.enter) && ready {
        match dialog {
            Dialog::NewFolder { parent, name } => {
                let path = join(parent, name);
                select = Some(Selected::Folder(path.clone()));
                done = Some(vec![Change::AddFolder(path)]);
            }
            Dialog::RenameFolder { path, name } => {
                if name.trim() == folder_name(path) {
                    close = true;
                } else {
                    let to = join(folder_parent(path), name);
                    select = Some(Selected::Folder(to.clone()));
                    done = Some(vec![Change::MoveFolder {
                        from: path.clone(),
                        to,
                    }]);
                }
            }
            Dialog::DeleteBookmark { id, .. } => {
                done = Some(vec![Change::Remove(id.clone())]);
            }
            Dialog::DeleteFolder { path, .. } => {
                done = Some(vec![Change::RemoveFolder(path.clone())]);
            }
        }
    }
    if let Some(changes) = done {
        actions.extend(changes.into_iter().map(SidebarAction::Change));
        if let Some(s) = select {
            if let Selected::Folder(f) = &s {
                let mut parent = folder_parent(f);
                while !parent.is_empty() {
                    state.collapsed.remove(parent);
                    parent = folder_parent(parent);
                }
            }
            state.selected = Some(s);
        }
        close = true;
    }
    if close {
        state.dialog = None;
    }
}

/// The dialog's fields; returns whether its action can go ahead.
fn dialog_body(
    ui: &mut egui::Ui,
    dialog: &mut Dialog,
    contents: &Contents,
    focus: bool,
    theme: &Theme,
) -> bool {
    match dialog {
        Dialog::NewFolder { parent, name } => {
            let field = dlg::labeled(ui, "Name", theme, |ui| {
                ui.add(
                    egui::TextEdit::singleline(name)
                        .hint_text("Folder name")
                        .desired_width(f32::INFINITY),
                )
            });
            if focus {
                field.request_focus();
            }
            let problem = folder_name_problem(name, parent, contents, None);
            if let Some(p) = problem.filter(|_| !name.trim().is_empty()) {
                dlg::error(ui, p, theme);
            }
            problem.is_none()
        }
        Dialog::RenameFolder { path, name } => {
            let field = dlg::labeled(ui, "Name", theme, |ui| {
                ui.add(egui::TextEdit::singleline(name).desired_width(f32::INFINITY))
            });
            if focus {
                field.request_focus();
            }
            let unchanged = name.trim() == folder_name(path);
            let problem = if unchanged {
                None
            } else {
                folder_name_problem(name, folder_parent(path), contents, Some(path))
            };
            if let Some(p) = problem {
                dlg::error(ui, p, theme);
            }
            problem.is_none()
        }
        Dialog::DeleteBookmark { .. } => {
            dlg::note(ui, "The bookmark is removed. Open tabs stay open.", theme);
            true
        }
        Dialog::DeleteFolder { count, .. } => {
            dlg::note(
                ui,
                match count {
                    0 => "The folder is empty.".to_owned(),
                    1 => "The bookmark in it is deleted too.".to_owned(),
                    n => format!("The {n} bookmarks in it are deleted too."),
                },
                theme,
            );
            true
        }
    }
}
/// The bookmark's icon until custom icons (T5.4): one per kind.
pub fn kind_icon(bookmark: &Bookmark) -> &'static str {
    match bookmark.kind {
        BookmarkKind::Ssh => crate::workspace::SSH_ICON,
        BookmarkKind::Telnet => crate::workspace::TELNET_ICON,
        BookmarkKind::Local => bookmark
            .shell
            .as_deref()
            .and_then(crate::transport::shells::kind_of_setting)
            .map_or(ph::TERMINAL_WINDOW, crate::workspace::shell_icon),
    }
}

/// The bookmark's glyph: its own Phosphor icon, else the default (an image has no glyph).
pub fn glyph_of(bookmark: &Bookmark) -> &'static str {
    match bookmark.icon.as_deref().and_then(icon_set::parse) {
        Some(icon_set::Icon::Glyph(g)) => g,
        _ => kind_icon(bookmark),
    }
}

/// `user@host[:port]` for the row, or the shell for local bookmarks.
fn address(b: &Bookmark) -> String {
    match b.kind {
        BookmarkKind::Local => b.shell.clone().unwrap_or_default(),
        kind => {
            let mut s = String::new();
            if !b.user.is_empty() {
                s.push_str(&b.user);
                s.push('@');
            }
            s.push_str(&b.host);
            if let Some(port) = b.port.filter(|p| Some(*p) != kind.default_port()) {
                s.push_str(&format!(":{port}"));
            }
            s
        }
    }
}

fn elided(
    ui: &egui::Ui,
    text: String,
    font: FontId,
    color: egui::Color32,
    max_width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = LayoutJob::single_section(text, egui::TextFormat::simple(font, color));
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

    fn bm(name: &str, folder: &str, host: &str) -> Bookmark {
        let mut b = Bookmark::new(BookmarkKind::Ssh, name);
        b.folder = folder.into();
        b.host = host.into();
        b
    }

    fn sample() -> Contents {
        let mut c = Contents::default();
        for b in [
            bm("web-2", "Prod/Web", "10.0.0.6"),
            bm("Web-1", "Prod/Web", "10.0.0.5"),
            bm("db", "Prod", "10.0.1.1"),
            bm("router", "", "192.0.2.1"),
            bm("lab", "Lab", "lab.local"),
        ] {
            c.add(b);
        }
        c.add_folder("Empty");
        c
    }

    fn names(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                Row::Folder {
                    path,
                    depth,
                    open,
                    count,
                } => {
                    format!(
                        "{}{}/{}{}",
                        "  ".repeat(*depth),
                        path,
                        count,
                        if *open { "" } else { "+" }
                    )
                }
                Row::Bookmark { bookmark, depth } => {
                    format!("{}{}", "  ".repeat(*depth), bookmark.name)
                }
            })
            .collect()
    }

    #[test]
    fn tree_order_folders_first_then_by_name() {
        let c = sample();
        let rows = rows(&c, &HashSet::new(), "");
        assert_eq!(
            names(&rows),
            [
                "Empty/0",
                "Lab/1",
                "  lab",
                "Prod/3",
                "  Prod/Web/2",
                "    Web-1",
                "    web-2",
                "  db",
                "router",
            ]
        );
    }

    #[test]
    fn collapsed_folders_hide_their_contents() {
        let c = sample();
        let collapsed: HashSet<String> = ["Prod".to_owned()].into();
        let rows = rows(&c, &collapsed, "");
        assert_eq!(
            names(&rows),
            ["Empty/0", "Lab/1", "  lab", "Prod/3+", "router"]
        );
    }

    #[test]
    fn search_matches_name_host_and_user_and_opens_folders() {
        let mut c = sample();
        let mut r = bm("x", "Lab", "h");
        r.user = "deploy".into();
        c.add(r);
        let collapsed: HashSet<String> = ["Prod".to_owned(), "Prod/Web".to_owned()].into();
        assert_eq!(
            names(&rows(&c, &collapsed, "WEB")),
            ["Prod/2", "  Prod/Web/2", "    Web-1", "    web-2"]
        );
        assert_eq!(names(&rows(&c, &collapsed, "10.0.1")), ["Prod/1", "  db"]);
        assert_eq!(names(&rows(&c, &collapsed, "deplo")), ["Lab/1", "  x"]);
        assert!(rows(&c, &collapsed, "nothing").is_empty());
    }

    #[test]
    fn dropping_rules() {
        let c = sample();
        let web1 = c.bookmarks.iter().find(|b| b.name == "Web-1").unwrap();
        let drag = Dragged::Bookmark(web1.id.clone());
        assert!(!can_drop(&drag, "Prod/Web", &c), "already there");
        assert!(can_drop(&drag, "", &c));
        let folder = Dragged::Folder("Prod".into());
        assert!(!can_drop(&folder, "Prod/Web", &c), "never into itself");
        assert!(!can_drop(&folder, "", &c), "already at the top");
        assert!(can_drop(&folder, "Lab", &c));

        let mut state = Sidebar::default();
        let mut actions = Vec::new();
        drop_into(&drag, "Lab", &c, &mut state, &mut actions);
        let mut after = c.clone();
        for a in &actions {
            let SidebarAction::Change(ch) = a else {
                panic!()
            };
            after.apply(ch);
        }
        assert_eq!(after.get(&web1.id).unwrap().folder, "Lab");
        assert!(after.all_folders().contains(&"Prod/Web".to_owned()), "kept");
    }

    #[test]
    fn search_matches_user_at_host_and_ignores_the_scheme() {
        let mut c = sample();
        let mut admin = bm("backup", "", "10.0.0.9");
        admin.user = "admin".into();
        c.add(admin);
        let found = |typed: &str| names(&rows(&c, &HashSet::new(), typed));
        assert_eq!(found("ssh://admin@10"), ["backup"]);
        assert_eq!(found("ADMIN@10.0.0.9"), ["backup"]);
        assert_eq!(found("telnet://192.0.2"), ["router"]);
    }

    #[test]
    fn what_reads_as_an_address() {
        for typed in [
            "user@host",
            "deploy@10.0.0.5:2222",
            "10.0.0.5",
            "server.example.org",
            "router:23",
            "telnet://router",
            "ssh://me@box",
            "me@corp.com@jump",
            "admin@[fe80::1]:22",
            "  web-1.lan  ",
        ] {
            assert!(connect_target(typed, false).is_some(), "{typed}");
        }
        for typed in [
            "",
            "web",
            "two words",
            "user@",
            "@host",
            "host:port",
            "-dash.lan",
        ] {
            assert!(connect_target(typed, false).is_none(), "{typed}");
        }
        // A bare name is an address only when no bookmark matches it.
        assert_eq!(connect_target(" nas ", true), Some("nas"));
        assert!(connect_target("two words", true).is_none());
    }
    #[test]
    fn local_bookmarks_get_their_shells_icon() {
        let mut b = Bookmark::new(BookmarkKind::Local, "x");
        assert_eq!(kind_icon(&b), ph::TERMINAL_WINDOW);
        b.shell = Some("wsl:Ubuntu".into());
        assert_eq!(kind_icon(&b), ph::LINUX_LOGO);
        b.shell = Some("cmd".into());
        assert_eq!(kind_icon(&b), ph::TERMINAL);
        b.icon = Some("phosphor:database".into());
        assert_eq!(glyph_of(&b), ph::DATABASE);
        b.icon = Some("file:x.png".into());
        assert_eq!(glyph_of(&b), ph::TERMINAL);
    }

    #[test]
    fn folder_names_are_checked() {
        let c = sample();
        assert!(folder_name_problem(" ", "", &c, None).is_some());
        assert!(folder_name_problem("a/b", "", &c, None).is_some());
        assert!(
            folder_name_problem("prod", "", &c, None).is_some(),
            "case-insensitive"
        );
        assert!(
            folder_name_problem("Prod", "", &c, Some("Prod")).is_none(),
            "itself"
        );
        assert!(folder_name_problem("New", "Prod", &c, None).is_none());
    }

    /// Drives the real sidebar through egui frames with synthetic input.
    struct Harness {
        ctx: egui::Context,
        time: f64,
        state: Sidebar,
        contents: Contents,
        theme: Theme,
        icons: IconCache,
        actions: Vec<SidebarAction>,
    }

    impl Harness {
        fn new(contents: Contents) -> Self {
            let mut h = Self {
                ctx: egui::Context::default(),
                time: 0.0,
                state: Sidebar::default(),
                contents,
                theme: Theme::default(),
                icons: IconCache::new(None),
                actions: Vec::new(),
            };
            h.frame(Vec::new());
            h.frame(Vec::new());
            h
        }

        fn frame(&mut self, events: Vec<egui::Event>) {
            self.time += 0.05;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(320.0, 900.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let (state, contents, theme, icons) =
                (&mut self.state, &self.contents, &self.theme, &self.icons);
            let mut out = Vec::new();
            let mut output = self.ctx.run_ui(input, |ui| {
                out.extend(show(
                    ui,
                    Rect::from_min_max(Pos2::new(10.0, 10.0), Pos2::new(310.0, 890.0)),
                    state,
                    Some(contents),
                    None,
                    QuickConnect {
                        error: None,
                        login: "Automatic",
                        chosen_key: false,
                        menu: &mut |_| {},
                    },
                    icons,
                    theme,
                ));
            });
            // No renderer here: drop the font texture uploads on purpose.
            output.textures_delta.clear();
            // Changes land like the app's BookmarkSync would apply them.
            for a in &out {
                if let SidebarAction::Change(c) = a {
                    self.contents.apply(c);
                }
            }
            self.actions.extend(out);
        }

        fn at(&self, label: &str) -> Pos2 {
            self.state
                .drawn
                .iter()
                .find(|(l, _)| l == label)
                .unwrap_or_else(|| panic!("{label} not drawn: {:?}", self.labels()))
                .1
                .center()
        }

        fn labels(&self) -> Vec<String> {
            self.state.drawn.iter().map(|(l, _)| l.clone()).collect()
        }

        fn button(&mut self, p: Pos2, button: egui::PointerButton, pressed: bool) {
            self.frame(vec![egui::Event::PointerButton {
                pos: p,
                button,
                pressed,
                modifiers: Default::default(),
            }]);
        }

        fn click(&mut self, p: Pos2) {
            self.frame(vec![egui::Event::PointerMoved(p)]);
            self.button(p, egui::PointerButton::Primary, true);
            self.button(p, egui::PointerButton::Primary, false);
            self.frame(Vec::new());
        }

        fn double_click(&mut self, p: Pos2) {
            self.frame(vec![egui::Event::PointerMoved(p)]);
            for _ in 0..2 {
                self.button(p, egui::PointerButton::Primary, true);
                self.button(p, egui::PointerButton::Primary, false);
            }
            self.frame(Vec::new());
        }

        fn drag(&mut self, from: Pos2, to: Pos2) {
            self.frame(vec![egui::Event::PointerMoved(from)]);
            self.button(from, egui::PointerButton::Primary, true);
            for i in 1..=10 {
                let p = from + (to - from) * (i as f32 / 10.0);
                self.frame(vec![egui::Event::PointerMoved(p)]);
            }
            self.button(to, egui::PointerButton::Primary, false);
            self.frame(Vec::new());
        }
    }

    #[test]
    fn clicking_a_folder_folds_it() {
        let mut h = Harness::new(sample());
        assert!(h.labels().contains(&"Prod/Web".to_owned()));
        let prod = h.at("Prod");
        h.click(prod);
        assert!(
            !h.labels().contains(&"Prod/Web".to_owned()),
            "{:?}",
            h.labels()
        );
        h.click(prod);
        assert!(h.labels().contains(&"db".to_owned()));
    }

    #[test]
    fn double_clicking_a_bookmark_connects() {
        let mut h = Harness::new(sample());
        let id = h
            .contents
            .bookmarks
            .iter()
            .find(|b| b.name == "router")
            .unwrap()
            .id
            .clone();
        let p = h.at("router");
        h.double_click(p);
        assert_eq!(h.actions, [SidebarAction::Connect(id)]);
    }

    #[test]
    fn dragging_moves_bookmarks_and_folders() {
        let mut h = Harness::new(sample());
        let (from, to) = (h.at("router"), h.at("Lab"));
        h.drag(from, to);
        let folder_of = |h: &Harness, n: &str| {
            h.contents
                .bookmarks
                .iter()
                .find(|b| b.name == n)
                .unwrap()
                .folder
                .clone()
        };
        assert_eq!(folder_of(&h, "router"), "Lab");
        // A folder onto another folder goes inside it.
        let (from, to) = (h.at("Prod/Web"), h.at("Lab"));
        h.drag(from, to);
        assert_eq!(folder_of(&h, "Web-1"), "Lab/Web");
        // Onto the empty space below the rows: back to the top level.
        let below = h.state.drawn.last().unwrap().1.center() + Vec2::new(0.0, 200.0);
        let from = h.at("router");
        h.drag(from, below);
        assert_eq!(folder_of(&h, "router"), "");
        assert!(
            !h.actions
                .iter()
                .any(|a| matches!(a, SidebarAction::Connect(_)))
        );
    }

    #[test]
    fn typing_in_search_filters() {
        let mut h = Harness::new(sample());
        // The field is under the header.
        h.click(FIELD);
        h.frame(vec![egui::Event::Text("192.0.2".into())]);
        assert_eq!(h.labels(), ["router"]);
        h.frame(vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }]);
        h.frame(Vec::new());
        assert!(h.labels().len() > 5);
    }

    /// The middle of the field (the panel starts at y 10: padding, header, space).
    const FIELD: Pos2 = Pos2::new(100.0, 78.0);

    fn id_of(h: &Harness, name: &str) -> String {
        h.contents
            .bookmarks
            .iter()
            .find(|b| b.name == name)
            .unwrap()
            .id
            .clone()
    }

    fn type_in(h: &mut Harness, text: &str) {
        h.click(FIELD);
        h.frame(vec![egui::Event::Text(text.into())]);
        h.frame(Vec::new());
    }

    #[test]
    fn enter_connects_to_a_typed_address() {
        let mut h = Harness::new(sample());
        type_in(&mut h, "deploy@10.9.9.9:2222");
        assert!(h.labels().is_empty(), "no bookmark matches");
        key(&mut h, egui::Key::Enter);
        assert_eq!(
            h.actions,
            [SidebarAction::QuickConnect("deploy@10.9.9.9:2222".into())]
        );
        assert_eq!(h.state.query(), "deploy@10.9.9.9:2222", "the app clears it");
    }

    #[test]
    fn the_connect_row_connects_on_click() {
        let mut h = Harness::new(sample());
        type_in(&mut h, "me@box.lan");
        // Under the field: the panel's top padding, header, field, space, then the row.
        h.click(Pos2::new(
            150.0,
            10.0 + 12.0 + 28.0 + 10.0 + 36.0 + 10.0 + 18.0,
        ));
        assert_eq!(
            h.actions,
            [SidebarAction::QuickConnect("me@box.lan".into())]
        );
    }

    #[test]
    fn arrow_keys_pick_a_match_and_enter_opens_it() {
        let mut h = Harness::new(sample());
        type_in(&mut h, "web");
        key(&mut h, egui::Key::ArrowDown);
        key(&mut h, egui::Key::ArrowDown);
        key(&mut h, egui::Key::Enter);
        assert_eq!(h.actions, [SidebarAction::Connect(id_of(&h, "web-2"))]);
    }

    #[test]
    fn enter_on_a_search_opens_the_first_match() {
        let mut h = Harness::new(sample());
        type_in(&mut h, "lab");
        key(&mut h, egui::Key::Enter);
        assert_eq!(h.actions, [SidebarAction::Connect(id_of(&h, "lab"))]);
    }

    #[test]
    fn a_bare_name_nothing_matches_is_an_address() {
        let mut h = Harness::new(sample());
        type_in(&mut h, "nas");
        key(&mut h, egui::Key::Enter);
        assert_eq!(h.actions, [SidebarAction::QuickConnect("nas".into())]);
    }
    #[test]
    fn right_click_opens_the_menu() {
        let mut h = Harness::new(sample());
        let p = h.at("db");
        h.frame(vec![egui::Event::PointerMoved(p)]);
        h.button(p, egui::PointerButton::Secondary, true);
        h.button(p, egui::PointerButton::Secondary, false);
        h.frame(Vec::new());
        assert!(egui::Popup::is_any_open(&h.ctx));
        assert_eq!(
            h.state.selected,
            Some(Selected::Bookmark(
                h.contents
                    .bookmarks
                    .iter()
                    .find(|b| b.name == "db")
                    .unwrap()
                    .id
                    .clone()
            ))
        );
    }

    fn key(h: &mut Harness, key: egui::Key) {
        h.frame(vec![egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }]);
        h.frame(Vec::new());
    }

    #[test]
    fn revealing_scrolls_to_the_bookmark() {
        let mut c = sample();
        for i in 0..80 {
            c.add(bm(&format!("a{i:02}"), "Aaa", "h"));
        }
        let mut h = Harness::new(c);
        assert!(!h.labels().contains(&"router".to_owned()));
        let router = h
            .contents
            .bookmarks
            .iter()
            .find(|b| b.name == "router")
            .unwrap()
            .clone();
        h.state.reveal(&router);
        h.frame(Vec::new());
        h.frame(Vec::new());
        assert!(
            h.labels().contains(&"router".to_owned()),
            "{:?}",
            h.labels()
        );
    }

    #[test]
    fn folder_dialogs() {
        let mut h = Harness::new(sample());
        // Select Lab, then the header's "New folder" button makes one inside it.
        let lab = h.at("Lab");
        h.click(lab);
        h.click(Pos2::new(10.0 + 300.0 - 12.0 - 28.0, 25.0));
        assert!(h.state.dialog.is_some());
        h.frame(vec![egui::Event::Text("Switches".into())]);
        key(&mut h, egui::Key::Enter);
        assert!(h.state.dialog.is_none());
        assert!(
            h.contents
                .all_folders()
                .contains(&"Lab/Switches".to_owned())
        );
        assert!(h.labels().contains(&"Lab/Switches".to_owned()));

        // Deleting a folder asks first, and takes its bookmarks.
        h.state.open_dialog(Dialog::DeleteFolder {
            path: "Prod".into(),
            count: 3,
        });
        h.frame(Vec::new());
        key(&mut h, egui::Key::Escape);
        assert!(
            h.contents.bookmarks.iter().any(|b| b.name == "db"),
            "cancelled"
        );
        h.state.open_dialog(Dialog::DeleteFolder {
            path: "Prod".into(),
            count: 3,
        });
        h.frame(Vec::new());
        key(&mut h, egui::Key::Enter);
        assert!(
            !h.contents
                .bookmarks
                .iter()
                .any(|b| b.folder.starts_with("Prod"))
        );
        assert!(!h.labels().contains(&"Prod".to_owned()));
    }

    #[test]
    fn three_hundred_bookmarks_build_quickly() {
        let mut c = Contents::default();
        for i in 0..300 {
            c.add(bm(
                &format!("host-{i}"),
                &format!("Site {}/Rack {}", i % 10, i % 7),
                "10.0.0.1",
            ));
        }
        let start = std::time::Instant::now();
        for _ in 0..100 {
            assert_eq!(
                rows(&c, &HashSet::new(), "")
                    .iter()
                    .filter(|r| matches!(r, Row::Bookmark { .. }))
                    .count(),
                300
            );
            rows(&c, &HashSet::new(), "host-1");
        }
        let per_frame = start.elapsed() / 100;
        eprintln!("300 bookmarks: {per_frame:?} per frame (full tree + a search)");
        // Generous for debug builds; release is far below a millisecond.
        assert!(
            per_frame < std::time::Duration::from_millis(20),
            "{per_frame:?}"
        );
    }
}
