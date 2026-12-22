//! The app's vault: absent, locked or unlocked, with the slow work (key derivation, ~1 s) on a
//! background thread so the UI never waits. Also the unlock back-off and the idle auto-lock.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use super::hello::{self, Signer, WindowsHello};
use super::{KdfParams, Seal, Vault, VaultError};

/// How long one unlock should take on this PC when a vault is created.
const KDF_TARGET: Duration = Duration::from_secs(1);
/// The longest wait after failed unlocks.
const MAX_BACKOFF: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// No vault file (nothing was ever saved).
    Absent,
    Locked,
    Unlocked,
}

/// Background work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Job {
    Create,
    Unlock,
    ChangePassword,
    Import,
    /// Writing the vault after a change (the vault stays usable meanwhile).
    Save,
    /// Unlocking with Windows Hello (T11.7): the prompt, then the open.
    UnlockHello,
    /// Setting Windows Hello up for the vault (the vault stays usable meanwhile).
    EnableHello,
}

/// A finished job, for the UI to react to (close the dialog, or show the error in it).
#[derive(Debug)]
pub enum Done {
    Ok(Job),
    Failed(Job, VaultError),
}

enum Outcome {
    /// Create, unlock, import.
    Opened(Result<Vault, VaultError>),
    /// Change password: the vault comes back either way.
    Changed(Box<Vault>, Result<(), VaultError>),
    Saved(Result<(), VaultError>),
    /// Enable Hello.
    Hello(Result<(), VaultError>),
}

pub struct VaultManager {
    path: PathBuf,
    seal: Seal,
    vault: Option<Vault>,
    exists: bool,
    job: Option<(Job, mpsc::Receiver<Outcome>)>,
    /// Lock as soon as the running job hands the vault back.
    lock_after_job: bool,
    /// A save asked for while another job ran: the encrypted file, written after it.
    pending_save: Option<Vec<u8>>,
    failures: u32,
    retry_at: Option<Instant>,
    last_activity: Instant,
    idle_timeout: Option<Duration>,
    repaint: Option<eframe::egui::Context>,
    /// Windows Hello (or a stand-in under test).
    hello: Arc<dyn Signer>,
    /// Whether Hello is set up on this PC; asked once, on a thread, at start.
    hello_support: Arc<OnceLock<bool>>,
    /// `vault.hello` exists: Hello can unlock this vault.
    hello_file: bool,
    /// Test hook: KDF settings for new vaults instead of calibrating.
    #[cfg(test)]
    fixed_kdf: Option<KdfParams>,
}

impl VaultManager {
    pub fn new(path: PathBuf, seal: Seal) -> Self {
        let exists = path.is_file();
        let hello_file = hello::path_for(&path).is_file();
        let hello: Arc<dyn Signer> = Arc::new(WindowsHello);
        let hello_support = Arc::new(OnceLock::new());
        // Asking Windows takes a WinRT call: not on the UI thread.
        let (signer, support) = (Arc::clone(&hello), Arc::clone(&hello_support));
        let probe = std::thread::Builder::new()
            .name("hello probe".into())
            .spawn(move || {
                let _ = support.set(signer.available());
            });
        if let Err(e) = probe {
            tracing::debug!("cannot ask about Windows Hello: {e}");
        }
        Self {
            path,
            seal,
            vault: None,
            exists,
            job: None,
            lock_after_job: false,
            pending_save: None,
            failures: 0,
            retry_at: None,
            last_activity: Instant::now(),
            idle_timeout: None,
            repaint: None,
            hello,
            hello_support,
            hello_file,
            #[cfg(test)]
            fixed_kdf: None,
        }
    }

    /// Stands in for Windows Hello (tests).
    #[cfg(test)]
    pub fn set_signer(&mut self, signer: Arc<dyn Signer>) {
        self.hello_support = Arc::new(OnceLock::from(signer.available()));
        self.hello = signer;
    }

    /// Windows Hello is set up on this PC (`false` until the probe answered).
    pub fn hello_supported(&self) -> bool {
        self.hello_support.get().copied().unwrap_or(false)
    }

    /// Windows Hello can unlock this vault (`vault.hello` exists).
    pub fn hello_enrolled(&self) -> bool {
        self.hello_file
    }

