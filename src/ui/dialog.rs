//! One frame for every modal dialog, and the controls dialogs share (T10.2).
//!
//! A [`Dialog`] dims the window behind it (`scrim`), floats a card (`dialog_fill`, rim, a deep
//! shadow and a light top edge) with a header (optional icon, title, subtitle, a close ✕), a
//! padded body and a footer band (`inset_fill`) whose last button is the primary action.
//! Esc and ✕ close it; Enter is the primary action unless a button has the keyboard.
//!
//! egui can't blur what it drew itself, so the card is opaque rather than frosted: the window's
//! own glass shows the desktop, not the app behind a dialog.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, Id, Key, Margin, Modifiers, Pos2, Rect, Response,
    RichText, Role, Sense, Stroke, StrokeKind, Ui, Vec2, WidgetInfo,
};

use super::theme::Theme;

/// Horizontal padding of the header, body and footer.
pub const PAD: f32 = 24.0;
/// The height of fields, drop-downs and buttons inside dialogs.
pub const CONTROL_HEIGHT: f32 = 34.0;
const ANIM_SECS: f32 = 0.12;
/// Windows 11 rounds a window's corners by this much; a dialog window's card follows it.
const WINDOW_RADIUS: f32 = 8.0;

/// What a glass main window tells dialogs ([set_window_glass]): they open as windows of
/// their own with this backdrop, so the app behind them is blurred.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowGlass {
    pub backdrop: super::backdrop::Backdrop,
    pub dark: bool,
}

fn window_glass_id() -> Id {
    Id::unique("climinal-dialog-window-glass")
}

/// Called by the app each frame: Some while the main window is glass (dialogs become glass
/// windows), None for a solid window (dialogs are cards inside it).
pub fn set_window_glass(ctx: &egui::Context, glass: Option<WindowGlass>) {
    ctx.data_mut(|d| match glass {
        Some(g) => {
            d.insert_temp(window_glass_id(), g);
        }
        None => d.remove::<WindowGlass>(window_glass_id()),
    });
}

/// Which part of the dialog the content closure is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Body,
    /// The footer band, laid out left to right: put secondary actions (Test connection, a busy
    /// note) first, then [`actions`] for Cancel and the primary button on the right.
    Footer,
}

/// What the user did to the frame itself this frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Shown {
    /// ✕, or Esc while this is the top dialog and no drop-down is open.
    pub close: bool,
    /// Enter, while this is the top dialog, no drop-down is open, and the keyboard is in a text
    /// field, a switch or segment, or nowhere: the primary action. (A focused button takes
    /// Enter as its own click.)
    pub enter: bool,
    /// The header icon was clicked (only with [`Dialog::icon_button`]).
    pub icon: bool,
}

type IconPainter<'a> = Box<dyn Fn(&egui::Painter, Rect) + 'a>;

pub struct Dialog<'a> {
    id: Id,
    title: String,
    subtitle: Option<String>,
    icon: Option<(IconPainter<'a>, Option<&'a str>)>,
    width: f32,
    danger: bool,
    covered: bool,
    enter: bool,
    theme: &'a Theme,
}

impl<'a> Dialog<'a> {
    pub fn new(
        id_salt: impl std::hash::Hash + std::fmt::Debug,
        title: impl Into<String>,
        theme: &'a Theme,
    ) -> Self {
        Self {
            id: Id::unique(("climinal-dialog", id_salt)),
            title: title.into(),
            subtitle: None,
            icon: None,
            width: 440.0,
            danger: false,
            covered: false,
            enter: true,
            theme,
        }
    }

    pub fn subtitle(mut self, text: impl Into<String>) -> Self {
        let text = text.into();
        self.subtitle = (!text.is_empty()).then_some(text);
        self
    }

    /// The card's width, without its padding.
    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    /// An icon in the header, painted into a 20 pt square.
    pub fn icon(mut self, paint: impl Fn(&egui::Painter, Rect) + 'a) -> Self {
        self.icon = Some((Box::new(paint), None));
        self
    }

    /// A header icon that is also a button ([`Shown::icon`]), with a tooltip.
    pub fn icon_button(mut self, paint: impl Fn(&egui::Painter, Rect) + 'a, tip: &'a str) -> Self {
        self.icon = Some((Box::new(paint), Some(tip)));
        self
    }

    /// The title in the danger colour: the dialog confirms something that can't be undone.
    pub fn danger(mut self, danger: bool) -> Self {
        self.danger = danger;
        self
    }

