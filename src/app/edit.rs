//! Editing remote files (T8.7), the app side: each edit gets its own temp folder
//! (`%TEMP%\climinal-edit\<pid>-<n>`), runs [`crate::transfer::edit::edit`] in the session's
//! task scope, and reports saves and errors as notifications. The folder goes when the session
//! closes or the app exits; folders a crash left behind are swept at start-up once they are two
//! days old.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use eframe::egui;
use tokio_util::sync::CancellationToken;

use super::App;
use crate::terminal::SessionId;
use crate::transfer::RemoteFs;
use crate::transfer::edit::{self, EditEvent, Opener};

/// Leftovers older than this are removed at start-up.
const STALE: Duration = Duration::from_secs(2 * 24 * 3600);

pub(super) struct Edits {
    jobs: Vec<EditJob>,
    next: u64,
    tx: mpsc::Sender<(u64, EditEvent)>,
    rx: mpsc::Receiver<(u64, EditEvent)>,
    root: PathBuf,
}

struct EditJob {
    id: u64,
    session: SessionId,
    name: String,
    dir: PathBuf,
    cancel: CancellationToken,
}

impl Edits {
    pub(super) fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            jobs: Vec::new(),
            next: 1,
            tx,
            rx,
            root: std::env::temp_dir().join("climinal-edit"),
        }
    }

    /// Removes what a crashed run left behind (in the background).
    pub(super) fn sweep_stale(&self) {
        let root = self.root.clone();
        let _ = std::thread::Builder::new()
            .name("edit sweep".into())
            .spawn(move || sweep(&root, STALE));
    }

    /// Stops every edit and removes its files (on exit: it may wait a moment).
    pub(super) fn remove_all(&mut self) {
        for job in self.jobs.drain(..) {
            job.cancel.cancel();
            let _ = std::fs::remove_dir_all(&job.dir);
        }
        // The shared folder too, once nothing (of another climinal) is left in it.
        let _ = std::fs::remove_dir(&self.root);
    }
}

/// Removes the folders in `root` not touched for `age`.
fn sweep(root: &Path, age: Duration) {
    let Ok(dirs) = std::fs::read_dir(root) else {
        return;
    };
    for dir in dirs.flatten() {
        let old = dir
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|e| e > age);
        if old {
            let _ = std::fs::remove_dir_all(dir.path());
        }
    }
}

/// `"C:\Program Files\Notepad++\notepad++.exe" -multiInst {file}` → its parts; quotes group.
pub fn split_command_line(line: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let (mut quoted, mut any) = (false, false);
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    parts.push(std::mem::take(&mut current));
                    any = false;
                }
            }
            c => {
                current.push(c);
                any = true;
            }
        }
    }
    if any {
        parts.push(current);
    }
    parts
}

/// The editor's program and arguments for `file`: `{file}` is replaced, else the file goes last.
pub fn editor_command(editor: &str, file: &Path) -> Option<(String, Vec<String>)> {
    let mut parts = split_command_line(editor);
    if parts.is_empty() {
        return None;
    }
    let program = parts.remove(0);
    let path = file.display().to_string();
    let mut placed = false;
    for p in &mut parts {
        if p.contains("{file}") {
            *p = p.replace("{file}", &path);
            placed = true;
        }
    }
    if !placed {
        parts.push(path);
    }
    Some((program, parts))
}

/// Opens `file` in `editor` (a command line), or with Windows' app for its type; a type with no
/// app opens in Notepad.
pub(super) fn open_in_editor(editor: &str, file: &Path) -> Result<(), String> {
    if let Some((program, args)) = editor_command(editor, file) {
        return std::process::Command::new(&program)
            .args(args)
            .spawn()
            .map(drop)
            .map_err(|e| format!("{program}: {e}"));
    }
    match shell_open(file) {
        Ok(()) => Ok(()),
        Err(NoApp) => std::process::Command::new("notepad.exe")
            .arg(file)
            .spawn()
            .map(drop)
            .map_err(|e| format!("Notepad: {e}")),
    }
}