    fn hello_path(&self) -> PathBuf {
        hello::path_for(&self.path)
    }

    /// Unlocks through the Windows Hello prompt. Not held back by the password back-off:
    /// nothing can be guessed this way.
    pub fn unlock_with_hello(&mut self) {
        if !self.hello_file {
            return;
        }
        let (path, seal, file) = (self.path.clone(), self.seal, self.hello_path());
        let signer = Arc::clone(&self.hello);
        self.start(Job::UnlockHello, move || {
            let opened = hello::unwrap(&file, signer.as_ref())
                .map_err(VaultError::from)
                .and_then(|dek| Vault::open_with_dek(&path, seal, &dek));
            Outcome::Opened(opened)
        });
    }

    /// Lets Windows Hello unlock this vault from now on (asks Hello once, now). The vault must
    /// be unlocked: that is what proves the master password was known.
    pub fn enable_hello(&mut self) {
        if self.job.is_some() {
            return;
        }
        let Some(vault) = &self.vault else {
            return;
        };
        let dek = Zeroizing::new(*vault.dek());
        let file = self.hello_path();
        let signer = Arc::clone(&self.hello);
        self.start(Job::EnableHello, move || {
            Outcome::Hello(hello::enrol(&file, &dek, signer.as_ref()).map_err(VaultError::from))
        });
    }

    /// Windows Hello no longer unlocks this vault (`vault.hello` is deleted).
    pub fn disable_hello(&mut self) -> Result<(), VaultError> {
        hello::forget(&self.hello_path())
            .map_err(|e| VaultError::Io(format!("Cannot remove vault.hello: {e}")))?;
        self.hello_file = false;
        Ok(())
    }

    /// Repaint this context when a job finishes.
    pub fn set_repaint(&mut self, ctx: eframe::egui::Context) {
        self.repaint = Some(ctx);
    }