    /// Another dialog is on top of this one (it opened this frame, so egui doesn't know yet):
    /// Enter and Esc are that dialog's.
    pub fn covered(mut self, covered: bool) -> Self {
        self.covered = covered;
        self
    }

    /// Whether Enter is the primary action (not in a dialog whose main field is multi-line).
    pub fn enter_submits(mut self, enter: bool) -> Self {
        self.enter = enter;
        self
    }

    /// Draws the dialog. `content` is called for the body, then for the footer.
    ///
    /// Over a glass window it is a window of its own, so Windows blurs the app behind it
    /// ([`set_window_glass`]); otherwise (solid themes, tests) a card inside the window.
    pub fn show(self, ctx: &egui::Context, content: impl FnMut(&mut Ui, Part)) -> Shown {
        let glass = ctx.data(|d| d.get_temp::<WindowGlass>(window_glass_id()));
        match glass {
            Some(glass) if !ctx.embed_viewports() => self.show_window(ctx, glass, content),
            _ => self.show_modal(ctx, content),
        }
    }

    fn show_modal(self, ctx: &egui::Context, mut content: impl FnMut(&mut Ui, Part)) -> Shown {
        let theme = self.theme;
        let mut shown = Shown::default();
        // Opaque: egui can't blur what is behind, and a dialog often sits on another one.
        let card = egui::Frame::new()
            .fill(theme.dialog_fill.color().to_opaque())
            .stroke(Stroke::new(1.0, theme.panel_rim.color()))
            .corner_radius(theme.dialog_radius())
            .shadow(theme.dialog_shadow());
        // A dialog that opens this frame isn't egui's top modal until the next one; it is if
        // no other was open.
        let alone = ctx.memory(|m| m.top_modal_layer()).is_none();
        if alone {
            // The keyboard leaves what is behind (a terminal would keep Enter); a field in the
            // dialog can still ask for it below.
            ctx.memory_mut(|m| m.stop_text_input());
        }
        let max_body = (ctx.content_rect().height() - 180.0).max(160.0);
        let radius = f32::from(theme.radius_dialog);
        let modal = egui::Modal::new(self.id)
            .backdrop_color(theme.scrim.color())
            .frame(card)
            .show(ctx, |ui| {
                self.card(ui, &mut shown, &mut content, max_body, radius, true);
            });
        let top = (modal.is_top_modal || alone) && !modal.any_popup_open && !self.covered;
        self.keys(ctx, top, &mut shown);
        shown
    }

