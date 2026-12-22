//! [`RemoteFs`] over SFTP (`russh-sftp`), on a channel of the pane's own SSH connection: no
//! second login.

use std::time::{Duration, SystemTime};

use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::{FileAttributes, FileType, StatusCode};

use super::{Entry, EntryKind, FsError, FsErrorKind, FsFuture, Reader, RemoteFs, Writer};
use crate::transport::ssh::Connection;

/// A server's files over SFTP.
pub struct SftpFs {
    session: SftpSession,
}

impl SftpFs {
    /// Opens the `sftp` subsystem on a logged-in connection. A server without it says so at
    /// once: the error is [`FsErrorKind::Unsupported`].
    pub async fn open(connection: &Connection) -> Result<Self, FsError> {
        let mut channel = connection
            .channel_open_session()
            .await
            .map_err(|e| FsError::new(FsErrorKind::Connection, format!("Cannot open SFTP: {e}")))?;
        channel.request_subsystem(true, "sftp").await.map_err(|e| {
            FsError::new(
                FsErrorKind::Connection,
                format!("The server has no SFTP: {e}"),
            )
        })?;
        // Wait for the server's yes or no (other messages may come first).
        let answer = async {
            loop {
                match channel.wait().await {
                    Some(russh::ChannelMsg::Success) => return Ok(()),
                    Some(russh::ChannelMsg::Failure) | Some(russh::ChannelMsg::Close) | None => {
                        return Err(FsError::new(
                            FsErrorKind::Unsupported,
                            "The server has no SFTP",
                        ));
                    }
                    Some(_) => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(15), answer)
            .await
            .map_err(|_| {
                FsError::new(
                    FsErrorKind::Connection,
                    "The server didn't answer the SFTP request",
                )
            })??;
        let session = SftpSession::new(channel.into_stream()).await.map_err(|e| {
            FsError::new(
                FsErrorKind::Connection,
                format!("The server has no SFTP: {e}"),
            )
        })?;
        Ok(Self { session })
    }
}

fn error(e: SftpError) -> FsError {
    match e {
        SftpError::Status(s) => {
            let kind = match s.status_code {
                StatusCode::NoSuchFile => FsErrorKind::NotFound,
                StatusCode::PermissionDenied => FsErrorKind::PermissionDenied,
                StatusCode::NoConnection | StatusCode::ConnectionLost => FsErrorKind::Connection,
                _ => FsErrorKind::Other,
            };
            // OpenSSH's messages are fine ("No such file"); fall back to the code's.
            let message = match s.error_message.trim() {
                "" => s.status_code.to_string(),
                m => m.to_owned(),
            };
            FsError::new(kind, message)
        }
        SftpError::IO(_) | SftpError::Timeout | SftpError::UnexpectedPacket => {
            FsError::new(FsErrorKind::Connection, format!("SFTP: {e}"))
        }
        other => FsError::new(FsErrorKind::Other, other.to_string()),
    }
}

/// An entry from what the server said about `name`.
pub fn entry(name: String, attrs: &FileAttributes) -> Entry {
    let kind = match attrs.file_type() {
        FileType::Dir => EntryKind::Dir,
        FileType::File => EntryKind::File,
        FileType::Symlink => EntryKind::Symlink,
        FileType::Other => EntryKind::Other,
    };
    Entry {
        name,
        kind,
        size: attrs.size.unwrap_or(0),
        modified: attrs
            .mtime
            .map(|t| SystemTime::UNIX_EPOCH + Duration::from_secs(u64::from(t))),
        mode: attrs.permissions.map(|p| p & 0o7777),
        // Names come with listings (OpenSSH's long names); stat gives only the numbers.
        owner: attrs.user.clone().or(attrs.uid.map(|u| u.to_string())),
        group: attrs.group.clone().or(attrs.gid.map(|g| g.to_string())),
    }
}

impl RemoteFs for SftpFs {
    fn home(&self) -> FsFuture<'_, String> {
        Box::pin(async move { self.session.canonicalize(".").await.map_err(error) })
    }

    fn list<'a>(&'a self, dir: &'a str) -> FsFuture<'a, Vec<Entry>> {
        Box::pin(async move {
            let entries = self
                .session
                .read_dir(dir)
                .await
                .map_err(|e| error(e).at(dir))?;
            Ok(entries
                .map(|e| entry(e.file_name(), &e.metadata()))
                .filter(|e| e.name != "." && e.name != "..")
                .collect())
        })
    }

    fn stat<'a>(&'a self, path: &'a str) -> FsFuture<'a, Entry> {
        Box::pin(async move {
            let attrs = self
                .session
                .symlink_metadata(path)
                .await
                .map_err(|e| error(e).at(path))?;
            let name = path
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .filter(|n| !n.is_empty())
                .unwrap_or("/");
            Ok(entry(name.to_owned(), &attrs))
        })
    }

    fn mkdir<'a>(&'a self, path: &'a str) -> FsFuture<'a, ()> {
        Box::pin(async move {
            self.session
                .create_dir(path)
                .await
                .map_err(|e| error(e).at(path))
        })
    }

    fn rename<'a>(&'a self, from: &'a str, to: &'a str) -> FsFuture<'a, ()> {
        Box::pin(async move {
            self.session
                .rename(from, to)
                .await
                .map_err(|e| error(e).at(from))
        })
    }

    fn remove_file<'a>(&'a self, path: &'a str) -> FsFuture<'a, ()> {
        Box::pin(async move {
            self.session
                .remove_file(path)
                .await
                .map_err(|e| error(e).at(path))
        })
    }

    fn remove_dir<'a>(&'a self, path: &'a str) -> FsFuture<'a, ()> {
        Box::pin(async move {
            self.session
                .remove_dir(path)
                .await
                .map_err(|e| error(e).at(path))
        })
    }

    fn chmod<'a>(&'a self, path: &'a str, mode: u32) -> FsFuture<'a, ()> {
        Box::pin(async move {
            let attrs = FileAttributes {
                permissions: Some(mode & 0o7777),
                ..FileAttributes::empty()
            };
            self.session
                .set_metadata(path, attrs)
                .await
                .map_err(|e| error(e).at(path))
        })
    }

    fn open_read<'a>(&'a self, path: &'a str) -> FsFuture<'a, Reader> {
        Box::pin(async move {
            let file = self
                .session
                .open(path)
                .await
                .map_err(|e| error(e).at(path))?;
            Ok(Box::new(file) as Reader)
        })
    }

    fn open_write<'a>(&'a self, path: &'a str, _size: u64) -> FsFuture<'a, Writer> {
        Box::pin(async move {
            let file = self
                .session
                .create(path)
                .await
                .map_err(|e| error(e).at(path))?;
            Ok(Box::new(file) as Writer)
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::transfer::{join, remove_all};
    use crate::transport::ssh::{SshOptions, SshTarget, SshTransport};
    use crate::transport::ssh_auth::{AuthMethod, AuthOptions, KeySpec};
    use crate::transport::test_sink::RecordingSink;
    use crate::transport::{HostKeyDecision, Prompt, TermSize};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A logged-in connection to the server in `CLIMINAL_PANES_SSH` (key in
    /// `CLIMINAL_PANES_KEY`), for tests against a real OpenSSH. Keep everything returned alive.
    pub(crate) fn connect_from_env() -> (
        SshTransport,
        crate::runtime::TaskScope,
        Connection,
        tempfile::TempDir,
    ) {
        let env = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("set {k}"));
        let target = SshTarget::parse(&env("CLIMINAL_PANES_SSH"), "root").unwrap();
        let key = std::path::PathBuf::from(env("CLIMINAL_PANES_KEY"));
        let dir = tempfile::tempdir().unwrap();
        let options = SshOptions {
            known_hosts: dir.path().join("known_hosts"),
            auth: AuthOptions {
                order: vec![AuthMethod::Key],
                keys: vec![KeySpec::File(key)],
                agents: vec![],
                saved: Default::default(),
            },
            keepalive: None,
            auto_reconnect: false,
            remote_session: None,
            forwards: Vec::new(),
            jumps: Vec::new(),
        };
        let sink = RecordingSink::default();
        let scope = crate::runtime::TaskScope::new("sftp test");
        let transport = SshTransport::start(
            target,
            options,
            TermSize::new(80, 24),
            Arc::new(sink.clone()),
            &scope,
        );
        let wait = Duration::from_secs(10);
        match sink.next_prompt(wait) {
            Some(Prompt::HostKey(p)) => p.answer(HostKeyDecision::AcceptAndSave),
            other => panic!("expected a host key question, got {other:?}"),
        }
        assert!(
            sink.wait_for(wait, |r| r.connected),
            "{}",
            sink.output_text()
        );
        let connection = transport.connection().expect("logged in");
        (transport, scope, connection, dir)
    }

    #[test]
    fn server_errors_keep_their_meaning() {
        let status = |code, msg: &str| {
            SftpError::Status(russh_sftp::protocol::Status {
                id: 1,
                status_code: code,
                error_message: msg.into(),
                language_tag: String::new(),
            })
        };
        let e = error(status(StatusCode::NoSuchFile, "No such file")).at("/x");
        assert_eq!(e.kind, FsErrorKind::NotFound);
        assert_eq!(e.to_string(), "/x: No such file");
        let e = error(status(StatusCode::PermissionDenied, ""));
        assert_eq!(
            (e.kind, e.message.as_str()),
            (FsErrorKind::PermissionDenied, "Permission denied")
        );
        assert_eq!(error(SftpError::Timeout).kind, FsErrorKind::Connection);
    }

    #[test]
    fn attributes_become_entries() {
        let mut attrs = FileAttributes {
            size: Some(42),
            permissions: Some(0o100_640),
            mtime: Some(1_700_000_000),
            user: Some("me".into()),
            ..FileAttributes::empty()
        };
        let e = entry("a.txt".into(), &attrs);
        assert_eq!(
            (e.kind, e.size, e.mode, e.owner.as_deref()),
            (EntryKind::File, 42, Some(0o640), Some("me"))
        );
        assert_eq!(
            e.modified,
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        );
        attrs.permissions = Some(0o040_755);
        assert_eq!(entry("d".into(), &attrs).kind, EntryKind::Dir);
        attrs.permissions = Some(0o120_777);
        assert_eq!(entry("l".into(), &attrs).kind, EntryKind::Symlink);
    }

    /// Every operation against a real OpenSSH server, in a fresh folder under `/tmp` that is
    /// removed at the end.
    /// `CLIMINAL_PANES_SSH=user@127.0.0.1:2022 CLIMINAL_PANES_KEY=<key file>
    ///  cargo test sftp_against_a_real_server -- --ignored`
    #[test]
    #[ignore = "needs an SSH server named in CLIMINAL_PANES_SSH"]
    fn sftp_against_a_real_server() {
        let (_transport, _scope, connection, _dir) = connect_from_env();

        crate::runtime::handle().block_on(async {
            let fs = SftpFs::open(&connection).await.unwrap();
            conformance(&fs, "sftp").await;
        });
    }

    /// Every [`RemoteFs`] operation against a real server, in a fresh folder under `/tmp` that
    /// is removed at the end (`tag` names it).
    pub(crate) async fn conformance(fs: &dyn RemoteFs, tag: &str) {
        {
            let home = fs.home().await.unwrap();
            assert!(home.starts_with('/'), "{home}");
            let base = format!("/tmp/climinal-{tag}-test-{}", std::process::id());
            fs.mkdir(&base).await.unwrap();
            let sub = join(&base, "sub");
            fs.mkdir(&sub).await.unwrap();

            // Small and large files, written and read back through the streams.
            let small = join(&base, "a.txt");
            let mut w = fs.open_write(&small, 5).await.unwrap();
            w.write_all(b"hello").await.unwrap();
            w.shutdown().await.unwrap();
            let big: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7 % 251) as u8).collect();
            let big_path = join(&sub, "big.bin");
            let mut w = fs.open_write(&big_path, big.len() as u64).await.unwrap();
            w.write_all(&big).await.unwrap();
            w.shutdown().await.unwrap();
            let mut back = Vec::new();
            fs.open_read(&big_path)
                .await
                .unwrap()
                .read_to_end(&mut back)
                .await
                .unwrap();
            assert!(back == big, "big file differs ({} bytes)", back.len());
            // Writing again replaces the content.
            let mut w = fs.open_write(&small, 2).await.unwrap();
            w.write_all(b"hi").await.unwrap();
            w.shutdown().await.unwrap();
            let mut text = String::new();
            fs.open_read(&small)
                .await
                .unwrap()
                .read_to_string(&mut text)
                .await
                .unwrap();
            assert_eq!(text, "hi");
            // Odd names survive the trip.
            let odd = join(&base, "it's a \"name\" $x.txt");
            let mut w = fs.open_write(&odd, 3).await.unwrap();
            w.write_all(b"odd").await.unwrap();
            w.shutdown().await.unwrap();
            assert_eq!(fs.stat(&odd).await.unwrap().size, 3);

            // Listing and stat.
            let mut names: Vec<(String, EntryKind)> = fs
                .list(&base)
                .await
                .unwrap()
                .into_iter()
                .map(|e| (e.name, e.kind))
                .collect();
            names.sort_by(|a, b| a.0.cmp(&b.0));
            assert_eq!(
                names,
                [
                    ("a.txt".to_owned(), EntryKind::File),
                    ("it's a \"name\" $x.txt".to_owned(), EntryKind::File),
                    ("sub".to_owned(), EntryKind::Dir)
                ]
            );
            fs.remove_file(&odd).await.unwrap();
            let st = fs.stat(&small).await.unwrap();
            assert_eq!(
                (st.name.as_str(), st.kind, st.size),
                ("a.txt", EntryKind::File, 2)
            );
            assert!(st.modified.is_some() && st.owner.is_some(), "{st:?}");
            let age = SystemTime::now()
                .duration_since(st.modified.unwrap())
                .unwrap_or_default();
            assert!(age < Duration::from_secs(120), "modified {age:?} ago");

            // chmod.
            fs.chmod(&small, 0o600).await.unwrap();
            assert_eq!(fs.stat(&small).await.unwrap().mode, Some(0o600));

            // rename, and the errors for what is gone.
            let moved = join(&sub, "b.txt");
            fs.rename(&small, &moved).await.unwrap();
            assert_eq!(fs.stat(&moved).await.unwrap().size, 2);
            let gone = fs.stat(&small).await.unwrap_err();
            assert_eq!(gone.kind, FsErrorKind::NotFound, "{gone}");
            assert!(gone.message.contains("a.txt"), "{gone}");
            assert_eq!(
                fs.remove_file(&small).await.unwrap_err().kind,
                FsErrorKind::NotFound
            );
            assert_eq!(
                fs.open_read(&small).await.err().unwrap().kind,
                FsErrorKind::NotFound
            );
            assert_eq!(
                fs.list("/root").await.unwrap_err().kind,
                FsErrorKind::PermissionDenied
            );

            // remove_file, remove_dir (empty only), and the whole tree.
            let empty = join(&base, "empty");
            fs.mkdir(&empty).await.unwrap();
            fs.remove_dir(&empty).await.unwrap();
            assert!(fs.remove_dir(&sub).await.is_err(), "not empty");
            fs.remove_file(&moved).await.unwrap();
            // The panel's operations on top (T8.6): an empty new file; nothing is replaced.
            use crate::transfer::ops::{FileOp, apply};
            let fresh = join(&base, "new.txt");
            apply(
                fs,
                &FileOp::NewFile {
                    path: fresh.clone(),
                },
            )
            .await
            .unwrap();
            assert_eq!(fs.stat(&fresh).await.unwrap().size, 0);
            let taken = apply(
                fs,
                &FileOp::NewFolder {
                    path: fresh.clone(),
                },
            )
            .await
            .unwrap_err();
            assert!(taken.message.contains("already exists"), "{taken}");
            apply(fs, &FileOp::Delete { path: sub.clone() })
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            fs.mkdir(&sub).await.unwrap();
            remove_all(fs, &base).await.unwrap();
            assert_eq!(
                fs.stat(&base).await.unwrap_err().kind,
                FsErrorKind::NotFound
            );
        }
    }
}
