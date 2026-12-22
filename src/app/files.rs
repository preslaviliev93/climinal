//! The remote file panel in the app (T8.2): it shows the files of the focused pane's SSH
//! connection. Each SSH session gets its own SFTP channel (on its connection: no second login)
//! and browser state, so switching panes switches folders. Listings run on the network runtime
//! in the session's task scope and are picked up once a frame; the UI never waits.
//!
//! Transfers (T8.4) run in the [`Queue`], each in its session's task scope (closing the
//! session stops them). The panel lists the focused session's transfers under its folder;
//! questions about existing files show as a dialog whichever pane is focused.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use eframe::egui::{self, Rect};

use super::App;
use crate::config::bookmarks::Transfer;
use crate::runtime::{self, Pending, Reply};
use crate::terminal::SessionId;
use crate::transfer::ops;
use crate::transfer::queue::{Answer, Choice, Conflict, Job, JobState, Queue, Spec};
use crate::transfer::scp::ScpFs;
use crate::transfer::sftp::SftpFs;
use crate::transfer::{Entry, FsError, FsErrorKind, RemoteFs};
use crate::transport::ssh::Connection;
use crate::ui::dialog::{self, Dialog, Part};
use crate::ui::file_ops::{self, Kind, OpDialog, Outcome};
use crate::ui::file_panel::{self, Browser, EntryOp, PanelAction, Status};
use crate::ui::theme::Theme;
use crate::ui::transfers::{self, TransferAction};
use crate::workspace::{Origin, Workspace};

/// The panel's width to start with, and its limits.
const DEFAULT_WIDTH: f32 = 420.0;
const MIN_WIDTH: f32 = 260.0;

type Listing = Result<(String, Vec<Entry>), FsError>;

pub(super) struct Files {
    sessions: HashMap<SessionId, FileSession>,
    /// The last folder per bookmark id (kept in `workspace.toml`).
    pub(super) paths: BTreeMap<String, String>,
    /// The panel's width once the user dragged its edge; until then it takes a share of the
    /// window.
    pub(super) width: Option<f32>,
    queue: Queue,
    /// The session each transfer belongs to.
    owners: HashMap<u64, SessionId>,
    speeds: HashMap<u64, Speed>,
    /// Transfers whose end the panel has seen (an upload refreshes the folder once).
    ended: HashSet<u64>,
    /// The question on screen: a file exists.
    question: Option<Question>,
    /// A Windows file dialog that is open.
    pick: Option<Pick>,
    /// `--upload`: files to upload into the first folder an SSH panel lists.
    pub(super) launch_uploads: Vec<PathBuf>,
    /// `--file-op`: a dialog to open once a folder is listed.
    pub(super) launch_op: Option<String>,
    /// The folder the last download went to (the next one starts there).
    download_dir: Option<PathBuf>,
    /// A file operation's dialog (rename, delete, …) and the operation once it runs.
    op: Option<FileOpState>,
}

struct FileOpState {
    session: SessionId,
    dialog: OpDialog,
    running: Option<Pending<Result<(), FsError>>>,
}

impl Files {
    /// The `parallel_transfers` setting.
    pub(super) fn set_parallel(&mut self, n: usize) {
        self.queue.set_parallel(n);
    }

    pub(super) fn new() -> Self {
        Self {
            sessions: HashMap::new(),
            paths: BTreeMap::new(),
            width: None,
            queue: Queue::default(),
            owners: HashMap::new(),
            speeds: HashMap::new(),
            ended: HashSet::new(),
            question: None,
            pick: None,
            launch_uploads: Vec::new(),
            launch_op: None,
            download_dir: None,
            op: None,
        }
    }

    /// Starts a transfer for `session`.
    fn start(
        &mut self,
        spec: Spec,
        fs: &Arc<dyn RemoteFs>,
        session: SessionId,
        tasks: &runtime::TaskScope,
        ctx: &egui::Context,
    ) {
        tracing::info!(
            download = matches!(spec, Spec::Download { .. }),
            "transfer queued"
        );
        let job = self
            .queue
            .start(spec, Arc::clone(fs), tasks, Some(ctx.clone()));
        self.owners.insert(job.id, session);
        ctx.request_repaint();
    }

    /// The measured speed of each running transfer, smoothed; once a frame.
    fn measure(&mut self, now: Instant) {
        for job in self.queue.jobs() {
            if job.state() != JobState::Running {
                continue;
            }
            let bytes = job
                .progress
                .bytes
                .load(std::sync::atomic::Ordering::Relaxed);
            let speed = self.speeds.entry(job.id).or_insert(Speed {
                bytes,
                at: now,
                rate: None,
            });
            let dt = now.saturating_duration_since(speed.at);
            if dt >= SPEED_EVERY {
                let rate = bytes.saturating_sub(speed.bytes) as f64 / dt.as_secs_f64();
                speed.rate = Some(match speed.rate {
                    Some(old) => old * 0.7 + rate * 0.3,
                    None => rate,
                });
                speed.bytes = bytes;
                speed.at = now;
            }
        }
    }
}