    /// The dialog as a borderless window owned by the main one, with the window's glass.
    fn show_window(
        self,
        ctx: &egui::Context,
        glass: WindowGlass,
        mut content: impl FnMut(&mut Ui, Part),
    ) -> Shown {
        let theme = self.theme;
        let mut shown = Shown::default();
        let pass = ctx.cumulative_pass_nr();
        let seen = self.id.with("window-pass");
        let size_key = self.id.with("window-size");
        let adopted_key = self.id.with("window-adopted");
        // Not drawn last pass: it opens now, so forget the last time's size and window.
        let fresh = ctx
            .data(|d| d.get_temp::<u64>(seen))
            .is_none_or(|p| p + 1 < pass);
        ctx.data_mut(|d| {
            d.insert_temp(seen, pass);
            if fresh {
                d.remove_temp::<Vec2>(size_key);
                d.remove_temp::<bool>(adopted_key);
                d.remove_temp::<f32>(self.id.with("tallest-body"));
            }
        });
        let viewport = egui::ViewportId::from_hash_of(self.id);

        // The app behind: dimmed once (however many dialogs are open), its keyboard let go, and
        // a click on it brings the dialog back to the front.
        let scrim_pass = window_glass_id().with("scrim-pass");
        if ctx.data(|d| d.get_temp::<u64>(scrim_pass)) != Some(pass) {
            ctx.data_mut(|d| d.insert_temp(scrim_pass, pass));
            if fresh {
                ctx.memory_mut(|m| m.stop_text_input());
            }
            let behind = egui::Modal::new(self.id.with("behind"))
                .backdrop_color(theme.scrim.color())
                .frame(egui::Frame::NONE)
                .show(ctx, |_| {});
            if behind.backdrop_response.clicked() {
                ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::Focus);
            }
            if !self.covered && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                shown.close = true;
            }
        }

        let main = ctx.input(|i| i.viewport().inner_rect);
        let max_body = main.map_or(520.0, |r| (r.height() - 180.0).max(160.0));
        let size = ctx.data(|d| d.get_temp::<Vec2>(size_key));
        let estimate = size.unwrap_or(Vec2::new(self.width + 2.0 * PAD, 240.0));
        let center = main.map_or(Pos2::new(640.0, 400.0), |r| r.center());
        let title = format!("{} · climinal", self.title);
        let builder = egui::ViewportBuilder::default()
            .with_title(title.clone())
            .with_decorations(false)
            .with_transparent(true)
            .with_taskbar(false)
            .with_resizable(false)
            .with_active(true)
            .with_inner_size(estimate)
            .with_position((center - estimate / 2.0).round())
            // Shown once it has been measured, so it never flashes at the wrong size.
            .with_visible(size.is_some());
        let measured = ctx.show_viewport_immediate(viewport, builder, |ui, _class| {
            let ctx = ui.ctx().clone();
            if ctx.input(|i| i.viewport().close_requested()) {
                // Alt+F4 is Cancel; the app closes the window when it stops drawing it.
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                shown.close = true;
            }
            let full = ui.max_rect();
            // Over the blurred app: a tint, so text reads whatever is behind.
            ui.painter()
                .rect_filled(full, 0.0, theme.dialog_glass.color());
            let card = ui.scope_builder(egui::UiBuilder::new().max_rect(full), |ui| {
                self.card(
                    ui,
                    &mut shown,
                    &mut content,
                    max_body,
                    WINDOW_RADIUS,
                    size.is_some(),
                );
            });
            let top = !egui::Popup::is_any_open(&ctx) && !self.covered;
            self.keys(&ctx, top, &mut shown);
            card.response.rect.size()
        });
        let measured = measured.round();
        if size != Some(measured) && measured.x > 0.0 && measured.y > 0.0 {
            ctx.data_mut(|d| d.insert_temp(size_key, measured));
            if size.is_none() {
                ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::Focus);
            }
            ctx.request_repaint();
        }
        if !ctx.data(|d| d.get_temp::<bool>(adopted_key).unwrap_or(false))
            && super::backdrop::adopt_dialog(&title, glass.backdrop, glass.dark)
        {
            ctx.data_mut(|d| d.insert_temp(adopted_key, true));
        }
        if shown.close || shown.enter {
            ctx.data_mut(|d| d.remove_temp::<f32>(self.id.with("tallest-body")));
        }
        shown
    }

    /// Esc and Enter, when this dialog has the keyboard (`top`).
    fn keys(&self, ctx: &egui::Context, top: bool, shown: &mut Shown) {
        if top {
            shown.close |= ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        }
        if top && self.enter {
            let keyboard_free = ctx.memory(|m| m.focused()).is_none_or(|id| {
                egui::TextEdit::load_state(ctx, id).is_some()
                    || ctx.data(|d| d.get_temp::<EnterSaves>(id).is_some())
            });
            shown.enter = keyboard_free
                && ctx.input_mut(|i| {
                    i.consume_key(Modifiers::NONE, Key::Enter)
                        || i.consume_key(Modifiers::CTRL, Key::Enter)
                });
        }
        if shown.close || shown.enter {
            ctx.data_mut(|d| d.remove_temp::<f32>(self.id.with("tallest-body")));
        }
    }

    /// The card's content: header, scrolling body, footer band, and the light on its top edge.
    fn card(
        &self,
        ui: &mut Ui,
        shown: &mut Shown,
        content: &mut impl FnMut(&mut Ui, Part),
        max_body: f32,
        radius: f32,
        visible: bool,
    ) {
        let theme = self.theme;
        // The card fades in over its first frames (a window dialog once it is shown).
        if visible {
            let t =
                crate::ui::motion::appear(ui.ctx(), self.id.with("open"), crate::ui::motion::SECS);
            ui.multiply_opacity(t);
        }
        // The body never shrinks while the dialog is open, so the footer doesn't jump when a
        // choice hides fields.
        let tallest = self.id.with("tallest-body");
        ui.set_width(self.width + 2.0 * PAD);
        // Light falling on the glass from above: a sheen fading out down the header.
        let card_top = ui.max_rect();
        sheen(
            ui.painter(),
            Rect::from_min_size(card_top.min, Vec2::new(card_top.width(), 120.0)),
            theme.panel_highlight.color().gamma_multiply(0.3),
        );
        controls_style(ui);
        ui.spacing_mut().item_spacing.y = 0.0;
        // Placeholders in the dialog's own dim colour.
        ui.visuals_mut().weak_text_color = Some(theme.dialog_text_dim.color());
        let top = ui.max_rect().top();
        self.header(ui, shown);
        let min_body = ui.data(|d| d.get_temp::<f32>(tallest)).unwrap_or(0.0);
        let body = egui::Frame::new()
            .inner_margin(Margin {
                left: PAD as i8,
                right: PAD as i8,
                top: 2,
                bottom: 16,
            })
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt(self.id.with("body"))
                    .max_height(max_body)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.set_min_height(min_body.min(max_body));
                        ui.spacing_mut().item_spacing.y = 8.0;
                        content(ui, Part::Body);
                    });
            });
        let height = body.response.rect.height() - 18.0;
        if height > min_body {
            ui.data_mut(|d| d.insert_temp(tallest, height));
        }
        let r = (radius - 1.0).max(0.0) as u8;
        let footer = egui::Frame::new()
            .fill(theme.inset_fill.color())
            .corner_radius(CornerRadius {
                nw: 0,
                ne: 0,
                sw: r,
                se: r,
            })
            .inner_margin(Margin::symmetric(PAD as i8, 14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    content(ui, Part::Footer);
                });
            });
        let line = footer.response.rect.top();
        ui.painter().hline(
            footer.response.rect.x_range(),
            line,
            Stroke::new(1.0, theme.panel_rim.color()),
        );
        // The light catching the card's top edge.
        let card_rect = Rect::from_x_y_ranges(ui.max_rect().x_range(), top..=line);
        ui.painter().hline(
            (card_rect.left() + radius)..=(card_rect.right() - radius),
            top + 0.5,
            Stroke::new(1.0, theme.panel_highlight.color()),
        );
    }

    fn header(&self, ui: &mut Ui, shown: &mut Shown) {
        let theme = self.theme;
        egui::Frame::new()
            .inner_margin(Margin {
                left: PAD as i8,
                right: 16,
                top: 18,
                bottom: 14,
            })
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 14.0;
                    if let Some((paint, tip)) = &self.icon {
                        let sense = if tip.is_some() {
                            Sense::click()
                        } else {
                            Sense::hover()
                        };
                        let (rect, resp) = ui.allocate_exact_size(Vec2::splat(40.0), sense);
                        let hover = tip.is_some() && resp.hovered();
                        let fill = if hover {
                            theme.widget_active
                        } else {
                            theme.widget_hover
                        };
                        let p = ui.painter();
                        p.rect_filled(rect, CornerRadius::same(11), fill.color());
                        top_light(p, rect, 11.0, theme.panel_highlight.color());
                        focus_ring(ui, &resp, rect, 11.0, theme);
                        paint(p, Rect::from_center_size(rect.center(), Vec2::splat(20.0)));
                        if let Some(tip) = tip {
                            shown.icon = resp.on_hover_text(*tip).clicked();
                        }
                    }
                    let close_w = 32.0 + 14.0;
                    let text_w = (ui.available_width() - close_w).max(80.0);
                    ui.allocate_ui(Vec2::new(text_w, 40.0), |ui| {
                        ui.set_width(text_w);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            let color = if self.danger {
                                theme.danger
                            } else {
                                theme.text
                            };
                            let title = RichText::new(&self.title)
                                .font(theme.title_font())
                                .color(color.color());
                            ui.add(egui::Label::new(title).truncate());
                            if let Some(sub) = &self.subtitle {
                                let sub = RichText::new(sub)
                                    .font(theme.body_font())
                                    .color(theme.dialog_text_dim.color());
                                ui.add(egui::Label::new(sub).truncate());
                            }
                        });
                    });
                    if close_button(ui, theme).clicked() {
                        shown.close = true;
                    }
                });
            });
    }
}

