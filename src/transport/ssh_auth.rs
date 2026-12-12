//! SSH login: agents, key files, then password / keyboard-interactive, in a configurable
//! order. Anything the user must type is asked through [`AuthPrompt`]s.
//!
//! Like OpenSSH, an encrypted key is first offered by its public half; the passphrase is only
//! asked for when the server would accept the key.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use russh::client::{self, AuthResult, KeyboardInteractiveAuthResponse};
use russh::keys::agent::AgentIdentity;
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKey};
use russh::{MethodKind, MethodSet};
use zeroize::Zeroizing;

use super::ssh::{Client, SshTarget};
use super::{AuthPrompt, Prompt, PromptField, Sink};
use crate::keys::{self, AgentSource, KeyError, KeyFile};

const LOGIN_BUTTONS: [&str; 2] = ["Log in", "Cancel"];
const UNLOCK_BUTTONS: [&str; 2] = ["Unlock", "Skip key"];

/// How long connecting to an agent and listing its keys may take.
const AGENT_TIMEOUT: Duration = Duration::from_secs(5);

/// One way of logging in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMethod {
    /// Keys held by an SSH agent (OpenSSH agent, Pageant).
    Agent,
    /// Private keys (files, or held by the vault).
    Key,
    /// Password or keyboard-interactive (one-time codes and the like).
    Password,
}

impl AuthMethod {
    pub const ALL: [Self; 3] = [Self::Agent, Self::Key, Self::Password];

    pub fn name(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Key => "key",
            Self::Password => "password",
        }
    }

    /// `"agent key password"` → the methods, in that order; unknown words are returned
    /// separately. An empty or entirely unknown text gives the default order.
    pub fn parse_order(text: &str) -> (Vec<Self>, Vec<String>) {
        let mut order = Vec::new();
        let mut unknown = Vec::new();
        for word in text.split([' ', ',']).filter(|w| !w.is_empty()) {
            match Self::ALL
                .iter()
                .find(|m| m.name().eq_ignore_ascii_case(word))
            {
                Some(m) if !order.contains(m) => order.push(*m),
                Some(_) => {}
                None => unknown.push(word.to_owned()),
            }
        }
        if order.is_empty() {
            order = Self::ALL.to_vec();
        }
        (order, unknown)
    }
}

/// A private key to try.
#[derive(Clone)]
pub enum KeySpec {
    /// A key file, read when it is tried.
    File(PathBuf),
    /// A key held in memory (from the vault, which may be locked by the time it is tried, or
    /// on a reconnect). Wiped when the last session using it ends.
    Text {
        label: String,
        text: Arc<Zeroizing<String>>,
    },
}

impl std::fmt::Debug for KeySpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::File(path) => f.debug_tuple("File").field(path).finish(),
            Self::Text { label, .. } => f
                .debug_struct("Text")
                .field("label", label)
                .finish_non_exhaustive(),
        }
    }
}

impl KeySpec {
    /// The same key (file path, or label).
    pub fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::File(a), Self::File(b)) => a == b,
            (Self::Text { label: a, .. }, Self::Text { label: b, .. }) => a == b,
            _ => false,
        }
    }
}

/// How to log in (from the settings, or a bookmark).
#[derive(Debug, Clone)]
pub struct AuthOptions {
    /// Tried in this order; each method is tried once.
    pub order: Vec<AuthMethod>,
    /// Private keys, in order.
    pub keys: Vec<KeySpec>,
    /// Agents, in order.
    pub agents: Vec<AgentSource>,
    /// A bookmark's password and key passphrase from the vault.
    pub saved: SavedSecrets,
}

/// Secrets saved in the vault for a bookmark. Each is tried once, without asking; when the
/// server (or the key) rejects it, the user is asked as usual.
#[derive(Clone, Default)]
pub struct SavedSecrets {
    pub password: Option<Arc<Zeroizing<String>>>,
    /// The passphrase of this key.
    pub passphrase: Option<(KeySpec, Arc<Zeroizing<String>>)>,
}

impl std::fmt::Debug for SavedSecrets {
    /// Says what is there, never what it is.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SavedSecrets")
            .field("password", &self.password.is_some())
            .field("passphrase_for", &self.passphrase.as_ref().map(|(k, _)| k))
            .finish()
    }
}

