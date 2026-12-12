//! The app's side of SSH keys: the key manager's actions, background key work, and which keys
//! a login tries.

use std::path::PathBuf;
use std::sync::{Arc, mpsc};

use eframe::egui;
use zeroize::Zeroizing;

use super::{App, FilePick, auth_options};
use crate::keys::catalog::{self, KeySource};
use crate::keys::generate::{self, Generated};
use crate::transport::ssh_auth::{AuthOptions, KeySpec};
use crate::ui::key_manager::{self, Action as KeyAction, GenerateRequest, KeyManager};
use crate::ui::theme::Theme;
use crate::vault::manager::Status as VaultStatus;

/// Slow key work, done off the UI thread.
pub(super) enum KeyJob {
    /// A key was generated into memory, to be stored in the vault.
    ForVault {
        name: String,
        result: Result<Generated, String>,
    },
    /// A key was generated and written to `~/.ssh`.
    ToFile(Result<PathBuf, String>),
    /// A key file was read, to be copied into the vault.
    Import(
        PathBuf,
        Result<(catalog::KeyInfo, Zeroizing<String>), String>,
    ),
}

impl App {
    /// The keys a login tries: `chosen` first (from the key picker), then the settings' or
    /// default key files, then the vault's keys while it is unlocked.
    pub(super) fn auth_for(&self, chosen: Option<&KeySource>) -> Result<AuthOptions, String> {
        let mut auth = auth_options(&self.settings);
        let vault = self.vault.as_ref().and_then(|v| v.vault());
        let vault_spec = |name: &str| {
            vault
                .and_then(|v| v.get(&catalog::vault_id(name)))
                .map(|text| KeySpec::Text {
                    label: catalog::vault_label(name),
                    text: Arc::new(Zeroizing::new(text.to_owned())),
                })
        };
        if let Some(v) = vault {
            let names: Vec<&str> = v
                .ids()
                .filter_map(|id| id.strip_prefix(catalog::VAULT_PREFIX))
                .collect();
            auth.keys.extend(names.into_iter().filter_map(vault_spec));
        }
        if let Some(source) = chosen {
            let first = match source {
                KeySource::File(path) => KeySpec::File(path.clone()),
                KeySource::Vault(name) => vault_spec(name)
                    .ok_or_else(|| format!("Unlock the vault to log in with the key {name}."))?,
            };
            auth.keys.retain(|k| !k.same(&first));
            auth.keys.insert(0, first);
        }
        Ok(auth)
    }

    pub(super) fn open_key_manager(&mut self, ctx: &egui::Context) {
        self.keys.rescan(ctx);
        self.key_manager = Some(KeyManager::default());
    }

    pub(super) fn key_manager_dialog(&mut self, ctx: &egui::Context, theme: &Theme) {
        let Some(state) = self.key_manager.as_mut() else {
            return;
        };
        let status = self.vault.as_ref().map(|v| v.status());
        let Some(action) = key_manager::show(ctx, state, &self.keys, status, theme) else {
            return;
        };
        self.key_action(ctx, action);
    }

    fn key_action(&mut self, ctx: &egui::Context, action: KeyAction) {
        match action {
            KeyAction::Close => self.key_manager = None,
            KeyAction::Rescan => self.keys.rescan(ctx),
            KeyAction::Import => self.pick_file(ctx, FilePick::ImportKey),
            KeyAction::Unlock => {
                let action = match self.vault.as_ref().map(|v| v.status()) {
                    Some(VaultStatus::Absent) => super::VaultAction::Setup,
                    _ => super::VaultAction::Unlock,
                };
                self.vault_action(ctx, action);
            }
            KeyAction::Generate(request) => self.generate_key(ctx, request),
            KeyAction::CopyPublic(text) => {
                ctx.copy_text(text);
                self.inform(
                    ctx,
                    "Public key copied. Add it to ~/.ssh/authorized_keys on the server.",
                );
            }
            KeyAction::ExportPublic { name, text } => {
                self.pick_file(ctx, FilePick::ExportPublicKey { name, text });
            }
            KeyAction::ShowInFolder(path) => show_in_folder(&path),
            KeyAction::Delete(name) => {
                let removed = self
                    .vault
                    .as_mut()
                    .and_then(|v| v.vault_mut())
                    .is_some_and(|v| v.remove(&catalog::vault_id(&name)));
                if let Some(km) = self.key_manager.as_mut() {
                    km.deleted();
                }
                if removed {
                    if self.quick_key == Some(KeySource::Vault(name.clone())) {
                        self.quick_key = None;
                    }
                    self.save_vault(ctx, format!("Deleted the key {name} from the vault"));
                }
            }
        }
    }

    /// Saves the vault in the background; `done` is the notice for when it is on its way.
    pub(super) fn save_vault(&mut self, ctx: &egui::Context, done: String) {
        let result = match self.vault.as_mut() {
            Some(v) => v.save(),
            None => return,
        };
        match result {
            Ok(()) => self.inform(ctx, done),
            Err(e) => self.notify(ctx, format!("Cannot save the vault: {e}")),
        }
    }

    fn generate_key(&mut self, ctx: &egui::Context, request: GenerateRequest) {
        if self.key_job.is_some() {
            return;
        }
        let GenerateRequest {
            kind,
            name,
            comment,
            passphrase,
            to_vault,
        } = request;
        let dir = crate::keys::ssh_dir();
        let work = move || {
            let result = generate::generate(kind, &comment, &passphrase);
            if to_vault {
                KeyJob::ForVault { name, result }
            } else {
                KeyJob::ToFile(result.and_then(|key| match dir {
                    Some(dir) => generate::write_files(&dir, &name, &key),
                    None => Err("There is no home folder for ~/.ssh.".into()),
                }))
            }
        };
        let what = match kind {
            generate::KeyKind::Ed25519 => "Generating an Ed25519 key…",
            generate::KeyKind::Rsa4096 => "Generating an RSA 4096 key (a few seconds)…",
        };
        if self.start_key_job(ctx, work)
            && let Some(km) = self.key_manager.as_mut()
        {
            km.working = Some(what.to_owned());
        }
    }