/// `color` at the top of `rect`, fading to nothing at its bottom.
pub fn sheen(painter: &egui::Painter, rect: Rect, color: Color32) {
    let mut mesh = egui::Mesh::default();
    let clear = Color32::TRANSPARENT;
    mesh.colored_vertex(rect.left_top(), color);
    mesh.colored_vertex(rect.right_top(), color);
    mesh.colored_vertex(rect.left_bottom(), clear);
    mesh.colored_vertex(rect.right_bottom(), clear);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    painter.add(mesh);
}

/// A Phosphor glyph as a dialog's header icon ([`Dialog::icon`]).
pub fn glyph(
    glyph: &'static str,
    color: Color32,
    theme: &Theme,
) -> impl Fn(&egui::Painter, Rect) + 'static {
    let font = theme.icon_font(theme.size.icon_large);
    move |p, rect| {
        p.text(
            rect.center(),
            Align2::CENTER_CENTER,
            glyph,
            font.clone(),
            color,
        );
    }
}

/// The ✕ in a dialog's header.
fn close_button(ui: &mut Ui, theme: &Theme) -> Response {
    // Not a Tab stop: Esc does the same.
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(32.0), Sense::CLICK);
    let hover = crate::ui::motion::animate(ui.ctx(), resp.id, resp.hovered(), ANIM_SECS);
    let p = ui.painter();
    p.rect_filled(
        rect,
        theme.widget_radius(),
        Color32::TRANSPARENT.lerp_to_gamma(theme.widget_hover.color(), hover),
    );
    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        egui_phosphor::regular::X,
        theme.icon_font(theme.size.icon_medium),
        theme
            .dialog_text_dim
            .color()
            .lerp_to_gamma(theme.text.color(), hover),
    );
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Close"));
    resp.on_hover_text("Close (Esc)")
}

