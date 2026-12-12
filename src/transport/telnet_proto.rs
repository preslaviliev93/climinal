//! The Telnet protocol without any I/O (RFC 854 commands, RFC 1143-style option negotiation,
//! RFC 1091 terminal type, RFC 1073 window size). Shared by the Telnet tabs
//! (`transport::telnet`) and the `telnet` console command (`src/bin/telnet.rs`), so it uses
//! nothing else from the app.

/// The terminal type sent for TTYPE.
pub const TERMINAL_TYPE: &str = "xterm-256color";

/// Telnet commands (RFC 854).
pub mod cmd {
    pub const SE: u8 = 240;
    pub const SB: u8 = 250;
    pub const WILL: u8 = 251;
    pub const WONT: u8 = 252;
    pub const DO: u8 = 253;
    pub const DONT: u8 = 254;
    pub const IAC: u8 = 255;
}

/// Telnet options.
pub mod opt {
    pub const BINARY: u8 = 0;
    pub const ECHO: u8 = 1;
    pub const SGA: u8 = 3;
    pub const TTYPE: u8 = 24;
    pub const NAWS: u8 = 31;
}

/// TTYPE subnegotiation codes (RFC 1091).
pub const TTYPE_IS: u8 = 0;
pub const TTYPE_SEND: u8 = 1;

/// Subnegotiations longer than this are cut (nothing we support needs more).
pub const MAX_SUB: usize = 1024;

