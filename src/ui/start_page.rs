//! The start page: what the terminal area shows while no tab is open. Quick connect, the local
//! shells, the favourite bookmarks and the recent connections, each a click from a session.

use eframe::egui::{self, Align2, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Vec2};
use egui_phosphor::regular as ph;

use super::glass;
use super::icon_set::IconCache;
use super::sidebar::kind_icon;
use super::theme::{Theme, parse_hex};
use crate::config::bookmarks::{Bookmark, BookmarkKind};
use crate::config::recent::{self, RecentEntry};
use crate::transport::shells::ShellProfile;
use crate::update::Release;
use crate::workspace;

/// What the page needs from the app each frame.
pub struct StartInputs<'a> {
    /// The local shells, `None` while the scan runs.
    pub shells: Option<&'a [ShellProfile]>,
    pub favourites: Vec<&'a Bookmark>,
    pub recent: &'a [RecentEntry],
    /// Why the last quick connect failed, with what was typed then.
    pub error: Option<&'a (String, String)>,
    pub icons: &'a IconCache,
    /// A newer release to tell about (T11.6).
    pub update: Option<&'a Release>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartAction {
    /// Connect to what was typed (`[ssh://|telnet://][user@]host[:port]`).
    QuickConnect(String),
    /// Open the local shell with this id (`ShellProfile::id`).
    Shell(String),
    /// Open the bookmark (by id).
    Bookmark(String),
    /// Open the recent entry (an index into `recent`).
    Recent(usize),
    /// Open this page in the browser (the release notes of an update).
    OpenUrl(String),
}

/// The page's own state: the quick connect field.
#[derive(Default)]
pub struct StartPage {
    pub query: String,
    focus: bool,
}

impl StartPage {
    /// Puts the keyboard in the quick connect field on the next frame.
    pub fn focus_query(&mut self) {
        self.focus = true;
    }
}

const COLUMN_W: f32 = 560.0;
const ROW_H: f32 = 40.0;
const FIELD_H: f32 = 40.0;