/// Sizes egui's own fields, drop-downs and buttons for dialogs: one height for all of them.
pub fn controls_style(ui: &mut Ui) {
    let s = ui.spacing_mut();
    s.button_padding = Vec2::new(10.0, 7.0);
    s.interact_size.y = CONTROL_HEIGHT;
    s.item_spacing = Vec2::new(8.0, 8.0);
}

/// Marks a widget whose keyboard focus leaves Enter to the dialog (a switch, a segment).
#[derive(Clone, Copy)]
struct EnterSaves;

fn leaves_enter(ui: &Ui, id: Id) {
    ui.data_mut(|d| d.insert_temp(id, EnterSaves));
}

/// Space (or a click) activates a switch or segment; Enter doesn't, it saves the dialog.
fn activated(ui: &Ui, resp: &Response) -> bool {
    resp.clicked() && !(resp.has_focus() && ui.input(|i| i.key_pressed(Key::Enter)))
}

fn top_light(p: &egui::Painter, rect: Rect, radius: f32, color: Color32) {
    p.hline(
        (rect.left() + radius)..=(rect.right() - radius),
        rect.top() + 0.5,
        Stroke::new(1.0, color),
    );
}

/// A ring around the widget that has the keyboard.
fn focus_ring(ui: &Ui, resp: &Response, rect: Rect, radius: f32, theme: &Theme) {
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            radius + 2.0,
            Stroke::new(2.0, theme.accent_fg()),
            StrokeKind::Outside,
        );
    }
}

/// An upper-case section heading ("CONNECTION").
pub fn section(ui: &mut Ui, text: &str, theme: &Theme) {
    ui.label(
        RichText::new(text.to_uppercase())
            .font(theme.small_font())
            .color(theme.dialog_text_dim.color())
            .strong(),
    );
}

/// A field's label above it.
pub fn labeled<R>(ui: &mut Ui, label: &str, theme: &Theme, field: impl FnOnce(&mut Ui) -> R) -> R {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.label(
            RichText::new(label)
                .font(theme.caption_font())
                .color(theme.dialog_text_dim.color()),
        );
        field(ui)
    })
    .inner
}

/// Secondary text under a field.
pub fn note(ui: &mut Ui, text: impl Into<String>, theme: &Theme) -> Response {
    ui.add(
        egui::Label::new(
            RichText::new(text.into())
                .font(theme.caption_font())
                .color(theme.dialog_text_dim.color()),
        )
        .wrap(),
    )
}

/// An error under a field or in a footer.
pub fn error(ui: &mut Ui, text: impl Into<String>, theme: &Theme) -> Response {
    ui.add(
        egui::Label::new(
            RichText::new(text.into())
                .font(theme.caption_font())
                .color(theme.danger.color()),
        )
        .wrap(),
    )
}