/// Something the parser found besides data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Will(u8),
    Wont(u8),
    Do(u8),
    Dont(u8),
    /// A subnegotiation: option and its data (`IAC IAC` already undone).
    Sub(u8, Vec<u8>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum State {
    #[default]
    Data,
    /// After `IAC`.
    Iac,
    /// After `IAC WILL/WONT/DO/DONT`, waiting for the option.
    Negotiate(u8),
    /// After `IAC SB`, waiting for the option.
    SubOption,
    /// Inside a subnegotiation.
    SubData,
    /// `IAC` inside a subnegotiation.
    SubIac,
}

/// Splits a Telnet byte stream into terminal data and [`Event`]s. Keeps its state between
/// reads, so commands split across TCP reads are fine.
#[derive(Debug, Default)]
pub struct Parser {
    state: State,
    sub_option: u8,
    sub: Vec<u8>,
    /// The last data byte was CR (a NUL after it is padding, RFC 854).
    after_cr: bool,
}

impl Parser {
    /// Parses `input`, appending terminal bytes to `data` and commands to `events`.
    pub fn feed(&mut self, input: &[u8], data: &mut Vec<u8>, events: &mut Vec<Event>) {
        for &b in input {
            match self.state {
                State::Data => {
                    if b == cmd::IAC {
                        self.state = State::Iac;
                    } else {
                        if !(self.after_cr && b == 0) {
                            data.push(b);
                        }
                        self.after_cr = b == b'\r';
                    }
                }
                State::Iac => self.command(b, data),
                State::Negotiate(verb) => {
                    events.push(match verb {
                        cmd::WILL => Event::Will(b),
                        cmd::WONT => Event::Wont(b),
                        cmd::DO => Event::Do(b),
                        _ => Event::Dont(b),
                    });
                    self.state = State::Data;
                }
                State::SubOption => {
                    self.sub_option = b;
                    self.sub.clear();
                    self.state = State::SubData;
                }
                State::SubData => {
                    if b == cmd::IAC {
                        self.state = State::SubIac;
                    } else if self.sub.len() < MAX_SUB {
                        self.sub.push(b);
                    }
                }
                State::SubIac => match b {
                    cmd::SE => {
                        events.push(Event::Sub(self.sub_option, std::mem::take(&mut self.sub)));
                        self.state = State::Data;
                    }
                    cmd::IAC => {
                        if self.sub.len() < MAX_SUB {
                            self.sub.push(cmd::IAC);
                        }
                        self.state = State::SubData;
                    }
                    // A command inside a subnegotiation: the server forgot IAC SE. Drop the
                    // subnegotiation and treat the byte as a command.
                    other => {
                        self.sub.clear();
                        self.command(other, data);
                    }
                },
            }
        }
    }

    /// The byte after `IAC`.
    fn command(&mut self, b: u8, data: &mut Vec<u8>) {
        self.state = match b {
            cmd::IAC => {
                data.push(cmd::IAC);
                self.after_cr = false;
                State::Data
            }
            cmd::WILL | cmd::WONT | cmd::DO | cmd::DONT => State::Negotiate(b),
            cmd::SB => State::SubOption,
            // NOP, GA, data mark, break, AYT … carry nothing for a terminal.
            _ => State::Data,
        };
    }
}

/// One side of an option (RFC 1143, simplified): enabled, and whether we asked for it.
#[derive(Debug, Clone, Copy, Default)]
struct Side {
    on: bool,
    asked: bool,
}

/// Option negotiation: which options are on, and the replies to send.
#[derive(Debug)]
pub struct Negotiation {
    /// Options we perform (WILL).
    us: [Side; 256],
    /// Options the server performs (DO).
    him: [Side; 256],
    cols: u16,
    rows: u16,
}

/// Options we agree to perform.
fn ours(option: u8) -> bool {
    matches!(option, opt::SGA | opt::TTYPE | opt::NAWS | opt::BINARY)
}

/// Options we let the server perform.
fn theirs(option: u8) -> bool {
    matches!(option, opt::ECHO | opt::SGA | opt::BINARY)
}

fn send(out: &mut Vec<u8>, verb: u8, option: u8) {
    out.extend_from_slice(&[cmd::IAC, verb, option]);
}

impl Negotiation {
    pub fn new(cols: u16, rows: u16) -> Self {
        Self {
            us: [Side::default(); 256],
            him: [Side::default(); 256],
            cols,
            rows,
        }
    }

    /// What we ask for when connecting (as PuTTY does): the window size and terminal type
    /// from us, character-at-a-time with the server echoing.
    pub fn start(&mut self, out: &mut Vec<u8>) {
        for option in [opt::NAWS, opt::TTYPE, opt::SGA] {
            self.us[usize::from(option)].asked = true;
            send(out, cmd::WILL, option);
        }
        for option in [opt::ECHO, opt::SGA] {
            self.him[usize::from(option)].asked = true;
            send(out, cmd::DO, option);
        }
    }

    pub fn handle(&mut self, event: Event, out: &mut Vec<u8>) {
        match event {
            Event::Will(o) => {
                let side = &mut self.him[usize::from(o)];
                if !theirs(o) {
                    send(out, cmd::DONT, o);
                } else if !side.on {
                    side.on = true;
                    if !side.asked {
                        send(out, cmd::DO, o);
                    }
                }
                side.asked = false;
            }
            Event::Wont(o) => {
                let side = &mut self.him[usize::from(o)];
                if side.on && !side.asked {
                    send(out, cmd::DONT, o);
                }
                *side = Side::default();
            }
            Event::Do(o) => {
                let i = usize::from(o);
                if !ours(o) {
                    send(out, cmd::WONT, o);
                } else if !self.us[i].on {
                    self.us[i].on = true;
                    if !self.us[i].asked {
                        send(out, cmd::WILL, o);
                    }
                    if o == opt::NAWS {
                        self.send_size(out);
                    }
                }
                self.us[i].asked = false;
            }
            Event::Dont(o) => {
                let side = &mut self.us[usize::from(o)];
                if side.on && !side.asked {
                    send(out, cmd::WONT, o);
                }
                *side = Side::default();
            }
            Event::Sub(opt::TTYPE, data) if data.first() == Some(&TTYPE_SEND) => {
                if self.us[usize::from(opt::TTYPE)].on {
                    out.extend_from_slice(&[cmd::IAC, cmd::SB, opt::TTYPE, TTYPE_IS]);
                    out.extend_from_slice(TERMINAL_TYPE.as_bytes());
                    out.extend_from_slice(&[cmd::IAC, cmd::SE]);
                }
            }
            Event::Sub(..) => {}
        }
    }

    /// Remembers the new size and sends it when NAWS is on.
    pub fn resize(&mut self, cols: u16, rows: u16, out: &mut Vec<u8>) {
        if (cols, rows) != (self.cols, self.rows) {
            (self.cols, self.rows) = (cols, rows);
            self.send_size(out);
        }
    }

    fn send_size(&self, out: &mut Vec<u8>) {
        if !self.us[usize::from(opt::NAWS)].on {
            return;
        }
        out.extend_from_slice(&[cmd::IAC, cmd::SB, opt::NAWS]);
        for value in [self.cols, self.rows] {
            for b in value.to_be_bytes() {
                out.push(b);
                if b == cmd::IAC {
                    out.push(cmd::IAC);
                }
            }
        }
        out.extend_from_slice(&[cmd::IAC, cmd::SE]);
    }

    /// We send binary data (no CR → CR LF).
    pub fn binary_out(&self) -> bool {
        self.us[usize::from(opt::BINARY)].on
    }

    /// The server echoes what is typed.
    #[allow(dead_code)] // the `telnet` command and tests; the tabs don't need it
    pub fn remote_echo(&self) -> bool {
        self.him[usize::from(opt::ECHO)].on
    }
}

/// Turns typed bytes into Telnet: `0xFF` is doubled, and Enter (CR) becomes the Telnet
/// newline CR LF unless the data is binary.
#[derive(Debug, Default)]
pub struct Encoder {
    /// The last byte sent was a CR turned into CR LF (a LF right after it is dropped).
    after_cr: bool,
}

impl Encoder {
    pub fn encode(&mut self, input: &[u8], binary: bool, out: &mut Vec<u8>) {
        for &b in input {
            let after_cr = std::mem::take(&mut self.after_cr);
            match b {
                cmd::IAC => out.extend_from_slice(&[cmd::IAC, cmd::IAC]),
                b'\r' if !binary => {
                    out.extend_from_slice(b"\r\n");
                    self.after_cr = true;
                }
                b'\n' if after_cr && !binary => {}
                _ => out.push(b),
            }
        }
    }
}