/// How often the speed is measured.
const SPEED_EVERY: Duration = Duration::from_millis(500);

/// A transfer's speed: bytes copied when last measured, and the smoothed rate.
struct Speed {
    bytes: u64,
    at: Instant,
    rate: Option<f64>,
}

struct Question {
    conflict: Conflict,
    /// The transfer's name and whether it has more than one file.
    name: String,
    many: bool,
    all: bool,
}

/// What a file dialog is choosing.
enum PickFor {
    UploadFiles { to_dir: String },
    UploadFolder { to_dir: String },
    DownloadTo { remote: String },
}

struct Pick {
    session: SessionId,
    what: PickFor,
    /// This once over SCP, whatever the panel uses.
    scp: bool,
    rx: mpsc::Receiver<Vec<PathBuf>>,
}

impl Files {
    /// Opens a Windows file dialog on its own thread (it would block the UI otherwise).
    fn open_pick(
        &mut self,
        hwnd: Option<std::num::NonZeroIsize>,
        ctx: &egui::Context,
        session: SessionId,
        what: PickFor,
        scp: bool,
    ) {
        if self.pick.is_some() {
            return;
        }
        let (title, files, start) = match &what {
            PickFor::UploadFiles { .. } => ("Upload files", true, None),
            PickFor::UploadFolder { .. } => ("Upload a folder", false, None),
            PickFor::DownloadTo { .. } => (
                "Download into this folder",
                false,
                self.download_dir.clone().or_else(|| {
                    directories::UserDirs::new()
                        .and_then(|d| d.download_dir().map(std::path::Path::to_path_buf))
                }),
            ),
        };
        let (tx, rx) = mpsc::channel();
        let repaint = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("file dialog".into())
            .spawn(move || {
                let mut dialog = rfd::FileDialog::new().set_title(title);
                if let Some(dir) = start {
                    dialog = dialog.set_directory(dir);
                }
                if let Some(hwnd) = hwnd {
                    dialog = dialog.set_parent(&super::ParentWindow(hwnd));
                }
                let paths = if files {
                    dialog.pick_files().unwrap_or_default()
                } else {
                    dialog.pick_folder().into_iter().collect()
                };
                let _ = tx.send(paths);
                repaint.request_repaint();
            });
        match spawned {
            Ok(_) => {
                self.pick = Some(Pick {
                    session,
                    what,
                    scp,
                    rx,
                });
            }
            Err(e) => tracing::warn!("cannot open a file dialog: {e}"),
        }
    }
}

/// Explorer at what a finished download wrote (selected), else at its folder.
fn show_in_folder(spec: &Spec) {
    use std::os::windows::process::CommandExt;
    let Spec::Download { to_dir, .. } = spec else {
        return;
    };
    let target = to_dir.join(spec.name());
    let mut cmd = std::process::Command::new("explorer.exe");
    if target.exists() {
        cmd.raw_arg(format!("/select,\"{}\"", target.display()));
    } else {
        cmd.arg(to_dir);
    }
    if let Err(e) = cmd.spawn() {
        tracing::warn!("cannot open Explorer: {e}");
    }
}

/// The panel while files are dragged over the window: where they would go.
fn drop_hint(ui: &egui::Ui, rect: Rect, target: Option<&str>, theme: &Theme) {
    let painter = ui.painter();
    let area = rect.shrink(6.0);
    painter.rect_filled(area, theme.radius_widget, theme.widget_active.color());
    painter.rect_stroke(
        area,
        theme.radius_widget,
        egui::Stroke::new(2.0, theme.accent_fg()),
        egui::StrokeKind::Inside,
    );
    let text = match target {
        Some(dir) => format!(
            "{}\nDrop to upload to\n{dir}",
            egui_phosphor::regular::UPLOAD_SIMPLE
        ),
        None => "The folder isn't listed yet".to_owned(),
    };
    let galley = painter.layout(
        text,
        theme.title_font(),
        theme.text.color(),
        area.width() - 24.0,
    );
    let pos = area.center() - galley.size() / 2.0;
    painter.galley(pos, galley, theme.text.color());
}