/// A warning, as a tinted chip: `⚠ text`.
pub fn warning(ui: &mut Ui, text: &str, theme: &Theme) -> Response {
    let color = theme.warning.color();
    egui::Frame::new()
        .fill(color.gamma_multiply(0.14))
        .corner_radius(theme.widget_radius())
        .inner_margin(Margin::symmetric(12, 7))
        .show(ui, |ui| {
            ui.label(
                RichText::new(format!("{}  {text}", egui_phosphor::regular::WARNING))
                    .font(theme.caption_font())
                    .color(color)
                    .strong(),
            )
        })
        .inner
}

/// A full-width line across the card (under the header row of a form).
pub fn divider(ui: &mut Ui, theme: &Theme) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter().hline(
        (rect.left() - PAD)..=(rect.right() + PAD),
        rect.center().y,
        Stroke::new(1.0, theme.panel_rim.color()),
    );
}

/// A drop-down with the dialogs' chevron.
pub fn dropdown<'a>(id_salt: impl egui::AsIdSalt, theme: &Theme) -> egui::ComboBox<'a> {
    let color = theme.dialog_text_dim.color();
    egui::ComboBox::from_id_salt(id_salt).icon(move |ui, rect, _visuals, open| {
        let glyph = if open {
            egui_phosphor::regular::CARET_UP
        } else {
            egui_phosphor::regular::CARET_DOWN
        };
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            glyph,
            egui::FontId::proportional(rect.height().max(12.0)),
            color,
        );
    })
}

/// A segmented control: one of a few choices, as segments in a sunk track. Returns whether the
/// choice changed. Tab reaches each segment; Space picks it.
pub fn segmented<T: PartialEq + Clone>(
    ui: &mut Ui,
    id_salt: impl egui::AsIdSalt,
    value: &mut T,
    options: &[(T, &str)],
    width: f32,
    theme: &Theme,
) -> bool {
    let mut changed = false;
    let (track, _) = ui.allocate_exact_size(Vec2::new(width, 36.0), Sense::hover());
    let id = ui.scope_id().with(id_salt);
    let r = f32::from(theme.radius_widget) + 3.0;
    ui.painter().rect(
        track,
        r,
        theme.inset_fill.color(),
        Stroke::new(1.0, theme.panel_rim.color()),
        StrokeKind::Inside,
    );
    let inner = track.shrink(3.0);
    let gap = 2.0;
    let n = options.len().max(1) as f32;
    let w = (inner.width() - gap * (n - 1.0)) / n;
    for (i, (option, label)) in options.iter().enumerate() {
        let rect = Rect::from_min_size(
            Pos2::new(inner.left() + i as f32 * (w + gap), inner.top()),
            Vec2::new(w, inner.height()),
        );
        let resp = ui.interact(rect, id.with(i), Sense::click());
        leaves_enter(ui, resp.id);
        let on = *value == *option;
        if activated(ui, &resp) && !on {
            *value = option.clone();
            changed = true;
        }
        let on = *value == *option;
        let p = ui.painter();
        let seg_r = f32::from(theme.radius_widget);
        if on {
            p.add(
                egui::epaint::Shadow {
                    offset: [0, 1],
                    blur: 3,
                    spread: 0,
                    color: theme.panel_shadow.color(),
                }
                .as_shape(rect, CornerRadius::same(theme.radius_widget)),
            );
            p.rect_filled(rect, seg_r, theme.raised_fill.color());
            top_light(p, rect, seg_r, theme.panel_highlight.color());
        } else if resp.hovered() {
            p.rect_filled(rect, seg_r, theme.widget_fill.color());
        }
        let color = if on {
            theme.text
        } else {
            theme.dialog_text_dim
        };
        p.text(
            rect.center(),
            Align2::CENTER_CENTER,
            *label,
            theme.body_font(),
            color.color(),
        );
        focus_ring(ui, &resp, rect, seg_r, theme);
        resp.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, on, *label));
    }
    changed
}