/// What was tried, for the final error.
#[derive(Default)]
struct Tried {
    agent_keys: usize,
    key_files: Vec<String>,
}

/// One login attempt in progress.
struct Login<'a> {
    handle: &'a mut client::Handle<Client>,
    /// Saved secrets not tried yet (each is taken when used).
    saved: SavedSecrets,
    user: &'a str,
    label: String,
    sink: &'a Arc<dyn Sink>,
    methods: MethodSet,
    /// The RSA signature hash the server prefers, asked for once.
    rsa_hash: Option<Option<HashAlg>>,
    tried: Tried,
}

fn lost(e: russh::Error) -> String {
    match e {
        russh::Error::Disconnect | russh::Error::SendError | russh::Error::RecvError => {
            "The server closed the connection during login (too many attempts?)".to_owned()
        }
        e => format!("Login failed: {e}"),
    }
}

/// Logs in, asking the user as often as needed. Errors are messages for the user.
pub async fn authenticate(
    handle: &mut client::Handle<Client>,
    target: &SshTarget,
    options: &AuthOptions,
    sink: &Arc<dyn Sink>,
) -> Result<(), String> {
    let user = target.user.as_str();
    let methods = match handle.authenticate_none(user).await.map_err(lost)? {
        AuthResult::Success => return Ok(()),
        AuthResult::Failure {
            remaining_methods, ..
        } => remaining_methods,
    };
    let mut login = Login {
        handle,
        saved: options.saved.clone(),
        user,
        label: target.label(),
        sink,
        methods,
        rsa_hash: None,
        tried: Tried::default(),
    };
    for method in &options.order {
        let done = match method {
            AuthMethod::Agent => login.agents(&options.agents).await?,
            AuthMethod::Key => login.key_files(&options.keys).await?,
            AuthMethod::Password => login.password().await?,
        };
        if done {
            return Ok(());
        }
    }
    Err(login.denied(options))
}

/// A signer that never signs: offering a key through it only asks the server whether it
/// would accept the key.
struct Probe;

enum ProbeError {
    /// The server would accept the key.
    Accepted,
    Lost,
}

impl From<russh::SendError> for ProbeError {
    fn from(_: russh::SendError) -> Self {
        Self::Lost
    }
}

impl russh::Signer for Probe {
    type Error = ProbeError;

    #[allow(clippy::manual_async_fn)]
    fn auth_sign(
        &mut self,
        _key: &AgentIdentity,
        _hash_alg: Option<HashAlg>,
        _to_sign: Vec<u8>,
    ) -> impl Future<Output = Result<Vec<u8>, Self::Error>> + Send {
        async { Err(ProbeError::Accepted) }
    }
}