/// The dialog `--file-op` asks for, about `dir` (the folder listed) or the path it names.
fn launch_dialog(spec: &str, dir: &str) -> Option<Kind> {
    let place = |p: &str| {
        let full = if p.starts_with('/') {
            p.to_owned()
        } else {
            crate::transfer::join(dir, p)
        };
        let name = full.trim_end_matches('/').rsplit('/').next()?.to_owned();
        Some((crate::transfer::parent(&full), name, p.ends_with('/')))
    };
    let name = String::new();
    match spec.split_once(':') {
        None if spec == "new-folder" => Some(Kind::NewFolder {
            dir: dir.to_owned(),
            name,
        }),
        None if spec == "new-file" => Some(Kind::NewFile {
            dir: dir.to_owned(),
            name,
        }),
        Some(("rename", p)) => place(p).map(|(dir, old, _)| Kind::Rename {
            dir,
            name: old.clone(),
            old,
        }),
        Some(("delete", p)) => {
            place(p).map(|(dir, name, is_dir)| Kind::Delete { dir, name, is_dir })
        }
        _ => {
            tracing::warn!("unknown --file-op");
            None
        }
    }
}

/// The session's task scope, if it is still open.
fn tasks_of(workspace: &Workspace, id: SessionId) -> Option<&runtime::TaskScope> {
    workspace
        .tabs()
        .iter()
        .flat_map(|t| t.panes.iter().map(|(_, p)| &p.session))
        .find(|s| s.id == id)
        .map(|s| &s.tasks)
}

/// How the panel reaches the files: SFTP, or SCP and shell commands (`true`).
type Opened = Result<(Arc<dyn RemoteFs>, bool), FsError>;

/// Opens the files of `connection` the way the bookmark says: SFTP, SCP, or SFTP falling
/// back to SCP when the server has no SFTP.
async fn open_files(connection: Connection, transfer: Transfer) -> Opened {
    let scp = async {
        let fs = ScpFs::open(&connection).await?;
        Ok((Arc::new(fs) as Arc<dyn RemoteFs>, true))
    };
    match transfer {
        Transfer::Scp => scp.await,
        Transfer::Sftp => Ok((Arc::new(SftpFs::open(&connection).await?) as _, false)),
        Transfer::Auto => match SftpFs::open(&connection).await {
            Ok(fs) => Ok((Arc::new(fs) as _, false)),
            Err(e) if e.kind == FsErrorKind::Unsupported => {
                tracing::info!("no sftp subsystem: using scp");
                scp.await
            }
            Err(e) => Err(e),
        },
    }
}

/// One SSH session's file browsing.
struct FileSession {
    browser: Browser,
    fs: Option<Arc<dyn RemoteFs>>,
    /// `fs` is SCP and shell commands.
    scp: bool,
    /// The connection SFTP was opened (or failed to open) on: a reconnect brings a new one.
    connection: Option<Connection>,
    opening: Option<Pending<Opened>>,
    listing: Option<Pending<Listing>>,
    /// The folder to list once SFTP is open (`~`: home).
    wanted: String,
    /// The remembered folder may be gone: then the first listing falls back to home.
    first: bool,
    /// Follow the terminal's folder (OSC 7), and the folder last followed.
    follow: bool,
    followed: Option<String>,
}

impl FileSession {
    fn new(wanted: String) -> Self {
        Self {
            browser: Browser::default(),
            fs: None,
            scp: false,
            connection: None,
            opening: None,
            listing: None,
            wanted,
            first: true,
            follow: false,
            followed: None,
        }
    }

    fn list(&mut self, tasks: &runtime::TaskScope, ctx: &egui::Context, target: String) {
        let Some(fs) = self.fs.clone() else {
            self.wanted = target;
            return;
        };
        self.browser.status = Status::Loading;
        self.wanted.clone_from(&target);
        self.listing = Some(runtime::request(
            tasks,
            "sftp-list",
            Some(ctx.clone()),
            async move {
                let path = if target == "~" {
                    fs.home().await?
                } else {
                    target
                };
                let entries = fs.list(&path).await?;
                Ok((path, entries))
            },
        ));
    }
}

impl App {
    /// Whether the file panel shows now: it is on, and the focused pane is a connected
    /// (or connecting) SSH session.
    pub(super) fn file_panel_shown(&self) -> bool {
        self.show_file_panel
            && self.workspace.active().is_some_and(|t| {
                let p = t.pane();
                matches!(p.origin, Origin::Ssh(_)) && p.dormant.is_none()
            })
    }