    /// Reads a picked key file in the background, to copy it into the vault.
    pub(super) fn import_key_file(&mut self, ctx: &egui::Context, path: PathBuf) {
        if self.key_job.is_some() {
            return;
        }
        let work = move || {
            let result = catalog::read_file(&path).map_err(|e| e.to_string());
            KeyJob::Import(path, result)
        };
        if self.start_key_job(ctx, work)
            && let Some(km) = self.key_manager.as_mut()
        {
            km.working = Some("Reading the key…".to_owned());
        }
    }

    fn start_key_job(
        &mut self,
        ctx: &egui::Context,
        work: impl FnOnce() -> KeyJob + Send + 'static,
    ) -> bool {
        let (tx, rx) = mpsc::channel();
        let repaint = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("key job".into())
            .spawn(move || {
                let _ = tx.send(work());
                repaint.request_repaint();
            });
        match spawned {
            Ok(_) => {
                self.key_job = Some(rx);
                true
            }
            Err(e) => {
                self.notify(ctx, format!("Cannot start: {e}"));
                false
            }
        }
    }

    /// Keeps the key list current and collects finished key work. Every frame.
    pub(super) fn key_events(&mut self, ctx: &egui::Context) {
        self.keys.poll();
        let status = self.vault.as_ref().map(|v| v.status());
        self.keys.sync_vault(
            self.vault.as_ref().and_then(|v| v.vault()),
            status == Some(VaultStatus::Unlocked),
        );
        let Some(rx) = &self.key_job else {
            return;
        };
        let job = match rx.try_recv() {
            Ok(job) => job,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.key_job = None;
                self.key_failed(ctx, "The key task stopped.".into());
                return;
            }
        };
        self.key_job = None;
        match job {
            KeyJob::ToFile(Ok(path)) => {
                self.keys.rescan(ctx);
                self.quick_key = Some(KeySource::File(path.clone()));
                if let Some(km) = self.key_manager.as_mut() {
                    km.generated();
                }
                self.inform(
                    ctx,
                    format!(
                        "Generated {} and its .pub. Add the public key to ~/.ssh/authorized_keys on the server.",
                        path.display()
                    ),
                );
            }
            KeyJob::ToFile(Err(e)) | KeyJob::ForVault { result: Err(e), .. } => {
                self.key_failed(ctx, e);
            }
            KeyJob::ForVault {
                name,
                result: Ok(key),
            } => {
                let Some(vault) = self.vault.as_mut().and_then(|v| v.vault_mut()) else {
                    self.key_failed(
                        ctx,
                        "The vault was locked, so the new key was not kept.".into(),
                    );
                    return;
                };
                let name =
                    catalog::unique_name(&name, |n| vault.get(&catalog::vault_id(n)).is_some());
                vault.put(&catalog::vault_id(&name), key.private);
                self.quick_key = Some(KeySource::Vault(name.clone()));
                if let Some(km) = self.key_manager.as_mut() {
                    km.generated();
                }
                self.save_vault(
                    ctx,
                    format!(
                        "Generated {name} in the vault. Copy its public key into ~/.ssh/authorized_keys on the server."
                    ),
                );
            }
            KeyJob::Import(path, Err(e)) => {
                self.key_failed(ctx, format!("Cannot import {}: {e}", path.display()));
            }
            KeyJob::Import(path, Ok((info, text))) => self.store_imported(ctx, &path, &info, text),
        }
    }

    fn store_imported(
        &mut self,
        ctx: &egui::Context,
        path: &std::path::Path,
        info: &catalog::KeyInfo,
        text: Zeroizing<String>,
    ) {
        if let Some(km) = self.key_manager.as_mut() {
            km.working = None;
        }
        if let Some(same) = info.fingerprint.as_ref().and_then(|fp| {
            self.keys.keys().find(|k| {
                matches!(k.source, KeySource::Vault(_)) && k.fingerprint.as_ref() == Some(fp)
            })
        }) {
            let msg = format!("This key is in the vault already, as {}.", same.name());
            self.key_failed(ctx, msg);
            return;
        }
        let Some(vault) = self.vault.as_mut().and_then(|v| v.vault_mut()) else {
            self.key_failed(ctx, "Unlock the vault to import keys into it.".into());
            return;
        };
        let base = catalog::name_from_file(path);
        let name = catalog::unique_name(&base, |n| vault.get(&catalog::vault_id(n)).is_some());
        vault.put(&catalog::vault_id(&name), text);
        tracing::info!(key = %name, kind = %info.kind(), "key imported into the vault");
        self.save_vault(
            ctx,
            format!(
                "Imported {} into the vault as {name}. The original file was left where it is.",
                path.display()
            ),
        );
    }

    fn key_failed(&mut self, ctx: &egui::Context, msg: String) {
        match self.key_manager.as_mut() {
            Some(km) => {
                km.working = None;
                km.error = Some(msg);
            }
            None => self.notify(ctx, msg),
        }
    }
}

/// Opens Explorer with the file selected.
fn show_in_folder(path: &std::path::Path) {
    use std::os::windows::process::CommandExt;
    let spawned = std::process::Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{}\"", path.display()))
        .spawn();
    if let Err(e) = spawned {
        tracing::warn!("cannot open Explorer: {e}");
    }
}