/// Draws the page inside `rect` (the terminal area) and returns the clicks.
pub fn show(
    ui: &mut egui::Ui,
    rect: Rect,
    theme: &Theme,
    state: &mut StartPage,
    inputs: StartInputs<'_>,
) -> Vec<StartAction> {
    let mut actions = Vec::new();
    let width = (rect.width() - 48.0).clamp(240.0, COLUMN_W);
    let column = Rect::from_center_size(
        Pos2::new(rect.center().x, rect.top()),
        Vec2::new(width, 0.0),
    );
    let column = Rect::from_min_max(
        Pos2::new(column.left(), rect.top() + 24.0),
        Pos2::new(column.right(), rect.bottom() - 24.0),
    );
    let id = ui.scope_id().with("start-page");
    ui.scope_builder(egui::UiBuilder::new().max_rect(column), |ui| {
        egui::ScrollArea::vertical()
            .id_salt(id)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                ui.add_space((rect.height() * 0.12 - 24.0).max(0.0));
                title(ui, theme);
                ui.add_space(12.0);
                quick_connect(ui, id, theme, state, inputs.error, &mut actions);
                if let Some(release) = inputs.update {
                    ui.add_space(12.0);
                    update_row(ui, theme, release, &mut actions);
                }
                ui.add_space(20.0);

                glass::section_label(ui, "New local shell", theme);
                match inputs.shells {
                    Some(list) if !list.is_empty() => {
                        ui.horizontal_wrapped(|ui| {
                            for shell in list {
                                let icon = workspace::shell_icon(shell.kind);
                                if glass::button(ui, Some(icon), &shell.name, theme).clicked() {
                                    actions.push(StartAction::Shell(shell.id.clone()));
                                }
                            }
                        });
                    }
                    Some(_) => {
                        empty(ui, "No shell was found on this computer.", theme);
                    }
                    None => empty(ui, "Looking for shells…", theme),
                }
                ui.add_space(16.0);

                glass::section_label(ui, "Favourites", theme);
                if inputs.favourites.is_empty() {
                    empty(
                        ui,
                        "Right-click a bookmark in the sidebar and choose Add to favourites.",
                        theme,
                    );
                }
                ui.spacing_mut().item_spacing.y = 2.0;
                for b in &inputs.favourites {
                    let color = b
                        .icon_color
                        .as_deref()
                        .and_then(parse_hex)
                        .map_or(theme.accent_fg(), |c| theme.readable_icon(c.color()));
                    let drawn = inputs
                        .icons
                        .resolve(ui.ctx(), b.icon.as_deref(), kind_icon(b));
                    let resp = row(ui, id.with(&b.id), theme, |p, at| {
                        drawn.paint(p, at, 16.0, color);
                    });
                    row_text(ui, &resp, theme, &b.name, &address(b), "");
                    if resp.clicked() {
                        actions.push(StartAction::Bookmark(b.id.clone()));
                    }
                }
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.add_space(16.0);

                glass::section_label(ui, "Recent", theme);
                if inputs.recent.is_empty() {
                    empty(ui, "Connections you open show up here.", theme);
                }
                let now = recent::now();
                ui.spacing_mut().item_spacing.y = 2.0;
                for (i, e) in inputs.recent.iter().enumerate() {
                    let icon = match e.kind {
                        BookmarkKind::Ssh => workspace::SSH_ICON,
                        BookmarkKind::Telnet => workspace::TELNET_ICON,
                        BookmarkKind::Local => e
                            .shell
                            .as_deref()
                            .and_then(crate::transport::shells::kind_of_setting)
                            .map_or(ph::TERMINAL_WINDOW, workspace::shell_icon),
                    };
                    let resp = row(ui, id.with(("recent", i)), theme, |p, at| {
                        p.text(
                            at,
                            Align2::CENTER_CENTER,
                            icon,
                            theme.icon_font(16.0),
                            theme.text_dim.color(),
                        );
                    });
                    let when = recent::relative(now, e.opened);
                    row_text(ui, &resp, theme, &e.name, &e.address(), &when);
                    if resp.clicked() {
                        actions.push(StartAction::Recent(i));
                    }
                }
                ui.add_space(24.0);
            });
    });
    actions
}

fn title(ui: &mut egui::Ui, theme: &Theme) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), Sense::hover());
    let p = ui.painter();
    p.text(
        Pos2::new(rect.left(), rect.center().y),
        Align2::LEFT_CENTER,
        ph::TERMINAL_WINDOW,
        theme.icon_font(26.0),
        theme.accent_fg(),
    );
    p.text(
        Pos2::new(rect.left() + 38.0, rect.center().y),
        Align2::LEFT_CENTER,
        "Where to?",
        egui::FontId::proportional(theme.size.title + 6.0),
        theme.text.color(),
    );
}

/// "climinal 1.2.0 is available" with a button to the release page.
fn update_row(ui: &mut egui::Ui, theme: &Theme, release: &Release, actions: &mut Vec<StartAction>) {
    let accent = theme.accent_fg();
    egui::Frame::new()
        .fill(accent.gamma_multiply(0.12))
        .stroke(egui::Stroke::new(1.0, accent.gamma_multiply(0.35)))
        .corner_radius(theme.widget_radius())
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(egui_phosphor::regular::ARROW_CIRCLE_UP)
                        .size(theme.size.icon)
                        .color(accent),
                );
                ui.label(
                    egui::RichText::new(format!("climinal {} is available", release.version))
                        .font(theme.body_font())
                        .color(theme.text.color()),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if glass::button(ui, None, "See what's new", theme).clicked() {
                        actions.push(StartAction::OpenUrl(release.url.clone()));
                    }
                });
            });
        });
}

fn empty(ui: &mut egui::Ui, text: &str, theme: &Theme) {
    ui.add(
        egui::Label::new(
            egui::RichText::new(text)
                .font(theme.caption_font())
                .color(theme.text_dim.color()),
        )
        .wrap(),
    );
}