/// Windows has no app for the file's type (or couldn't start it).
struct NoApp;

/// The type of `file` as Windows looks it up: `.conf`, or `.` for a name without one.
fn type_of(file: &Path) -> String {
    match file.extension() {
        Some(ext) => format!(".{}", ext.to_string_lossy()),
        None => ".".to_owned(),
    }
}

/// Whether Windows has an app of its own for `file`'s type. An unknown type (`motd`, `.conf`,
/// `.sh` on most PCs) still "opens": in the "How do you want to open this file?" picker, and
/// `ShellExecuteW` reports success, so the question has to be asked first.
#[allow(unsafe_code)]
fn has_app(file: &Path) -> bool {
    use windows_sys::Win32::UI::Shell::{
        ASSOCF_INIT_IGNOREUNKNOWN, ASSOCF_NOTRUNCATE, ASSOCSTR_EXECUTABLE, AssocQueryStringW,
    };
    let kind: Vec<u16> = type_of(file).encode_utf16().chain([0]).collect();
    let verb: Vec<u16> = "open".encode_utf16().chain([0]).collect();
    let mut exe = vec![0u16; 1024];
    let mut len = exe.len() as u32;
    // SAFETY: the inputs are NUL-terminated and outlive the call; `exe` holds `len` characters.
    let hr = unsafe {
        AssocQueryStringW(
            ASSOCF_INIT_IGNOREUNKNOWN | ASSOCF_NOTRUNCATE,
            ASSOCSTR_EXECUTABLE,
            kind.as_ptr(),
            verb.as_ptr(),
            exe.as_mut_ptr(),
            &mut len,
        )
    };
    if hr != 0 {
        return false;
    }
    let end = exe.iter().position(|&c| c == 0).unwrap_or(exe.len());
    !is_picker(&String::from_utf16_lossy(&exe[..end]))
}

/// Windows' app picker, which some PCs register as the app for unknown types.
fn is_picker(exe: &str) -> bool {
    Path::new(exe)
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("OpenWith.exe"))
}

#[allow(unsafe_code)]
fn shell_open(file: &Path) -> Result<(), NoApp> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    if !has_app(file) {
        tracing::info!(kind = %type_of(file), "no app for the file type");
        return Err(NoApp);
    }
    let wide: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
    let verb: Vec<u16> = "open".encode_utf16().chain([0]).collect();
    // SAFETY: both strings are NUL-terminated and outlive the call; the rest may be null.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            wide.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // Above 32 is success; anything else (no association first of all): Notepad instead.
    if result as isize > 32 {
        Ok(())
    } else {
        tracing::info!(code = result as isize, "no app for the file type");
        Err(NoApp)
    }
}

impl App {
    /// Starts editing `remote` of `session`'s server.
    pub(super) fn edit_remote(
        &mut self,
        ctx: &egui::Context,
        session: SessionId,
        fs: Arc<dyn RemoteFs>,
        remote: String,
    ) {
        let Some(tasks) = self
            .workspace
            .tabs()
            .iter()
            .flat_map(|t| t.panes.iter().map(|(_, p)| &p.session))
            .find(|s| s.id == session)
            .map(|s| &s.tasks)
        else {
            return;
        };
        let edits = &mut self.edits;
        let id = edits.next;
        edits.next += 1;
        let name = remote.rsplit('/').next().unwrap_or(&remote).to_owned();
        let dir = edits.root.join(format!("{}-{id}", std::process::id()));
        let local = dir.join(edit::windows_name(&name));
        let cancel = tasks.token();
        let editor = self.settings.editor.clone();
        let open: Opener = Box::new(move |file: &Path| open_in_editor(&editor, file));
        let tx = edits.tx.clone();
        let repaint = ctx.clone();
        let events: edit::Events = Arc::new(move |event| {
            let _ = tx.send((id, event));
            repaint.request_repaint();
        });
        tasks.spawn(
            "edit-remote",
            edit::edit(fs, remote, local, open, events, cancel.clone(), edit::POLL),
        );
        tracing::info!(id, "editing a remote file");
        edits.jobs.push(EditJob {
            id,
            session,
            name: name.clone(),
            dir,
            cancel,
        });
        self.inform(ctx, format!("Opening {name}\u{2026}"));
    }