impl Login<'_> {
    fn offers_keys(&self) -> bool {
        self.methods.contains(&MethodKind::PublicKey)
    }

    /// The hash for an RSA key's signature (`None` for other keys, and for servers that
    /// only know `ssh-rsa`).
    async fn hash_for(&mut self, key: &PublicKey) -> Option<HashAlg> {
        if !key.algorithm().is_rsa() {
            return None;
        }
        if self.rsa_hash.is_none() {
            // Servers that don't say get SHA-256: SHA-1 signatures are refused by default
            // since OpenSSH 8.8.
            let best = match self.handle.best_supported_rsa_hash().await {
                Ok(Some(hash)) => hash,
                _ => Some(HashAlg::Sha256),
            };
            self.rsa_hash = Some(best);
        }
        self.rsa_hash.flatten()
    }

    fn failed(&mut self, result: AuthResult) -> bool {
        match result {
            AuthResult::Success => true,
            AuthResult::Failure {
                remaining_methods, ..
            } => {
                self.methods = remaining_methods;
                false
            }
        }
    }

    async fn agents(&mut self, sources: &[AgentSource]) -> Result<bool, String> {
        for source in sources {
            if !self.offers_keys() {
                break;
            }
            let mut agent = match tokio::time::timeout(AGENT_TIMEOUT, source.connect()).await {
                Ok(Ok(agent)) => agent,
                Ok(Err(e)) => {
                    tracing::debug!(agent = source.label(), error = %e, "no agent");
                    continue;
                }
                Err(_) => {
                    tracing::info!(agent = source.label(), "agent doesn't answer");
                    continue;
                }
            };
            let identities = match tokio::time::timeout(AGENT_TIMEOUT, agent.request_identities())
                .await
            {
                Ok(Ok(ids)) => ids,
                Ok(Err(e)) => {
                    tracing::info!(agent = source.label(), error = %e, "cannot list agent keys");
                    continue;
                }
                Err(_) => {
                    tracing::info!(agent = source.label(), "agent doesn't list its keys");
                    continue;
                }
            };
            tracing::info!(
                agent = source.label(),
                keys = identities.len(),
                "agent found"
            );
            for identity in identities {
                // Certificates come later; plain keys are what agents usually hold.
                let AgentIdentity::PublicKey { key, .. } = identity else {
                    continue;
                };
                if !self.offers_keys() {
                    break;
                }
                self.tried.agent_keys += 1;
                let hash = self.hash_for(&key).await;
                let described = keys::describe(&key);
                match self
                    .handle
                    .authenticate_publickey_with(self.user, key, hash, &mut agent)
                    .await
                {
                    Ok(result) => {
                        if self.failed(result) {
                            tracing::info!(target = %self.label, agent = source.label(), key = %described, "logged in with an agent key");
                            return Ok(true);
                        }
                    }
                    Err(russh::AgentAuthError::Send(_)) => {
                        return Err(lost(russh::Error::SendError));
                    }
                    Err(russh::AgentAuthError::Key(e)) => {
                        tracing::info!(agent = source.label(), key = %described, error = %e, "the agent didn't sign");
                    }
                }
            }
        }
        Ok(false)
    }

    async fn key_files(&mut self, keys: &[KeySpec]) -> Result<bool, String> {
        for spec in keys {
            if !self.offers_keys() {
                break;
            }
            let read = match spec {
                KeySpec::File(path) => KeyFile::read(path),
                KeySpec::Text { label, text } => KeyFile::from_text(label, (**text).clone()),
            };
            let file = match read {
                Ok(f) => Arc::new(f),
                Err(e) => {
                    tracing::info!(error = %e, "skipping key");
                    info(self.sink, &format!("Skipping key: {e}"));
                    continue;
                }
            };
            self.tried.key_files.push(file.name());
            if self.key_file(file, spec).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn key_file(&mut self, file: Arc<KeyFile>, spec: &KeySpec) -> Result<bool, String> {
        // Ask the server first when we can, so it doesn't cost a passphrase.
        let mut probed = false;
        if file.encrypted
            && let Some(public) = file.public.clone()
        {
            let hash = self.hash_for(&public).await;
            match self
                .handle
                .authenticate_publickey_with(self.user, public, hash, &mut Probe)
                .await
            {
                Err(ProbeError::Accepted) => probed = true,
                Err(ProbeError::Lost) => return Err(lost(russh::Error::SendError)),
                Ok(result) => {
                    if self.failed(result) {
                        return Ok(true); // can't happen without a signature
                    }
                    tracing::info!(key = %file.path.display(), "key not accepted");
                    return Ok(false);
                }
            }
        }
        let key = if file.encrypted {
            match self.unlock(&file, spec).await? {
                Some(key) => key,
                None => return Ok(false),
            }
        } else {
            match file.unlock(None) {
                Ok(k) => k,
                Err(e) => {
                    info(self.sink, &format!("Skipping key: {e}"));
                    return Ok(false);
                }
            }
        };
        let public = key.public_key().clone();
        let hash = self.hash_for(&public).await;
        let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
        // Once the server has accepted the public key, sign straight away.
        let result = if probed {
            self.handle
                .authenticate_publickey_direct(self.user, key)
                .await
        } else {
            self.handle.authenticate_publickey(self.user, key).await
        };
        if self.failed(result.map_err(lost)?) {
            tracing::info!(target = %self.label, key = %file.path.display(), "logged in with a key");
            return Ok(true);
        }
        tracing::info!(key = %file.path.display(), "key not accepted");
        Ok(false)
    }

    /// Asks for the passphrase until it fits; `None` when the user skips the key.
    async fn unlock(
        &mut self,
        file: &Arc<KeyFile>,
        spec: &KeySpec,
    ) -> Result<Option<russh::keys::PrivateKey>, String> {
        let what = match &file.public {
            Some(public) => format!("{} ({})", file.name(), keys::describe(public)),
            None => file.name(),
        };
        let instructions = format!("The key {what} is protected by a passphrase.");
        let mut error = None;
        let saved = match self.saved.passphrase.take() {
            Some((key, secret)) if key.same(spec) => Some(secret),
            other => {
                self.saved.passphrase = other;
                None
            }
        };
        if let Some(secret) = saved {
            match decrypt(file, secret.as_str().to_owned().into()).await {
                Ok(key) => {
                    tracing::info!(key = %file.path.display(), "key unlocked with the saved passphrase");
                    return Ok(Some(key));
                }
                Err(KeyError::WrongPassphrase) => {
                    tracing::info!(key = %file.path.display(), "the saved passphrase doesn't fit");
                    error = Some("The saved passphrase doesn't fit this key; enter it.".to_owned());
                }
                Err(e) => {
                    info(self.sink, &format!("Skipping key: {e}"));
                    return Ok(None);
                }
            }
        }
        loop {
            let field = PromptField {
                label: "Passphrase".into(),
                echo: false,
            };
            let title = format!("Unlock key for {}", self.label);
            let asked = ask_optional(
                self.sink,
                &title,
                &instructions,
                vec![field],
                error.take(),
                UNLOCK_BUTTONS,
            );
            let Some(mut answers) = asked.await else {
                tracing::info!(key = %file.path.display(), "passphrase not given, skipping key");
                return Ok(None);
            };
            let passphrase = answers.pop().unwrap_or_default();
            match decrypt(file, passphrase).await {
                Ok(key) => return Ok(Some(key)),
                Err(KeyError::WrongPassphrase) => {
                    tracing::info!(key = %file.path.display(), "wrong passphrase");
                    error = Some("Wrong passphrase, try again.".to_owned());
                }
                Err(e) => {
                    info(self.sink, &format!("Skipping key: {e}"));
                    return Ok(None);
                }
            }
        }
    }

    /// Password and keyboard-interactive; `false` when the server offers neither.
    async fn password(&mut self) -> Result<bool, String> {
        let title = format!("Log in to {}", self.label);
        let mut error = None;
        loop {
            if self.methods.contains(&MethodKind::Password) {
                let saved = self.saved.password.take();
                let password = match &saved {
                    Some(saved) => Zeroizing::new(saved.as_str().to_owned()),
                    None => {
                        let field = PromptField {
                            label: "Password".into(),
                            echo: false,
                        };
                        let mut answers =
                            ask(self.sink, &title, "", vec![field], error.take()).await?;
                        answers.pop().unwrap_or_default()
                    }
                };
                let result = self
                    .handle
                    .authenticate_password(self.user, password.as_str())
                    .await
                    .map_err(lost)?;
                if self.failed(result) {
                    return Ok(true);
                }
                tracing::info!(target = %self.label, saved = saved.is_some(), "password rejected");
                error = Some(if saved.is_some() {
                    "The saved password was rejected; enter it.".to_owned()
                } else {
                    "Wrong password, try again.".to_owned()
                });
            } else if self.methods.contains(&MethodKind::KeyboardInteractive) {
                let mut reply = self
                    .handle
                    .authenticate_keyboard_interactive_start(self.user, None)
                    .await
                    .map_err(lost)?;
                loop {
                    match reply {
                        KeyboardInteractiveAuthResponse::Success => return Ok(true),
                        KeyboardInteractiveAuthResponse::Failure {
                            remaining_methods, ..
                        } => {
                            tracing::info!(target = %self.label, "keyboard-interactive rejected");
                            self.methods = remaining_methods;
                            error = Some("Login failed, try again.".to_owned());
                            break;
                        }
                        KeyboardInteractiveAuthResponse::InfoRequest {
                            instructions,
                            prompts,
                            ..
                        } => {
                            // A single hidden "Password:" prompt takes the saved password once.
                            let one_password = prompts.len() == 1
                                && !prompts[0].echo
                                && prompts[0].prompt.to_lowercase().contains("password");
                            let saved = one_password.then(|| self.saved.password.take()).flatten();
                            let answers: Vec<String> = if prompts.is_empty() {
                                Vec::new()
                            } else if let Some(saved) = saved {
                                vec![saved.as_str().to_owned()]
                            } else {
                                let fields = prompts
                                    .iter()
                                    .map(|p| PromptField {
                                        label: p.prompt.trim().trim_end_matches(':').to_owned(),
                                        echo: p.echo,
                                    })
                                    .collect();
                                ask(self.sink, &title, instructions.trim(), fields, error.take())
                                    .await?
                                    .iter()
                                    .map(|a| a.as_str().to_owned())
                                    .collect()
                            };
                            reply = self
                                .handle
                                .authenticate_keyboard_interactive_respond(answers)
                                .await
                                .map_err(lost)?;
                        }
                    }
                }
            } else {
                return Ok(false);
            }
        }
    }

    /// The error when every method was tried.
    fn denied(&self, options: &AuthOptions) -> String {
        let offered: Vec<&str> = self.methods.iter().map(<&str>::from).collect();
        let offered = if offered.is_empty() {
            "nothing".to_owned()
        } else {
            offered.join(", ")
        };
        let mut tried = Vec::new();
        if options.order.contains(&AuthMethod::Agent) {
            tried.push(match self.tried.agent_keys {
                0 => "no agent keys".to_owned(),
                1 => "1 agent key".to_owned(),
                n => format!("{n} agent keys"),
            });
        }
        if options.order.contains(&AuthMethod::Key) {
            tried.push(if self.tried.key_files.is_empty() {
                "no keys".to_owned()
            } else {
                format!("keys {}", self.tried.key_files.join(", "))
            });
        }
        let password = options.order.contains(&AuthMethod::Password);
        let no_password = !self.methods.contains(&MethodKind::Password)
            && !self.methods.contains(&MethodKind::KeyboardInteractive);
        if password && no_password && self.tried.agent_keys == 0 && self.tried.key_files.is_empty()
        {
            return format!(
                "The server doesn't accept password login (it offers: {offered}), and no SSH key was found"
            );
        }
        format!(
            "Permission denied by {} (it offers: {offered}; tried {})",
            self.label,
            tried.join(", ")
        )
    }
}

/// Decrypts a key file with `passphrase` (bcrypt / Argon2 take a while: off the network
/// workers).
async fn decrypt(
    file: &Arc<KeyFile>,
    passphrase: Zeroizing<String>,
) -> Result<russh::keys::PrivateKey, KeyError> {
    let decrypting = Arc::clone(file);
    tokio::task::spawn_blocking(move || decrypting.unlock(Some(passphrase.as_str())))
        .await
        .unwrap_or_else(|e| Err(KeyError::Unreadable(format!("internal error: {e}"))))
}

fn info(sink: &Arc<dyn Sink>, text: &str) {
    sink.feed(format!("\x1b[2m{text}\x1b[0m\r\n").as_bytes());
}

/// Shows a prompt and waits for the answers; cancelling (or closing the tab) is an error.
async fn ask(
    sink: &Arc<dyn Sink>,
    title: &str,
    instructions: &str,
    fields: Vec<PromptField>,
    error: Option<String>,
) -> Result<Vec<Zeroizing<String>>, String> {
    ask_optional(sink, title, instructions, fields, error, LOGIN_BUTTONS)
        .await
        .ok_or_else(|| "Login cancelled".to_owned())
}

/// Shows a prompt and waits for the answers; `None` when cancelled.
async fn ask_optional(
    sink: &Arc<dyn Sink>,
    title: &str,
    instructions: &str,
    fields: Vec<PromptField>,
    error: Option<String>,
    buttons: [&'static str; 2],
) -> Option<Vec<Zeroizing<String>>> {
    let (prompt, answer) = AuthPrompt::new(
        title.to_owned(),
        instructions.to_owned(),
        fields,
        error,
        buttons,
    );
    sink.prompt(Prompt::Login(prompt));
    answer.await.ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_order() {
        use AuthMethod::*;
        assert_eq!(
            AuthMethod::parse_order("agent key password").0,
            vec![Agent, Key, Password]
        );
        assert_eq!(
            AuthMethod::parse_order("Password, key").0,
            vec![Password, Key]
        );
        assert_eq!(AuthMethod::parse_order("key key").0, vec![Key]);
        let (order, unknown) = AuthMethod::parse_order("kerberos");
        assert_eq!(order, AuthMethod::ALL.to_vec());
        assert_eq!(unknown, vec!["kerberos".to_owned()]);
        assert_eq!(AuthMethod::parse_order("").0, AuthMethod::ALL.to_vec());
    }
}