    /// Files dragged onto an SSH tab's terminal upload to the session's folder (T11.8): the
    /// file panel opens (it does the listing and the transfer) and the files queue for the
    /// first folder it lists. While the panel shows it takes the drop itself.
    pub(super) fn drop_to_upload(&mut self, ui: &egui::Ui, term: Rect, theme: &Theme) {
        if self.file_panel_shown() {
            return;
        }
        let Some(pane) = self.workspace.active().map(|t| t.pane()) else {
            return;
        };
        if !matches!(pane.origin, Origin::Ssh(_)) || pane.dormant.is_some() {
            return;
        }
        let (hovering, dropped) = ui.ctx().input(|i| {
            (
                !i.raw.hovered_files.is_empty(),
                i.raw
                    .dropped_files
                    .iter()
                    .map(|f| f.path().to_path_buf())
                    .filter(|p| !p.as_os_str().is_empty())
                    .collect::<Vec<_>>(),
            )
        });
        if hovering {
            drop_hint(ui, term, Some("this session's folder"), theme);
        }
        if !dropped.is_empty() {
            self.files.launch_uploads.extend(dropped);
            self.show_file_panel = true;
        }
    }

    /// Draws the file panel into `rect` (its glass is drawn already) and runs what the user
    /// asked of it.
    pub(super) fn file_panel(&mut self, ui: &mut egui::Ui, rect: Rect, theme: &Theme) {
        let ctx = ui.ctx().clone();
        // Sessions that are gone take their SFTP channel and state with them.
        let live: HashSet<SessionId> = self
            .workspace
            .tabs()
            .iter()
            .flat_map(|t| t.panes.iter().map(|(_, p)| p.session.id))
            .collect();
        self.files.sessions.retain(|id, _| live.contains(id));
        let Some(pane) = self.workspace.active().map(|t| t.pane()) else {
            return;
        };
        let title = match &pane.origin {
            Origin::Ssh(t) => t.label(),
            _ => return,
        };
        let session = &pane.session;
        let bookmark = pane.bookmark.clone();
        // A bookmark's own choice, else the settings'.
        let transfer = bookmark
            .as_deref()
            .and_then(|b| self.bookmark(b))
            .map(|b| b.transfer)
            .filter(|t| *t != Transfer::Auto)
            .unwrap_or(self.settings.file_transfer);
        let follows = pane.follow_cwd;
        let cwd = session.cwd.clone();
        let connection = session.ssh_connection();
        let remembered = bookmark
            .as_ref()
            .and_then(|b| self.files.paths.get(b))
            .cloned();
        let fsess = self.files.sessions.entry(session.id).or_insert_with(|| {
            let mut f = FileSession::new(remembered.unwrap_or_else(|| "~".into()));
            f.follow = follows;
            f
        });

        // The connection came, went or changed: SFTP follows it.
        let same = match (&fsess.connection, &connection) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same {
            fsess.fs = None;
            fsess.opening = None;
            fsess.listing = None;
            fsess.connection.clone_from(&connection);
            if !fsess.browser.path.is_empty() {
                fsess.wanted.clone_from(&fsess.browser.path);
            }
            match &connection {
                Some(conn) => {
                    let conn = Arc::clone(conn);
                    fsess.opening = Some(runtime::request(
                        &session.tasks,
                        "sftp-open",
                        Some(ctx.clone()),
                        open_files(conn, transfer),
                    ));
                    fsess.browser.status = Status::Loading;
                }
                None => {
                    fsess.browser.status = Status::Note("Waiting for the connection…".into());
                }
            }
        }
        if let Some(p) = fsess.opening.as_mut() {
            match p.check() {
                Reply::Waiting => {}
                Reply::Ready(Ok((fs, scp))) => {
                    fsess.opening = None;
                    fsess.fs = Some(fs);
                    fsess.scp = scp;
                    let wanted = fsess.wanted.clone();
                    fsess.list(&session.tasks, &ctx, wanted);
                }
                Reply::Ready(Err(e)) => {
                    tracing::info!(error = %e, "remote files unavailable");
                    fsess.opening = None;
                    fsess.browser.status = Status::Error(e.message);
                }
                Reply::Gone => fsess.opening = None,
            }
        }
        if let Some(p) = fsess.listing.as_mut() {
            match p.check() {
                Reply::Waiting => {}
                Reply::Ready(Ok((path, entries))) => {
                    fsess.listing = None;
                    fsess.first = false;
                    if let Some(b) = &bookmark {
                        self.files.paths.insert(b.clone(), path.clone());
                    }
                    fsess.browser.set_listing(path, entries);
                }
                Reply::Ready(Err(e)) => {
                    fsess.listing = None;
                    if std::mem::take(&mut fsess.first) && fsess.wanted != "~" {
                        // The remembered folder is gone: start at home instead.
                        fsess.list(&session.tasks, &ctx, "~".into());
                    } else {
                        fsess.browser.status = Status::Error(e.message);
                    }
                }
                Reply::Gone => fsess.listing = None,
            }
        }

        // Following the terminal: a new folder reported by the shell is listed (once SFTP is
        // open and nothing else is loading).
        if fsess.follow
            && let Some(dir) = &cwd
            && fsess.followed.as_ref() != Some(dir)
            && fsess.fs.is_some()
            && fsess.listing.is_none()
        {
            fsess.followed = Some(dir.clone());
            fsess.list(&session.tasks, &ctx, dir.clone());
        }
        let follow = cwd.is_some().then_some(fsess.follow);
        let id = session.id;
        // This session's transfers go under the folder.
        let jobs: Vec<Arc<Job>> = self
            .files
            .queue
            .jobs()
            .iter()
            .filter(|j| self.files.owners.get(&j.id) == Some(&id))
            .cloned()
            .collect();
        let list_h = transfers::height(jobs.len()).min(rect.height() * 0.45);
        let mut browser_rect = rect;
        browser_rect.max.y -= list_h;
        let mut later = Vec::new();
        let mut new_dialog = None;
        let mut edit_request = None;
        fsess.browser.via = fsess.scp.then_some("SCP");
        let offer_scp = fsess.fs.is_some() && !fsess.scp;
        for action in file_panel::show(
            ui,
            browser_rect,
            &mut fsess.browser,
            &title,
            follow,
            offer_scp,
            theme,
        ) {
            match action {
                PanelAction::Open(target) => fsess.list(&session.tasks, &ctx, target),
                PanelAction::ToggleFollow => {
                    fsess.follow = !fsess.follow;
                    // Turning it on goes to the terminal's folder now.
                    fsess.followed = None;
                    ctx.request_repaint();
                }
                PanelAction::Refresh => {
                    if fsess.fs.is_some() {
                        let path = if fsess.browser.path.is_empty() {
                            fsess.wanted.clone()
                        } else {
                            fsess.browser.path.clone()
                        };
                        fsess.list(&session.tasks, &ctx, path);
                    } else {
                        // Try SFTP again (it failed, or the connection changed).
                        fsess.connection = None;
                        ctx.request_repaint();
                    }
                }
                PanelAction::Entry { name, op } => {
                    let dir = fsess.browser.path.clone();
                    let entry = fsess.browser.entry(&name).cloned();
                    let kind = match (op, entry) {
                        (EntryOp::Edit, _) => {
                            edit_request = Some(crate::transfer::join(&dir, &name));
                            None
                        }
                        (EntryOp::CopyPath, _) => {
                            ctx.copy_text(crate::transfer::join(&dir, &name));
                            None
                        }
                        (_, None) => None,
                        (EntryOp::Rename, Some(_)) => Some(Kind::Rename {
                            dir,
                            old: name.clone(),
                            name,
                        }),
                        (EntryOp::Delete, Some(e)) => Some(Kind::Delete {
                            dir,
                            name,
                            is_dir: e.kind == crate::transfer::EntryKind::Dir,
                        }),
                        (EntryOp::Permissions, Some(e)) => {
                            let mode = e.mode.unwrap_or(0o644);
                            Some(Kind::Permissions {
                                dir,
                                name,
                                mode,
                                text: ops::octal(mode),
                            })
                        }
                        (EntryOp::Properties, Some(entry)) => Some(Kind::Properties { dir, entry }),
                    };
                    if let Some(kind) = kind {
                        new_dialog = Some(OpDialog::new(kind));
                    }
                }
                PanelAction::NewFolder | PanelAction::NewFile => {
                    let dir = fsess.browser.path.clone();
                    let name = String::new();
                    new_dialog = Some(OpDialog::new(if action == PanelAction::NewFolder {
                        Kind::NewFolder { dir, name }
                    } else {
                        Kind::NewFile { dir, name }
                    }));
                }
                other => later.push(other),
            }
        }
        // An upload into the folder shown lists it again when it ends.
        let mut refresh = false;
        for job in &jobs {
            if job.state().finished()
                && self.files.ended.insert(job.id)
                && let Spec::Upload { to_dir, .. } = &job.spec
            {
                refresh |= *to_dir == fsess.browser.path;
            }
        }
        if refresh && fsess.listing.is_none() && fsess.fs.is_some() {
            let path = fsess.browser.path.clone();
            fsess.list(&session.tasks, &ctx, path);
        }
        let mut transfer_actions = Vec::new();
        if list_h > 0.0 {
            let list = Rect::from_min_max(egui::pos2(rect.left(), browser_rect.bottom()), rect.max);
            let rows: Vec<transfers::Row<'_>> = jobs
                .iter()
                .map(|j| transfers::Row {
                    job: j,
                    rate: self.files.speeds.get(&j.id).and_then(|s| s.rate),
                })
                .collect();
            transfer_actions = transfers::show(ui, list, &rows, theme);
        }
        // Files dragged from Explorer upload into the folder shown.
        let target = (fsess.fs.is_some() && !fsess.browser.path.is_empty())
            .then(|| fsess.browser.path.clone());
        let (hovering, dropped) = ctx.input(|i| {
            (
                !i.raw.hovered_files.is_empty(),
                i.raw
                    .dropped_files
                    .iter()
                    .map(|f| f.path().to_path_buf())
                    .filter(|p| !p.as_os_str().is_empty())
                    .collect::<Vec<_>>(),
            )
        });
        if hovering {
            drop_hint(ui, rect, target.as_deref(), theme);
        }
        let fs = fsess.fs.clone();
        let ready = fs.as_ref().zip(target);
        let mut note = None;
        if !dropped.is_empty() {
            match &ready {
                Some((fs, dir)) => {
                    for local in dropped {
                        let spec = Spec::Upload {
                            local,
                            to_dir: dir.clone(),
                        };
                        self.files.start(spec, fs, id, &session.tasks, &ctx);
                    }
                }
                None => note = Some("Wait until the folder is listed, then drop the files again."),
            }
        }
        // `--file-op`: its dialog, once the first folder is listed.
        if let Some((_, dir)) = &ready
            && let Some(spec) = self.files.launch_op.take()
        {
            match spec.strip_prefix("edit:") {
                Some(p) if p.starts_with('/') => edit_request = Some(p.to_owned()),
                Some(p) => edit_request = Some(crate::transfer::join(dir, p)),
                None => new_dialog = launch_dialog(&spec, dir).map(OpDialog::new),
            }
        }
        // `--upload`: into the first folder listed.
        if let Some((fs, dir)) = &ready
            && !self.files.launch_uploads.is_empty()
        {
            for local in std::mem::take(&mut self.files.launch_uploads) {
                let spec = Spec::Upload {
                    local,
                    to_dir: dir.clone(),
                };
                self.files.start(spec, fs, id, &session.tasks, &ctx);
            }
        }
        for action in transfer_actions {
            match action {
                TransferAction::Cancel(job) => {
                    if let Some(j) = jobs.iter().find(|j| j.id == job) {
                        j.cancel();
                    }
                }
                TransferAction::Retry(job) => match &fs {
                    Some(fs) => {
                        if let Some(new) = self.files.queue.retry(
                            job,
                            Arc::clone(fs),
                            &session.tasks,
                            Some(ctx.clone()),
                        ) {
                            self.files.owners.insert(new.id, id);
                        }
                    }
                    None => note = Some("Wait for the connection, then try again."),
                },
                TransferAction::Show(job) => {
                    if let Some(j) = jobs.iter().find(|j| j.id == job) {
                        show_in_folder(&j.spec);
                    }
                }
                TransferAction::ClearFinished => {
                    let owners = &self.files.owners;
                    self.files
                        .queue
                        .forget(|j| j.state().finished() && owners.get(&j.id) == Some(&id));
                }
            }
        }
        for action in later {
            let (what, scp) = match action {
                PanelAction::Download { path, scp } => (PickFor::DownloadTo { remote: path }, scp),
                PanelAction::Upload { folder, scp } => {
                    let Some((_, dir)) = &ready else { continue };
                    let to_dir = dir.clone();
                    let what = if folder {
                        PickFor::UploadFolder { to_dir }
                    } else {
                        PickFor::UploadFiles { to_dir }
                    };
                    (what, scp)
                }
                _ => continue,
            };
            self.files.open_pick(self.hwnd, &ctx, id, what, scp);
        }
        if let Some(dialog) = new_dialog
            && self.files.op.is_none()
        {
            self.files.op = Some(FileOpState {
                session: id,
                dialog,
                running: None,
            });
        }
        if let Some(remote) = edit_request
            && let Some(fs) = fs
        {
            self.edit_remote(&ctx, id, fs, remote);
        }
        if let Some(note) = note {
            self.inform(&ctx, note);
        }
    }