    /// Lock after this long without input (`None` = never).
    pub fn set_idle_timeout(&mut self, timeout: Option<Duration>) {
        self.idle_timeout = timeout;
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn seal(&self) -> Seal {
        self.seal
    }

    pub fn status(&self) -> Status {
        if self.vault.is_some()
            || self
                .job
                .as_ref()
                .is_some_and(|(j, _)| *j == Job::ChangePassword)
        {
            Status::Unlocked
        } else if self.exists {
            Status::Locked
        } else {
            Status::Absent
        }
    }

    pub fn busy(&self) -> Option<Job> {
        self.job.as_ref().map(|(j, _)| *j)
    }

    /// The unlocked vault.
    pub fn vault(&self) -> Option<&Vault> {
        self.vault.as_ref()
    }

    pub fn vault_mut(&mut self) -> Option<&mut Vault> {
        self.vault.as_mut()
    }

    /// How long until the next unlock attempt is allowed (after failures).
    pub fn retry_in(&self, now: Instant) -> Option<Duration> {
        self.retry_at
            .and_then(|at| at.checked_duration_since(now))
            .filter(|d| !d.is_zero())
    }

    /// Wipes the key and all secrets from memory.
    pub fn lock(&mut self) {
        if self.vault.take().is_some() {
            tracing::info!("vault locked");
        }
        if self.busy() == Some(Job::ChangePassword) {
            self.lock_after_job = true;
        }
    }

    /// The user did something: restarts the idle timer.
    pub fn touch(&mut self, now: Instant) {
        self.last_activity = now;
    }

    /// Locks after the idle timeout. Returns how long until it would, so the caller can wake
    /// up in time even when nothing else happens.
    pub fn tick(&mut self, now: Instant) -> Option<Duration> {
        let timeout = self.idle_timeout?;
        self.vault.as_ref()?;
        let idle = now.saturating_duration_since(self.last_activity);
        if idle >= timeout {
            tracing::info!(minutes = timeout.as_secs() / 60, "vault idle, locking");
            self.lock();
            None
        } else {
            Some(timeout - idle)
        }
    }

    /// Creates the vault (calibrates the key derivation first, a few seconds).
    pub fn create(&mut self, password: Zeroizing<String>) {
        let (path, seal) = (self.path.clone(), self.seal);
        let fixed = self.fixed_kdf();
        self.start(Job::Create, move || {
            let kdf = fixed.unwrap_or_else(|| {
                let (kdf, took) = super::calibrate(KDF_TARGET);
                tracing::info!(
                    ?kdf,
                    ms = took.as_millis() as u64,
                    "vault key derivation calibrated"
                );
                kdf
            });
            Outcome::Opened(Vault::create(&path, seal, &password, kdf))
        });
    }

    /// KDF settings to use instead of calibrating (tests only).
    #[cfg(test)]
    fn fixed_kdf(&self) -> Option<KdfParams> {
        self.fixed_kdf
    }

    #[cfg(not(test))]
    fn fixed_kdf(&self) -> Option<KdfParams> {
        None
    }

    /// Unlocks; refused (no-op) while a failed attempt's delay runs.
    pub fn unlock(&mut self, password: Zeroizing<String>) {
        if self.retry_in(Instant::now()).is_some() {
            return;
        }
        let (path, seal) = (self.path.clone(), self.seal);
        self.start(Job::Unlock, move || {
            Outcome::Opened(Vault::open(&path, seal, &password))
        });
    }

    /// Changes the master password, keeping the key derivation settings.
    pub fn change_password(&mut self, current: Zeroizing<String>, new: Zeroizing<String>) {
        if self.job.is_some() {
            return;
        }
        let Some(mut vault) = self.vault.take() else {
            return;
        };
        self.start(Job::ChangePassword, move || {
            let kdf = vault.kdf();
            let result = vault.change_password_checked(&current, &new, kdf);
            Outcome::Changed(Box::new(vault), result)
        });
    }

    /// Replaces the vault with an exported backup.
    pub fn import(&mut self, backup: PathBuf, password: Zeroizing<String>) {
        if self.job.is_some() {
            return;
        }
        self.pending_save = None;
        let (path, seal) = (self.path.clone(), self.seal);
        self.lock();
        // The backup has its own data key: Hello's wrapped copy of the old one is no use.
        if let Err(e) = self.disable_hello() {
            tracing::warn!("{e}");
        }
        self.start(Job::Import, move || {
            Outcome::Opened(Vault::import_backup(&backup, &password, &path, seal))
        });
    }

    /// Writes the unlocked vault to disk in the background (encrypted here, so locking right
    /// after is fine). Errors come from [`VaultManager::poll`] as `Done::Failed(Job::Save, _)`,
    /// except encryption errors, returned at once.
    pub fn save(&mut self) -> Result<(), VaultError> {
        let Some(vault) = &self.vault else {
            return Err(VaultError::CouldNotUnlock);
        };
        let bytes = vault.sealed()?;
        if self.job.is_some() {
            self.pending_save = Some(bytes);
        } else {
            self.start_save(bytes);
        }
        Ok(())
    }

    fn start_save(&mut self, bytes: Vec<u8>) {
        let path = self.path.clone();
        self.start(Job::Save, move || {
            Outcome::Saved(super::write_sealed(&path, &bytes))
        });
    }

    /// Writes a password-only backup (no key derivation, so it runs right away).
    pub fn export(&self, dest: &Path) -> Result<(), VaultError> {
        match &self.vault {
            Some(v) => v.export_backup(dest),
            None => Err(VaultError::CouldNotUnlock),
        }
    }

    /// Deletes the vault and its backup copy. Bookmarks are not touched.
    pub fn reset(&mut self) -> Result<(), VaultError> {
        if self.job.is_some() {
            return Err(VaultError::Io(
                "The vault is busy; try again in a moment.".into(),
            ));
        }
        self.pending_save = None;
        self.vault = None;
        for file in [
            self.path.clone(),
            super::backup_path(&self.path),
            self.hello_path(),
        ] {
            match std::fs::remove_file(&file) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(VaultError::Io(format!(
                        "Cannot delete {}: {e}",
                        file.display()
                    )));
                }
            }
        }
        self.exists = false;
        self.hello_file = false;
        self.failures = 0;
        self.retry_at = None;
        tracing::info!("vault reset");
        Ok(())
    }

    fn start(&mut self, job: Job, work: impl FnOnce() -> Outcome + Send + 'static) {
        if self.job.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let repaint = self.repaint.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("vault {job:?}"))
            .spawn(move || {
                let _ = tx.send(work());
                if let Some(ctx) = repaint {
                    ctx.request_repaint();
                }
            });
        match spawned {
            Ok(_) => self.job = Some((job, rx)),
            Err(e) => tracing::error!("cannot start the vault thread: {e}"),
        }
    }

    /// Collects a finished job. Call every frame.
    pub fn poll(&mut self) -> Option<Done> {
        let (job, rx) = self.job.as_ref()?;
        let job = *job;
        let outcome = match rx.try_recv() {
            Ok(o) => o,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.job = None;
                return Some(Done::Failed(
                    job,
                    VaultError::Io("The vault task stopped".into()),
                ));
            }
        };
        self.job = None;
        let result = match outcome {
            Outcome::Opened(Ok(vault)) => {
                self.vault = Some(vault);
                self.exists = true;
                Ok(())
            }
            Outcome::Opened(Err(e)) => Err(e),
            Outcome::Changed(vault, result) => {
                if !std::mem::take(&mut self.lock_after_job) {
                    self.vault = Some(*vault);
                }
                result
            }
            Outcome::Saved(result) => result,
            Outcome::Hello(result) => {
                if result.is_ok() {
                    self.hello_file = true;
                }
                result
            }
        };
        if let Some(bytes) = self.pending_save.take() {
            self.start_save(bytes);
        }
        self.last_activity = Instant::now();
        Some(match result {
            Ok(()) => {
                if matches!(job, Job::Unlock | Job::UnlockHello) {
                    self.failures = 0;
                    self.retry_at = None;
                }
                tracing::info!(?job, "vault job done");
                Done::Ok(job)
            }
            Err(e) => {
                if job == Job::Unlock && matches!(e, VaultError::CouldNotUnlock) {
                    self.failures += 1;
                    let wait = backoff(self.failures);
                    self.retry_at = Some(Instant::now() + wait);
                    tracing::info!(
                        failures = self.failures,
                        wait_s = wait.as_secs(),
                        "vault unlock failed"
                    );
                } else {
                    tracing::warn!(?job, "vault job failed: {e}");
                }
                Done::Failed(job, e)
            }
        })
    }
}