/// The quick connect field with its Connect button; Enter connects too.
fn quick_connect(
    ui: &mut egui::Ui,
    id: egui::Id,
    theme: &Theme,
    state: &mut StartPage,
    error: Option<&(String, String)>,
    actions: &mut Vec<StartAction>,
) {
    let field_id = id.with("field");
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), FIELD_H), Sense::hover());
    let button_w = 110.0;
    let field = Rect::from_min_max(
        rect.min,
        Pos2::new(rect.right() - button_w - 8.0, rect.bottom()),
    );
    let focused = ui.ctx().memory(|m| m.has_focus(field_id));
    let p = ui.painter();
    p.rect_filled(field, theme.widget_radius(), theme.widget_fill.color());
    p.rect_stroke(
        field,
        theme.widget_radius(),
        Stroke::new(
            1.0,
            if focused {
                theme.accent.color()
            } else {
                theme.widget_rim.color()
            },
        ),
        StrokeKind::Inside,
    );
    p.text(
        Pos2::new(field.left() + 18.0, field.center().y),
        Align2::CENTER_CENTER,
        ph::PLUGS_CONNECTED,
        theme.icon_font(theme.size.icon),
        theme.text_dim.color(),
    );
    let text = Rect::from_min_max(
        Pos2::new(field.left() + 34.0, field.top()),
        Pos2::new(field.right() - 10.0, field.bottom()),
    );
    let edit = ui.put(
        text,
        egui::TextEdit::singleline(&mut state.query)
            .id(field_id)
            .frame(egui::Frame::NONE)
            .font(theme.body_font())
            .hint_text("user@host[:port], or telnet://host")
            .desired_width(text.width())
            .align(Align2::LEFT_CENTER),
    );
    if std::mem::take(&mut state.focus) {
        edit.request_focus();
    }
    let entered = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    let button = Rect::from_min_max(Pos2::new(field.right() + 8.0, rect.top()), rect.max);
    let connect = ui
        .scope_builder(egui::UiBuilder::new().max_rect(button), |ui| {
            ui.add_enabled_ui(!state.query.trim().is_empty(), |ui| {
                glass::button(ui, Some(ph::ARROW_RIGHT), "Connect", theme)
            })
            .inner
        })
        .inner;
    if (entered || connect.clicked()) && !state.query.trim().is_empty() {
        actions.push(StartAction::QuickConnect(state.query.trim().to_owned()));
    }
    if let Some((_, why)) = error.filter(|(typed, _)| typed == state.query.trim()) {
        ui.add(
            egui::Label::new(
                egui::RichText::new(why)
                    .font(theme.caption_font())
                    .color(theme.danger.color()),
            )
            .wrap(),
        );
    }
}

/// A clickable row with an icon slot at the left; `icon` paints into it.
fn row(
    ui: &mut egui::Ui,
    id: egui::Id,
    theme: &Theme,
    icon: impl FnOnce(&egui::Painter, Pos2),
) -> Response {
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_H), Sense::click());
    let _ = id;
    if ui.is_rect_visible(rect) {
        let hover = crate::ui::motion::animate(ui.ctx(), resp.id, resp.hovered(), 0.12);
        let p = ui.painter();
        if hover > 0.0 {
            p.rect_filled(
                rect,
                theme.widget_radius(),
                theme.widget_hover.color().gamma_multiply(hover),
            );
        }
        if resp.has_focus() {
            p.rect_stroke(
                rect,
                theme.widget_radius(),
                Stroke::new(1.0, theme.accent_fg()),
                StrokeKind::Inside,
            );
        }
        icon(p, Pos2::new(rect.left() + 20.0, rect.center().y));
    }
    resp
}