    /// The file operation dialog: runs what it asks for, shows the error, or closes and lists
    /// the folder again.
    fn file_op_dialog(&mut self, ctx: &egui::Context, theme: &Theme) {
        let Some(state) = self.files.op.as_mut() else {
            return;
        };
        if let Some(p) = state.running.as_mut() {
            let failed = match p.check() {
                Reply::Waiting => None,
                Reply::Ready(Ok(())) => {
                    let (session, dir) = (state.session, state.dialog.dir().to_owned());
                    self.files.op = None;
                    crate::terminal::widget::TerminalView::refocus(ctx, session);
                    self.relist(ctx, session, &dir);
                    return;
                }
                Reply::Ready(Err(e)) => Some(e.message),
                Reply::Gone => Some("The connection closed.".to_owned()),
            };
            if let Some(message) = failed {
                tracing::info!("file operation failed");
                state.running = None;
                state.dialog.busy = false;
                state.dialog.error = Some(message);
            }
        }
        match file_ops::show(ctx, &mut state.dialog, theme) {
            Outcome::Open => {}
            // An operation that started finishes (half a rename helps nobody).
            Outcome::Cancel if state.dialog.busy => {}
            Outcome::Cancel => {
                crate::terminal::widget::TerminalView::refocus(ctx, state.session);
                self.files.op = None;
            }
            Outcome::Run(op) => {
                let fs = self
                    .files
                    .sessions
                    .get(&state.session)
                    .and_then(|f| f.fs.clone());
                match (fs, tasks_of(&self.workspace, state.session)) {
                    (Some(fs), Some(tasks)) => {
                        state.dialog.busy = true;
                        state.dialog.error = None;
                        state.running = Some(runtime::request(
                            tasks,
                            "file-op",
                            Some(ctx.clone()),
                            async move { ops::apply(fs.as_ref(), &op).await },
                        ));
                    }
                    _ => state.dialog.error = Some("The connection closed.".into()),
                }
            }
        }
    }