/// An on/off switch. Space or a click flips it.
pub fn toggle(ui: &mut Ui, on: &mut bool, label: &str, theme: &Theme) -> Response {
    let (rect, mut resp) = ui.allocate_exact_size(Vec2::new(38.0, 22.0), Sense::click());
    leaves_enter(ui, resp.id);
    if activated(ui, &resp) {
        *on = !*on;
        resp.mark_changed();
    }
    let t = crate::ui::motion::animate(ui.ctx(), resp.id, *on, ANIM_SECS);
    let p = ui.painter();
    let radius = rect.height() / 2.0;
    let track = theme
        .widget_fill
        .color()
        .lerp_to_gamma(theme.accent.color(), t);
    let rim = theme
        .widget_rim
        .color()
        .lerp_to_gamma(theme.accent.color(), t);
    p.rect(
        rect,
        radius,
        track,
        Stroke::new(1.0, rim),
        StrokeKind::Inside,
    );
    let knob = theme
        .text_dim
        .color()
        .lerp_to_gamma(theme.on_accent.color(), t);
    let x = egui::lerp((rect.left() + 10.0)..=(rect.right() - 10.0), t);
    p.circle_filled(Pos2::new(x, rect.center().y), 6.0, knob);
    focus_ring(ui, &resp, rect, radius, theme);
    let state = *on;
    resp.widget_info(|| WidgetInfo::selected(Role::Switch, true, state, label));
    resp
}

/// A setting as a row: its name and a line of explanation on the left, a switch on the right.
pub fn toggle_row(ui: &mut Ui, on: &mut bool, title: &str, detail: &str, theme: &Theme) -> bool {
    let mut changed = false;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 14.0;
        let text_w = (ui.available_width() - 38.0 - 14.0).max(60.0);
        let text = ui.allocate_ui_with_layout(
            Vec2::new(text_w, 0.0),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_width(text_w);
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.add(egui::Label::new(RichText::new(title).font(theme.body_font())).wrap());
                if !detail.is_empty() {
                    note(ui, detail, theme);
                }
            },
        );
        // The switch centred on the text beside it.
        let h = text.response.rect.height();
        let switch = ui.vertical(|ui| {
            ui.add_space(((h - 22.0) / 2.0).max(0.0));
            let r = toggle(ui, on, title, theme);
            changed = r.changed();
            r.id
        });
        // A click on the text flips it too (the switch is the one Tab stop).
        let label = ui.interact(text.response.rect, switch.inner.with("text"), Sense::CLICK);
        if label.clicked() && !changed {
            *on = !*on;
            changed = true;
        }
    });
    changed
}

/// How wide [`button`] draws `label`.
fn button_size(ui: &Ui, icon: Option<&str>, label: &str, theme: &Theme) -> Vec2 {
    let text = button_text(icon, label);
    let galley = ui
        .painter()
        .layout_no_wrap(text, theme.body_font(), Color32::WHITE);
    Vec2::new((galley.size().x + 32.0).max(84.0), CONTROL_HEIGHT)
}

fn button_text(icon: Option<&str>, label: &str) -> String {
    match icon {
        Some(i) => format!("{i}  {label}"),
        None => label.to_owned(),
    }
}

/// How a dialog button looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Normal,
    /// The accent fill: the dialog's main action.
    Primary,
    /// Text in the danger colour: deletes or discards.
    Danger,
}

/// A dialog button: one height, a leading icon if any, greyed out when not `enabled`.
pub fn button(
    ui: &mut Ui,
    icon: Option<&str>,
    label: &str,
    kind: Kind,
    enabled: bool,
    theme: &Theme,
) -> Response {
    let size = button_size(ui, icon, label, theme);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    if ui.is_rect_visible(rect) {
        let hover =
            crate::ui::motion::animate(ui.ctx(), resp.id, enabled && resp.hovered(), ANIM_SECS);
        let pressed = resp.is_pointer_button_down_on();
        let p = ui.painter();
        let r = theme.widget_radius();
        let (fill, rim, text) = match kind {
            Kind::Primary => {
                let accent = theme.accent.color();
                let lift = theme.on_accent.color();
                let fill = if pressed {
                    accent.lerp_to_gamma(lift, 0.18)
                } else {
                    accent.lerp_to_gamma(lift, 0.1 * hover)
                };
                (fill, Color32::TRANSPARENT, theme.on_accent.color())
            }
            Kind::Normal | Kind::Danger => {
                let fill = if pressed {
                    theme.widget_active.color()
                } else {
                    theme
                        .widget_fill
                        .color()
                        .lerp_to_gamma(theme.widget_hover.color(), hover)
                };
                let text = if kind == Kind::Danger {
                    theme.danger
                } else {
                    theme.text
                };
                (fill, theme.widget_rim.color(), text.color())
            }
        };
        let fade = |c: Color32| if enabled { c } else { c.gamma_multiply(0.45) };
        p.rect(
            rect,
            r,
            fade(fill),
            Stroke::new(1.0, fade(rim)),
            StrokeKind::Inside,
        );
        top_light(
            p,
            rect,
            f32::from(theme.radius_widget),
            fade(theme.panel_highlight.color().gamma_multiply(0.6)),
        );
        let text_color = if enabled {
            text
        } else {
            theme.dialog_text_dim.color().gamma_multiply(0.8)
        };
        p.text(
            rect.center(),
            Align2::CENTER_CENTER,
            button_text(icon, label),
            theme.body_font(),
            text_color,
        );
        focus_ring(ui, &resp, rect, f32::from(theme.radius_widget), theme);
    }
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, label));
    resp
}