/// 1 s, 2 s, 4 s … up to 30 s after the n-th failure in a row.
pub fn backoff(failures: u32) -> Duration {
    let secs = 1u64
        .checked_shl(failures.saturating_sub(1))
        .unwrap_or(u64::MAX);
    Duration::from_secs(secs).min(MAX_BACKOFF)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KDF: KdfParams = KdfParams {
        m_kib: 8 * 1024,
        t: 1,
        p: 1,
    };

    fn wait(m: &mut VaultManager) -> Done {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(done) = m.poll() {
                return done;
            }
            assert!(Instant::now() < deadline, "job never finished");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn pw(s: &str) -> Zeroizing<String> {
        Zeroizing::new(s.to_owned())
    }

    fn manager(dir: &Path) -> VaultManager {
        let mut m = VaultManager::new(dir.join("vault.bin"), Seal::Dpapi);
        m.fixed_kdf = Some(KDF);
        m
    }

    #[test]
    fn windows_hello_unlocks_after_a_restart_and_cancelling_falls_back() {
        use super::super::hello::{HelloError, testing::FakeHello};
        let dir = tempfile::tempdir().unwrap();
        let hello = Arc::new(FakeHello::device(1));
        let mut m = manager(dir.path());
        m.set_signer(hello.clone());
        assert!(m.hello_supported());
        assert!(!m.hello_enrolled());
        m.create(pw("pw"));
        assert!(matches!(wait(&mut m), Done::Ok(Job::Create)));
        m.vault_mut().unwrap().put("a", pw("secret"));
        m.save().unwrap();
        assert!(matches!(wait(&mut m), Done::Ok(Job::Save)));
        // Enabling asks Hello once; the vault stays unlocked meanwhile.
        m.enable_hello();
        assert_eq!(m.status(), Status::Unlocked);
        assert!(matches!(wait(&mut m), Done::Ok(Job::EnableHello)));
        assert!(m.hello_enrolled());
        assert!(dir.path().join("vault.hello").is_file());
        m.lock();
        assert_eq!(m.status(), Status::Locked);

        // "After a restart": a new manager over the same files.
        let mut again = manager(dir.path());
        again.set_signer(hello.clone());
        assert!(again.hello_enrolled());
        // Cancelling the prompt leaves the vault locked, with no back-off.
        *hello.cancel.lock().unwrap() = true;
        again.unlock_with_hello();
        match wait(&mut again) {
            Done::Failed(Job::UnlockHello, VaultError::Hello(HelloError::Cancelled)) => {}
            other => panic!("{other:?}"),
        }
        assert_eq!(again.status(), Status::Locked);
        assert_eq!(again.retry_in(Instant::now()), None);
        *hello.cancel.lock().unwrap() = false;
        again.unlock_with_hello();
        assert!(matches!(wait(&mut again), Done::Ok(Job::UnlockHello)));
        assert_eq!(again.vault().unwrap().get("a"), Some("secret"));
        // The password still works, and changing it keeps Hello working.
        again.change_password(pw("pw"), pw("pw2"));
        assert!(matches!(wait(&mut again), Done::Ok(Job::ChangePassword)));
        again.lock();
        again.unlock_with_hello();
        assert!(matches!(wait(&mut again), Done::Ok(Job::UnlockHello)));

        // Another PC: its Hello key gives nothing; the file alone is useless.
        let mut other = manager(dir.path());
        other.set_signer(Arc::new(FakeHello::device(2)));
        other.unlock_with_hello();
        match wait(&mut other) {
            Done::Failed(Job::UnlockHello, VaultError::Hello(HelloError::CannotOpen)) => {}
            other => panic!("{other:?}"),
        }
        assert_eq!(other.status(), Status::Locked);

        // Turning it off removes the file; a reset would too.
        again.disable_hello().unwrap();
        assert!(!again.hello_enrolled());
        assert!(!dir.path().join("vault.hello").exists());
        again.unlock_with_hello();
        assert!(again.busy().is_none(), "nothing to unlock with");
    }

    #[test]
    fn backoff_doubles_up_to_30_s() {
        let secs: Vec<u64> = (1..=7).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 8, 16, 30, 30]);
        assert_eq!(backoff(1000), MAX_BACKOFF);
    }

    /// Saves run in the background without taking the vault away; one asked for while
    /// another runs is written after it, and locking meanwhile loses nothing.
    #[test]
    fn background_saves() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = manager(dir.path());
        m.create(pw("first master password"));
        assert!(matches!(wait(&mut m), Done::Ok(Job::Create)));

        m.vault_mut().unwrap().put("a", pw("one"));
        m.save().unwrap();
        assert_eq!(m.busy(), Some(Job::Save));
        assert_eq!(m.status(), Status::Unlocked);
        // Still usable while it saves; the second save waits for the first.
        m.vault_mut().unwrap().put("b", pw("two"));
        m.save().unwrap();
        m.lock();
        assert!(matches!(wait(&mut m), Done::Ok(Job::Save)));
        assert_eq!(m.busy(), Some(Job::Save), "the queued save runs next");
        // Other jobs wait for saves instead of losing the vault.
        m.import(dir.path().join("none"), pw("x"));
        assert!(matches!(wait(&mut m), Done::Ok(Job::Save)));
        assert_eq!(m.busy(), None);

        m.unlock(pw("first master password"));
        assert!(matches!(wait(&mut m), Done::Ok(Job::Unlock)));
        let v = m.vault().unwrap();
        assert_eq!((v.get("a"), v.get("b")), (Some("one"), Some("two")));

        // Locked: nothing to save.
        m.lock();
        assert!(m.save().is_err());
    }

    #[test]
    fn lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = manager(dir.path());
        assert_eq!(m.status(), Status::Absent);

        m.create(pw("first master password"));
        assert_eq!(m.busy(), Some(Job::Create));
        assert!(matches!(wait(&mut m), Done::Ok(Job::Create)));
        assert_eq!(m.status(), Status::Unlocked);
        m.vault_mut().unwrap().put("s", pw("secret"));
        m.vault().unwrap().save().unwrap();

        m.lock();
        assert_eq!(m.status(), Status::Locked);
        assert!(m.vault().is_none());

        // A wrong password starts the back-off; attempts during it are ignored.
        m.unlock(pw("nope"));
        assert!(matches!(
            wait(&mut m),
            Done::Failed(Job::Unlock, VaultError::CouldNotUnlock)
        ));
        assert!(m.retry_in(Instant::now()).is_some());
        m.unlock(pw("first master password"));
        assert_eq!(m.busy(), None, "refused during the delay");
        m.retry_at = Some(Instant::now());
        m.unlock(pw("first master password"));
        assert!(matches!(wait(&mut m), Done::Ok(Job::Unlock)));
        assert_eq!(m.failures, 0);
        assert_eq!(m.vault().unwrap().get("s"), Some("secret"));

        // Change password: the old one is checked.
        m.change_password(pw("wrong"), pw("second master password"));
        assert_eq!(m.status(), Status::Unlocked, "unlocked while changing");
        assert!(matches!(
            wait(&mut m),
            Done::Failed(Job::ChangePassword, VaultError::CouldNotUnlock)
        ));
        assert!(m.vault().is_some(), "the vault comes back");
        m.change_password(pw("first master password"), pw("second master password"));
        assert!(matches!(wait(&mut m), Done::Ok(Job::ChangePassword)));
        m.lock();
        m.unlock(pw("second master password"));
        assert!(matches!(wait(&mut m), Done::Ok(Job::Unlock)));

        // Export, reset, import.
        let backup = dir.path().join("backup.bin");
        m.export(&backup).unwrap();
        m.reset().unwrap();
        assert_eq!(m.status(), Status::Absent);
        assert!(!m.path().exists());
        m.import(backup, pw("second master password"));
        assert!(matches!(wait(&mut m), Done::Ok(Job::Import)));
        assert_eq!(m.status(), Status::Unlocked);
        assert_eq!(m.vault().unwrap().get("s"), Some("secret"));
    }

    #[test]
    fn idle_lock() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = manager(dir.path());
        m.create(pw("first master password"));
        wait(&mut m);
        let start = Instant::now();
        m.set_idle_timeout(Some(Duration::from_secs(60)));
        m.touch(start);
        assert_eq!(
            m.tick(start + Duration::from_secs(20)),
            Some(Duration::from_secs(40))
        );
        m.touch(start + Duration::from_secs(50));
        assert!(
            m.tick(start + Duration::from_secs(100)).is_some(),
            "input restarted the timer"
        );
        assert_eq!(m.tick(start + Duration::from_secs(111)), None);
        assert_eq!(m.status(), Status::Locked);
    }

    /// T3.8: after locking, a memory dump holds no secret. The secret is random and built in
    /// place, so the vault's buffers are its only copies.
    #[test]
    fn locking_wipes_secrets_from_memory() {
        use super::super::memscan;
        let mut random = [0u8; 40];
        getrandom::fill(&mut random).unwrap();
        let mut secret = Zeroizing::new(String::with_capacity(random.len()));
        let mut masked = Vec::with_capacity(random.len());
        for b in random {
            let c = b'a' + b % 26;
            secret.push(char::from(c));
            masked.push(c ^ memscan::MASK);
        }
        zeroize::Zeroize::zeroize(&mut random);

        let dir = tempfile::tempdir().unwrap();
        let mut m = manager(dir.path());
        m.create(pw("first master password"));
        wait(&mut m);
        m.vault_mut().unwrap().put("bookmark/1/password", secret);
        m.vault().unwrap().save().unwrap();
        m.lock();
        assert_eq!(memscan::count(&masked), 0, "locked after saving");

        m.unlock(pw("first master password"));
        assert!(matches!(wait(&mut m), Done::Ok(Job::Unlock)));
        assert_eq!(
            memscan::count(&masked),
            1,
            "the scanner finds the unlocked secret"
        );
        m.lock();
        assert_eq!(memscan::count(&masked), 0, "locked after unlocking");
    }

    #[test]
    fn locking_during_a_password_change_wins() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = manager(dir.path());
        m.create(pw("first master password"));
        wait(&mut m);
        m.change_password(pw("first master password"), pw("second master password"));
        m.lock();
        assert!(matches!(wait(&mut m), Done::Ok(Job::ChangePassword)));
        assert_eq!(m.status(), Status::Locked);
    }
}