    /// Lists `dir` again if `session`'s panel shows it.
    fn relist(&mut self, ctx: &egui::Context, session: SessionId, dir: &str) {
        let Some(tasks) = tasks_of(&self.workspace, session) else {
            return;
        };
        if let Some(fsess) = self.files.sessions.get_mut(&session)
            && fsess.browser.path == dir
            && fsess.fs.is_some()
        {
            fsess.list(tasks, ctx, dir.to_owned());
        }
    }

    /// Transfer upkeep, every frame (the panel may be hidden): forgets transfers of closed
    /// sessions, measures speeds, takes what a file dialog chose, and asks about existing files.
    pub(super) fn transfers_tick(&mut self, ctx: &egui::Context, theme: &Theme) {
        self.file_op_dialog(ctx, theme);
        if self.files.queue.jobs().is_empty() && self.files.pick.is_none() {
            return;
        }
        let live: HashSet<SessionId> = self
            .workspace
            .tabs()
            .iter()
            .flat_map(|t| t.panes.iter().map(|(_, p)| p.session.id))
            .collect();
        let owners = &self.files.owners;
        self.files
            .queue
            .forget(|j| owners.get(&j.id).is_none_or(|s| !live.contains(s)));
        let kept: HashSet<u64> = self.files.queue.jobs().iter().map(|j| j.id).collect();
        self.files.owners.retain(|id, _| kept.contains(id));
        self.files.speeds.retain(|id, _| kept.contains(id));
        self.files.ended.retain(|id| kept.contains(id));
        self.files.measure(Instant::now());
        self.transfer_picked(ctx);
        self.transfer_question(ctx, theme);
    }