/// The row's name, address and (right-aligned) note.
fn row_text(ui: &egui::Ui, resp: &Response, theme: &Theme, name: &str, address: &str, note: &str) {
    let rect = resp.rect;
    if !ui.is_rect_visible(rect) {
        return;
    }
    let p = ui.painter();
    let right = if note.is_empty() {
        rect.right() - 12.0
    } else {
        let g = p.layout_no_wrap(
            note.to_owned(),
            theme.caption_font(),
            theme.text_faint.color(),
        );
        let at = Pos2::new(
            rect.right() - 12.0 - g.size().x,
            rect.center().y - g.size().y / 2.0,
        );
        p.galley(at, g, theme.text_faint.color());
        at.x - 12.0
    };
    let x = rect.left() + 40.0;
    let name_g = p.layout_no_wrap(name.to_owned(), theme.body_font(), theme.text.color());
    let name_w = name_g.size().x.min((right - x) * 0.6);
    p.with_clip_rect(Rect::from_min_max(
        Pos2::new(x, rect.top()),
        Pos2::new(x + name_w, rect.bottom()),
    ))
    .galley(
        Pos2::new(x, rect.center().y - name_g.size().y / 2.0),
        name_g,
        theme.text.color(),
    );
    if !address.is_empty() && address != name {
        let addr_g = p.layout_no_wrap(
            address.to_owned(),
            theme.caption_font(),
            theme.text_dim.color(),
        );
        let ax = x + name_w + 10.0;
        p.with_clip_rect(Rect::from_min_max(
            Pos2::new(ax, rect.top()),
            Pos2::new(right, rect.bottom()),
        ))
        .galley(
            Pos2::new(ax, rect.center().y - addr_g.size().y / 2.0),
            addr_g,
            theme.text_dim.color(),
        );
    }
}

