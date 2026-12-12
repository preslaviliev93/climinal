//! "Test connection" for the bookmark editor: is there an SSH or Telnet server at that address?
//! Connects and looks at the first bytes; never logs in.

use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
/// SSH servers send their version line at once; Telnet servers usually start negotiating.
const LISTEN_FOR: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Ssh,
    Telnet,
}

/// What the server said, as a sentence for the user; `Err` when it isn't usable.
pub async fn probe(protocol: Protocol, host: &str, port: u16) -> Result<String, String> {
    let address = super::host_label(host, port, 0);
    let mut stream =
        match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host, port))).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => return Err(format!("Cannot connect to {address}: {e}")),
            Err(_) => return Err(format!("Timed out connecting to {address}")),
        };
    let mut first = Vec::new();
    let mut buf = [0u8; 512];
    let deadline = tokio::time::Instant::now() + LISTEN_FOR;
    let closed = loop {
        match tokio::time::timeout_at(deadline, stream.read(&mut buf)).await {
            Ok(Ok(0)) => break true,
            Ok(Ok(n)) => {
                first.extend_from_slice(&buf[..n]);
                if protocol == Protocol::Telnet || first.contains(&b'\n') || first.len() > 255 {
                    break false;
                }
            }
            Ok(Err(e)) => return Err(format!("{address} closed the connection: {e}")),
            Err(_) => break false,
        }
    };
    match protocol {
        Protocol::Ssh => {
            let line = String::from_utf8_lossy(&first);
            let line = line.lines().next().unwrap_or("").trim();
            if line.starts_with("SSH-") {
                Ok(format!("SSH server found: {line}"))
            } else if first.is_empty() {
                Err(format!(
                    "{address} accepts connections but isn't an SSH server (it sent nothing)"
                ))
            } else {
                Err(format!(
                    "{address} isn't an SSH server (it sent \"{}\")",
                    shorten(line)
                ))
            }
        }
        Protocol::Telnet => {
            if first.is_empty() && closed {
                Err(format!(
                    "{address} closed the connection without sending anything: probably not Telnet"
                ))
            } else if first.starts_with(b"SSH-") {
                Err(format!("{address} is an SSH server, not Telnet"))
            } else if first.is_empty() {
                Ok(format!(
                    "{address} accepts connections (it waits for input)"
                ))
            } else {
                Ok(format!("Telnet server found at {address}"))
            }
        }
    }
}

fn shorten(text: &str) -> String {
    let clean: String = text.chars().filter(|c| !c.is_control()).take(40).collect();
    clean
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    /// A server that sends `greeting` (and closes if `close`), on a free port.
    fn server(greeting: &'static [u8], close: bool) -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        crate::runtime::handle().spawn(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let (mut socket, _) = listener.accept().await.unwrap();
            socket.write_all(greeting).await.unwrap();
            if !close {
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        });
        port
    }

    fn run(protocol: Protocol, port: u16) -> Result<String, String> {
        crate::runtime::handle().block_on(probe(protocol, "127.0.0.1", port))
    }

    #[test]
    fn finds_ssh_and_telnet_servers() {
        let ssh = server(b"SSH-2.0-OpenSSH_9.6\r\n", false);
        assert_eq!(
            run(Protocol::Ssh, ssh).unwrap(),
            "SSH server found: SSH-2.0-OpenSSH_9.6"
        );
        let telnet = server(&[255, 253, 24], false);
        assert!(
            run(Protocol::Telnet, telnet)
                .unwrap()
                .starts_with("Telnet server found")
        );
    }

    #[test]
    fn reports_what_is_wrong() {
        let web = server(b"HTTP/1.1 400 Bad Request\r\n", true);
        let e = run(Protocol::Ssh, web).unwrap_err();
        assert!(
            e.contains("isn't an SSH server") && e.contains("HTTP/1.1 400"),
            "{e}"
        );
        let silent = server(b"", true);
        assert!(
            run(Protocol::Telnet, silent)
                .unwrap_err()
                .contains("probably not Telnet")
        );
        let ssh = server(b"SSH-2.0-x\r\n", false);
        assert!(
            run(Protocol::Telnet, ssh)
                .unwrap_err()
                .contains("SSH server, not Telnet")
        );
        let closed = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        assert!(
            run(Protocol::Ssh, closed)
                .unwrap_err()
                .starts_with("Cannot connect")
        );
    }

    /// Against a real server: `CLIMINAL_PROBE=ssh|telnet:host:port cargo test -- --ignored probe`.
    #[test]
    #[ignore = "needs a real server named in CLIMINAL_PROBE"]
    fn real_server() {
        let spec = std::env::var("CLIMINAL_PROBE").expect("CLIMINAL_PROBE=ssh:host:port");
        let mut parts = spec.splitn(3, ':');
        let protocol = match parts.next() {
            Some("telnet") => Protocol::Telnet,
            _ => Protocol::Ssh,
        };
        let host = parts.next().unwrap().to_owned();
        let port = parts.next().unwrap().parse().unwrap();
        let found = crate::runtime::handle().block_on(probe(protocol, &host, port));
        println!("{found:?}");
        assert!(found.is_ok(), "{found:?}");
    }
}