    fn transfer_picked(&mut self, ctx: &egui::Context) {
        let Some(pick) = &self.files.pick else {
            return;
        };
        let paths = match pick.rx.try_recv() {
            Ok(paths) => paths,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Vec::new(),
        };
        let Some(pick) = self.files.pick.take() else {
            return;
        };
        if paths.is_empty() {
            return;
        }
        let fs = self.files.sessions.get(&pick.session).and_then(|f| {
            if pick.scp {
                // A one-off over SCP, on the same connection.
                let conn = f.connection.as_ref()?;
                Some(Arc::new(ScpFs::new(conn)) as Arc<dyn RemoteFs>)
            } else {
                f.fs.clone()
            }
        });
        let (Some(fs), Some(tasks)) = (fs, tasks_of(&self.workspace, pick.session)) else {
            self.inform(
                ctx,
                "The connection closed before the transfer could start.",
            );
            return;
        };
        match pick.what {
            PickFor::UploadFiles { to_dir } | PickFor::UploadFolder { to_dir } => {
                for local in paths {
                    let spec = Spec::Upload {
                        local,
                        to_dir: to_dir.clone(),
                    };
                    self.files.start(spec, &fs, pick.session, tasks, ctx);
                }
            }
            PickFor::DownloadTo { remote } => {
                let Some(dir) = paths.into_iter().next() else {
                    return;
                };
                self.files.download_dir = Some(dir.clone());
                let spec = Spec::Download {
                    remote,
                    to_dir: dir,
                };
                self.files.start(spec, &fs, pick.session, tasks, ctx);
            }
        }
    }