    /// Saves and errors become notifications; edits of closed sessions stop and their files go.
    pub(super) fn edits_tick(&mut self, ctx: &egui::Context) {
        if self.edits.jobs.is_empty() {
            return;
        }
        while let Ok((id, event)) = self.edits.rx.try_recv() {
            let Some(job) = self.edits.jobs.iter().find(|j| j.id == id) else {
                continue;
            };
            let name = job.name.clone();
            match event {
                EditEvent::Opened => {
                    self.inform(ctx, format!("Editing {name}: each save goes to the server"))
                }
                EditEvent::Saved => self.inform(ctx, format!("Saved {name} to the server")),
                EditEvent::Failed(message) => self.notify(ctx, message),
            }
        }
        let live: std::collections::HashSet<SessionId> = self
            .workspace
            .tabs()
            .iter()
            .flat_map(|t| t.panes.iter().map(|(_, p)| p.session.id))
            .collect();
        let (gone, kept): (Vec<_>, Vec<_>) = self
            .edits
            .jobs
            .drain(..)
            .partition(|j| !live.contains(&j.session));
        self.edits.jobs = kept;
        if !gone.is_empty() {
            let root = self.edits.root.clone();
            let dirs: Vec<PathBuf> = gone
                .into_iter()
                .map(|j| {
                    j.cancel.cancel();
                    j.dir
                })
                .collect();
            tracing::info!(count = dirs.len(), "session closed: removing edited files");
            // Off the UI thread; a moment's wait lets the watcher let go of the file.
            let _ = std::thread::Builder::new()
                .name("edit cleanup".into())
                .spawn(move || {
                    std::thread::sleep(Duration::from_millis(300));
                    for dir in dirs {
                        let _ = std::fs::remove_dir_all(dir);
                    }
                    let _ = std::fs::remove_dir(root);
                });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_command_lines_split_and_take_the_file() {
        let file = Path::new(r"C:\Temp\climinal-edit\1-1\motd");
        assert_eq!(
            editor_command(
                r#""C:\Program Files\Notepad++\notepad++.exe" -multiInst"#,
                file
            ),
            Some((
                r"C:\Program Files\Notepad++\notepad++.exe".to_owned(),
                vec!["-multiInst".to_owned(), file.display().to_string()]
            ))
        );
        assert_eq!(
            editor_command(r#"code --wait "{file}""#, file),
            Some((
                "code".to_owned(),
                vec!["--wait".to_owned(), file.display().to_string()]
            ))
        );
        assert_eq!(editor_command("   ", file), None);
        assert_eq!(split_command_line(r#"a "" b"#), ["a", "", "b"]);
    }

    #[test]
    fn unknown_types_have_no_app_so_they_open_in_notepad() {
        assert_eq!(type_of(Path::new(r"C:\t\motd")), ".");
        assert_eq!(type_of(Path::new(r"C:\t\nginx.conf")), ".conf");
        // Windows would show its app picker for these; Notepad is used instead.
        assert!(!has_app(Path::new(r"C:\t\motd")));
        assert!(!has_app(Path::new(r"C:\t\x.climinal-no-such-type")));
        assert!(is_picker(r"C:\WINDOWS\system32\OpenWith.exe"));
        assert!(!is_picker(r"C:\Windows\notepad.exe"));
    }

    #[test]
    fn old_leftovers_are_swept_and_new_ones_kept() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("1-1")).unwrap();
        std::fs::write(root.path().join("1-1").join("f"), "x").unwrap();
        sweep(root.path(), Duration::from_secs(3600));
        assert!(root.path().join("1-1").exists(), "recent: kept");
        sweep(root.path(), Duration::ZERO);
        assert!(!root.path().join("1-1").exists(), "old: removed");
    }
}
