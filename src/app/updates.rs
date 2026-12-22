//! The update check in the app (T11.6, see `crate::update`): asking once whether to check,
//! running the daily check on its own thread, the title bar button and About's "Check for
//! updates". Nothing here waits for the network.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Rect};

use super::App;
use crate::ui::dialog::{self, Dialog, Kind, Part};
use crate::ui::glass;
use crate::ui::theme::Theme;
use crate::update::{self, Cache, Plan, Release};
use crate::version;

type Outcome = Result<Option<Release>, String>;

/// How often the daily plan is looked at while the app runs.
const CONSIDER_EVERY: Duration = Duration::from_secs(60);

pub(super) struct Updates {
    pub cache: Cache,
    /// The check running now, and whether the user asked for it (About → Check for updates).
    pending: Option<(mpsc::Receiver<Outcome>, bool)>,
    /// What the last check the user asked for said; shown in About.
    manual: Option<Outcome>,
    /// When the daily plan was last looked at.
    considered: Option<Instant>,
    /// Ask whether to check at all (never answered, not the Store copy, a normal start).
    pub ask: bool,
}

impl Updates {
    pub fn new(cache: Cache, ask: bool) -> Self {
        Self {
            cache,
            pending: None,
            manual: None,
            considered: None,
            ask,
        }
    }
}

impl App {
    pub(super) fn packaged(&self) -> bool {
        self.paths.as_ref().is_some_and(|p| p.packaged)
    }

    /// The newer release to tell about, if any.
    pub(super) fn update_notice(&self) -> Option<Release> {
        self.updates.cache.notice(version::VERSION)
    }