/// `user@host[:port]` for the row, or the shell for local bookmarks.
fn address(b: &Bookmark) -> String {
    RecentEntry::from_bookmark(b).address()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::local::ShellCommand;
    use crate::transport::shells::ShellKind;

    /// Runs one frame and returns the actions and every text painted (with where).
    fn frame(
        ctx: &egui::Context,
        state: &mut StartPage,
        inputs: StartInputs<'_>,
        events: Vec<egui::Event>,
    ) -> (Vec<StartAction>, Vec<(String, Rect)>) {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 700.0))),
            events,
            ..Default::default()
        };
        let theme = Theme::default();
        let mut actions = Vec::new();
        let mut inputs = Some(inputs);
        let mut out = ctx.run_ui(input, |ui| {
            let rect = Rect::from_min_size(Pos2::new(300.0, 40.0), egui::vec2(690.0, 650.0));
            if let Some(inputs) = inputs.take() {
                actions = show(ui, rect, &theme, state, inputs);
            }
        });
        out.textures_delta.clear();
        let mut texts = Vec::new();
        fn walk(shape: &egui::Shape, texts: &mut Vec<(String, Rect)>) {
            match shape {
                egui::Shape::Text(t) => {
                    texts.push((t.galley.text().to_owned(), t.visual_bounding_rect()))
                }
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, texts)),
                _ => {}
            }
        }
        for s in &out.shapes {
            walk(&s.shape, &mut texts);
        }
        (actions, texts)
    }

    fn click(at: Pos2) -> Vec<egui::Event> {
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        vec![egui::Event::PointerMoved(at), button(true), button(false)]
    }

    fn find(texts: &[(String, Rect)], text: &str) -> Pos2 {
        texts
            .iter()
            .find(|(t, _)| t == text)
            .unwrap_or_else(|| {
                panic!(
                    "no {text:?} in {:?}",
                    texts.iter().map(|t| &t.0).collect::<Vec<_>>()
                )
            })
            .1
            .center()
    }

    struct Fixture {
        shells: Vec<ShellProfile>,
        bookmarks: Vec<Bookmark>,
        recent: Vec<RecentEntry>,
        icons: IconCache,
        error: Option<(String, String)>,
        update: Option<Release>,
    }

    impl Fixture {
        fn new() -> Self {
            let mut fav = Bookmark::new(BookmarkKind::Ssh, "web-1");
            fav.id = "fav-1".into();
            fav.host = "10.0.0.5".into();
            fav.user = "deploy".into();
            fav.favourite = true;
            Self {
                shells: vec![ShellProfile {
                    id: "cmd".into(),
                    name: "Command Prompt".into(),
                    title: "cmd".into(),
                    kind: ShellKind::Cmd,
                    cmd: ShellCommand::new("cmd.exe"),
                }],
                bookmarks: vec![fav],
                recent: vec![RecentEntry::ssh("root", "build.lan", 2222)],
                icons: IconCache::new(None),
                error: None,
                update: None,
            }
        }

        fn inputs(&self) -> StartInputs<'_> {
            StartInputs {
                shells: Some(&self.shells),
                favourites: self.bookmarks.iter().filter(|b| b.favourite).collect(),
                recent: &self.recent,
                error: self.error.as_ref(),
                icons: &self.icons,
                update: self.update.as_ref(),
            }
        }
    }

    #[test]
    fn every_entry_opens_with_one_click() {
        let ctx = egui::Context::default();
        let f = Fixture::new();
        let mut state = StartPage::default();
        frame(&ctx, &mut state, f.inputs(), Vec::new());
        let (_, texts) = frame(&ctx, &mut state, f.inputs(), Vec::new());
        for section in ["NEW LOCAL SHELL", "FAVOURITES", "RECENT"] {
            find(&texts, section);
        }

        let at = find(&texts, &format!("{}  Command Prompt", ph::TERMINAL));
        let (actions, _) = frame(&ctx, &mut state, f.inputs(), click(at));
        assert_eq!(actions, vec![StartAction::Shell("cmd".into())]);

        let at = find(&texts, "web-1");
        let (actions, _) = frame(&ctx, &mut state, f.inputs(), click(at));
        assert_eq!(actions, vec![StartAction::Bookmark("fav-1".into())]);

        let at = find(&texts, "root@build.lan:2222");
        let (actions, _) = frame(&ctx, &mut state, f.inputs(), click(at));
        assert_eq!(actions, vec![StartAction::Recent(0)]);
        assert!(
            texts.iter().any(|(t, _)| t == "just now"),
            "a recent row says when"
        );
    }

    #[test]
    fn a_newer_release_shows_a_row_that_opens_its_page_and_none_shows_nothing() {
        let ctx = egui::Context::default();
        crate::ui::motion::set_off(&ctx, true);
        let mut f = Fixture::new();
        let mut state = StartPage::default();
        let (_, texts) = frame(&ctx, &mut state, f.inputs(), Vec::new());
        assert!(
            !texts.iter().any(|(t, _)| t.contains("is available")),
            "nothing to tell: {texts:?}"
        );
        f.update = Some(Release {
            version: "1.2.0".into(),
            url: "https://example.com/releases/tag/v1.2.0".into(),
        });
        let (_, texts) = frame(&ctx, &mut state, f.inputs(), Vec::new());
        let at = find(&texts, "See what's new");
        assert!(
            texts
                .iter()
                .any(|(t, _)| t == "climinal 1.2.0 is available"),
            "{texts:?}"
        );
        let (actions, _) = frame(&ctx, &mut state, f.inputs(), click(at));
        assert_eq!(
            actions,
            vec![StartAction::OpenUrl(
                "https://example.com/releases/tag/v1.2.0".into()
            )]
        );
    }

    #[test]
    fn quick_connect_takes_enter_and_shows_the_error_for_what_was_typed() {
        let ctx = egui::Context::default();
        let mut f = Fixture::new();
        let mut state = StartPage::default();
        state.focus_query();
        frame(&ctx, &mut state, f.inputs(), Vec::new());
        let typed = vec![egui::Event::Text("admin@sw1".into())];
        let (actions, _) = frame(&ctx, &mut state, f.inputs(), typed);
        assert!(actions.is_empty());
        assert_eq!(state.query, "admin@sw1");
        let enter = vec![egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }];
        let (actions, _) = frame(&ctx, &mut state, f.inputs(), enter);
        assert_eq!(actions, vec![StartAction::QuickConnect("admin@sw1".into())]);

        f.error = Some(("admin@sw1".into(), "No such host.".into()));
        let (_, texts) = frame(&ctx, &mut state, f.inputs(), Vec::new());
        find(&texts, "No such host.");
        f.error = Some(("other".into(), "Stale.".into()));
        let (_, texts) = frame(&ctx, &mut state, f.inputs(), Vec::new());
        assert!(!texts.iter().any(|(t, _)| t == "Stale."));
    }
}