/// What was clicked in [`actions`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Actions {
    pub cancel: bool,
    pub primary: bool,
}

/// The footer's right end: `cancel` (if any), then the primary button, in that order for both
/// the eye and the Tab key.
pub fn actions(
    ui: &mut Ui,
    cancel: Option<&str>,
    primary: &str,
    kind: Kind,
    enabled: bool,
    theme: &Theme,
) -> Actions {
    let gap = ui.spacing().item_spacing.x;
    let mut needed = button_size(ui, None, primary, theme).x;
    if let Some(c) = cancel {
        needed += button_size(ui, None, c, theme).x + gap;
    }
    let space = ui.available_width() - needed;
    if space > 0.0 {
        ui.add_space(space);
    }
    let mut out = Actions::default();
    if let Some(c) = cancel {
        out.cancel = button(ui, None, c, Kind::Normal, true, theme).clicked();
    }
    out.primary = button(ui, None, primary, kind, enabled, theme).clicked();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(key: Key, modifiers: Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    /// One frame of a dialog with a text field, a switch, a segmented choice and a button.
    struct Form {
        name: String,
        on: bool,
        choice: u8,
        clicked: bool,
    }

    fn frame(ctx: &egui::Context, form: &mut Form, events: Vec<egui::Event>) -> Shown {
        let theme = Theme::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 800.0))),
            events,
            ..Default::default()
        };
        let mut shown = None;
        let mut out = ctx.run_ui(input, |ui| {
            shown = Some(Dialog::new("test", "Test", &theme).show(
                ui.ctx(),
                |ui, part| match part {
                    Part::Body => {
                        ui.text_edit_singleline(&mut form.name);
                        toggle(ui, &mut form.on, "On", &theme);
                        segmented(
                            ui,
                            "c",
                            &mut form.choice,
                            &[(0, "A"), (1, "B")],
                            200.0,
                            &theme,
                        );
                    }
                    Part::Footer => {
                        form.clicked |=
                            button(ui, None, "Go", Kind::Normal, true, &theme).clicked();
                    }
                },
            ));
        });
        out.textures_delta.clear();
        shown.unwrap()
    }

    #[test]
    fn keyboard_drives_the_dialog() {
        let ctx = egui::Context::default();
        let mut form = Form {
            name: String::new(),
            on: false,
            choice: 0,
            clicked: false,
        };
        let none = Modifiers::NONE;
        frame(&ctx, &mut form, Vec::new());
        // Nothing focused: Enter is the primary action, Esc closes.
        assert!(frame(&ctx, &mut form, vec![key(Key::Enter, none)]).enter);
        assert!(frame(&ctx, &mut form, vec![key(Key::Escape, none)]).close);
        // Tab order: the field, the switch, segment A, segment B, the button.
        let tab = || key(Key::Tab, Modifiers::NONE);
        frame(&ctx, &mut form, vec![tab()]);
        frame(&ctx, &mut form, vec![tab()]);
        // On the switch: Space flips it, Enter saves without flipping it.
        frame(&ctx, &mut form, vec![key(Key::Space, none)]);
        assert!(form.on, "Space flips the switch");
        let shown = frame(&ctx, &mut form, vec![key(Key::Enter, none)]);
        assert!(shown.enter && form.on, "Enter saves, the switch stays on");
        frame(&ctx, &mut form, vec![tab()]);
        frame(&ctx, &mut form, vec![tab()]);
        frame(&ctx, &mut form, vec![key(Key::Space, none)]);
        assert_eq!(form.choice, 1, "Space picks the focused segment");
        frame(&ctx, &mut form, vec![tab()]);
        // On a button, Enter is the button's own click, not the dialog's.
        let shown = frame(&ctx, &mut form, vec![key(Key::Enter, none)]);
        assert!(form.clicked && !shown.enter);
    }
}