    /// Every frame: collects a finished check and starts the daily one when it is due.
    pub(super) fn updates_tick(&mut self, ctx: &egui::Context) {
        if let Some((rx, manual)) = &self.updates.pending {
            match rx.try_recv() {
                Ok(outcome) => {
                    let manual = *manual;
                    self.updates.pending = None;
                    self.record_check(outcome, manual);
                    ctx.request_repaint();
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => self.updates.pending = None,
            }
        }
        let due = self
            .updates
            .considered
            .is_none_or(|t| t.elapsed() >= CONSIDER_EVERY);
        if !due {
            return;
        }
        self.updates.considered = Some(Instant::now());
        let plan = update::plan(
            self.settings.update_check,
            self.packaged(),
            &self.updates.cache,
            crate::config::recent::now(),
        );
        if plan == Plan::Fetch && self.updates.pending.is_none() {
            self.start_check(ctx, false);
        }
    }

    /// About → "Check for updates": a request now, whatever the setting and the day say.
    pub(super) fn check_updates_now(&mut self, ctx: &egui::Context) {
        if self.updates.pending.is_none() {
            self.updates.manual = None;
            self.start_check(ctx, true);
        }
    }

    fn start_check(&mut self, ctx: &egui::Context, manual: bool) {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("update check".into())
            .spawn(move || {
                let outcome = update::fetch_latest();
                let _ = tx.send(outcome);
                ctx.request_repaint();
            });
        match spawned {
            Ok(_) => self.updates.pending = Some((rx, manual)),
            Err(e) => tracing::debug!("cannot start the update check: {e}"),
        }
    }

    fn record_check(&mut self, outcome: Outcome, manual: bool) {
        let cache = &mut self.updates.cache;
        cache.checked = crate::config::recent::now();
        match &outcome {
            Ok(Some(r)) => {
                tracing::debug!(version = %r.version, "update check: latest release");
                cache.latest.clone_from(&r.version);
                cache.url.clone_from(&r.url);
            }
            Ok(None) => tracing::debug!("update check: no release found"),
            Err(e) => tracing::debug!("update check failed: {e}"),
        }
        self.save_update_cache();
        if manual {
            self.updates.manual = Some(outcome);
        }
    }

    fn save_update_cache(&self) {
        if let Some(p) = &self.paths
            && let Err(e) = self.updates.cache.save(&p.update_file())
        {
            tracing::debug!("cannot save update.toml: {e}");
        }
    }

    /// Stops the notice for this version (it comes back for the next one).
    fn dismiss_update(&mut self) {
        let latest = self.updates.cache.latest.clone();
        self.updates.cache.dismissed = latest;
        self.save_update_cache();
    }

    /// The title bar's "a newer version" button, left of MultiExec. Returns whether it is shown.
    pub(super) fn update_button(
        &mut self,
        ui: &mut egui::Ui,
        bar_middle: Rect,
        lock_shown: bool,
        theme: &Theme,
    ) -> bool {
        let Some(release) = self.update_notice() else {
            return false;
        };
        let right = bar_middle.right() - 40.0 - 32.0 - if lock_shown { 32.0 } else { 0.0 };
        let slot = Rect::from_min_max(
            egui::Pos2::new(right - 28.0, bar_middle.top() + 6.0),
            egui::Pos2::new(right, bar_middle.bottom() - 6.0),
        );
        let tip = format!(
            "climinal {} is available. Click to open the release page; right-click to hide this \
             for version {}.",
            release.version, release.version
        );
        let resp = ui
            .scope_builder(egui::UiBuilder::new().max_rect(slot), |ui| {
                glass::icon_button(ui, egui_phosphor::regular::ARROW_CIRCLE_UP, &tip, theme)
            })
            .inner;
        // A dot in the accent colour: something new.
        let dot = resp.rect.right_top() + egui::Vec2::new(-6.0, 6.0);
        ui.painter().circle_filled(dot, 3.0, theme.accent_fg());
        if resp.clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(&release.url));
        } else if resp.secondary_clicked() {
            self.dismiss_update();
        }
        true
    }

    /// What About says under the version table, if anything.
    pub(super) fn update_status(&self) -> Option<UpdateStatus> {
        if self.packaged() {
            return None;
        }
        if self
            .updates
            .pending
            .as_ref()
            .is_some_and(|(_, manual)| *manual)
        {
            return Some(UpdateStatus::Checking);
        }
        match &self.updates.manual {
            Some(Ok(Some(r))) if update::newer(&r.version, version::VERSION) => {
                Some(UpdateStatus::Newer(r.clone()))
            }
            Some(Ok(_)) => Some(UpdateStatus::UpToDate),
            Some(Err(e)) => Some(UpdateStatus::Failed(e.clone())),
            None => self.update_notice().map(UpdateStatus::Newer),
        }
    }

    /// Asked once: may climinal look for updates?
    pub(super) fn update_ask_dialog(&mut self, ctx: &egui::Context, theme: &Theme) {
        if !self.updates.ask {
            return;
        }
        let mut clicked = dialog::Actions::default();
        let shown = Dialog::new("update-ask", "Check for updates?", theme)
            .width(440.0)
            .icon(dialog::glyph(
                egui_phosphor::regular::ARROW_CIRCLE_UP,
                theme.accent_fg(),
                theme,
            ))
            .show(ctx, |ui, part| match part {
                Part::Body => {
                    ui.label(
                        "climinal can ask GitHub once a day where its latest release is and \
                         show a small mark in the title bar when a newer version is out.",
                    );
                    ui.add_space(6.0);
                    dialog::note(
                        ui,
                        "Only that request is made: no account, no usage data. You can change \
                         this any time in Settings → Sessions.",
                        theme,
                    );
                }
                Part::Footer => {
                    clicked = dialog::actions(
                        ui,
                        Some("No, thanks"),
                        "Yes, once a day",
                        Kind::Primary,
                        true,
                        theme,
                    );
                }
            });
        let answer = if clicked.primary || shown.enter {
            Some(true)
        } else if clicked.cancel || shown.close {
            Some(false)
        } else {
            None
        };
        if let Some(yes) = answer {
            self.updates.ask = false;
            let mut s = self.settings.clone();
            s.update_check = Some(yes);
            self.apply_settings(ctx, s, true);
            if yes {
                self.updates.considered = None;
            }
        }
    }
}

/// About's line on updates.
pub(super) enum UpdateStatus {
    Checking,
    UpToDate,
    Newer(Release),
    Failed(String),
}