    /// "This file already exists": overwrite, skip, keep both, or cancel the transfer.
    fn transfer_question(&mut self, ctx: &egui::Context, theme: &Theme) {
        if self.files.question.is_none() {
            while let Some(conflict) = self.files.queue.next_question() {
                if conflict.reply.is_closed() {
                    // Its transfer was cancelled meanwhile.
                    continue;
                }
                let job = self
                    .files
                    .queue
                    .jobs()
                    .iter()
                    .find(|j| j.id == conflict.job);
                let (name, many) = job.map_or_else(Default::default, |j| {
                    (
                        j.spec.name(),
                        j.progress
                            .file_count
                            .load(std::sync::atomic::Ordering::Relaxed)
                            > 1,
                    )
                });
                self.files.question = Some(Question {
                    conflict,
                    name,
                    many,
                    all: false,
                });
                break;
            }
        }
        let Some(q) = self.files.question.as_mut() else {
            return;
        };
        if q.conflict.reply.is_closed() {
            self.files.question = None;
            ctx.request_repaint();
            return;
        }
        let path = q.conflict.path.as_str();
        let cut = path.rfind(['/', '\\']).map_or(0, |i| i + 1);
        let (dir, file) = path.split_at(cut);
        let mut decision: Option<Option<Choice>> = None;
        let shown = Dialog::new(
            "transfer-conflict",
            format!("\u{201c}{file}\u{201d} already exists"),
            theme,
        )
        .width(460.0)
        .subtitle(format!("in {dir}"))
        .icon(dialog::glyph(
            egui_phosphor::regular::COPY,
            theme.warning.color(),
            theme,
        ))
        .show(ctx, |ui, part| match part {
            Part::Body => {
                dialog::note(ui, format!("Transfer: {}", q.name), theme);
                if q.many {
                    dialog::toggle_row(
                        ui,
                        &mut q.all,
                        "Do the same for the other files of this transfer",
                        "",
                        theme,
                    );
                }
            }
            Part::Footer => {
                if dialog::button(
                    ui,
                    None,
                    "Cancel the transfer",
                    dialog::Kind::Normal,
                    true,
                    theme,
                )
                .clicked()
                {
                    decision = Some(None);
                }
                if dialog::button(ui, None, "Overwrite", dialog::Kind::Danger, true, theme)
                    .clicked()
                {
                    decision = Some(Some(Choice::Overwrite));
                }
                // Enter keeps both: nothing is lost. Escape skips this file.
                let a = dialog::actions(
                    ui,
                    Some("Skip"),
                    "Keep both",
                    dialog::Kind::Primary,
                    true,
                    theme,
                );
                if a.cancel {
                    decision = Some(Some(Choice::Skip));
                }
                if a.primary {
                    decision = Some(Some(Choice::Rename));
                }
            }
        });
        if shown.enter {
            decision = Some(Some(Choice::Rename));
        }
        if shown.close {
            decision = Some(Some(Choice::Skip));
        }
        if let Some(choice) = decision
            && let Some(q) = self.files.question.take()
        {
            let _ = q.conflict.reply.send(Answer { choice, all: q.all });
            ctx.request_repaint();
        }
    }

    /// The panel's width in `room` (the space beside the sidebar): what the user dragged it to,
    /// else about a third of the room, up to 420 px. At most half the room.
    pub(super) fn file_panel_width(&self, room: f32) -> f32 {
        let max = (room * 0.5).max(MIN_WIDTH);
        self.files
            .width
            .unwrap_or((room * 0.34).min(DEFAULT_WIDTH))
            .clamp(MIN_WIDTH, max)
    }

    /// The panel's left edge (the gap before it): dragging it resizes the panel.
    pub(super) fn file_panel_edge(&mut self, ui: &egui::Ui, edge: Rect, width: f32) {
        let resp = ui.interact(
            edge,
            egui::Id::unique("climinal-file-panel-edge"),
            egui::Sense::drag(),
        );
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if resp.dragged() {
            self.files.width = Some(width - resp.drag_delta().x);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_file_ops_name_their_dialog() {
        assert!(matches!(
            launch_dialog("new-folder", "/srv"),
            Some(Kind::NewFolder { dir, .. }) if dir == "/srv"
        ));
        assert!(matches!(
            launch_dialog("rename:/etc/hostname", "/srv"),
            Some(Kind::Rename { dir, old, name }) if dir == "/etc" && old == "hostname" && name == "hostname"
        ));
        assert!(matches!(
            launch_dialog("delete:logs/", "/srv"),
            Some(Kind::Delete { dir, name, is_dir: true }) if dir == "/srv" && name == "logs"
        ));
        assert!(launch_dialog("format-disk", "/srv").is_none());
    }
}
