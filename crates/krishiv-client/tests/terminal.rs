// SPDX-License-Identifier: Apache-2.0
//! `krishiv connection rotate` at a real terminal: what is typed as the password is never shown, and the terminal has
//! its echo back however the command ends.

#![cfg(all(unix, feature = "commands"))]
#![expect(
    clippy::unwrap_used,
    reason = "helpers of tests, which the clippy setting for tests does not cover"
)]

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{
    LocalModes, OptionalActions, SpecialCodeIndex, Termios, tcgetattr, tcsetattr,
};

const LIST: &str = r#"{"items": [{"id": "con_1", "name": "shop", "version": 3,
    "options": {"host": "db.example.com", "port": 5432, "user": "app"}}]}"#;
const DONE: &str = r#"{"id": "op_1", "state": "succeeded"}"#;

/// The example binary, which `cargo test` builds next to the tests.
fn krishiv() -> PathBuf {
    let test = std::env::current_exe().unwrap();
    let path = test.ancestors().nth(2).unwrap().join("examples/krishiv");
    assert!(
        path.exists(),
        "build it first: cargo build -p krishiv-client --example krishiv"
    );
    path
}

fn answer(mut stream: &TcpStream) {
    let mut request = Vec::new();
    let mut byte = [0];
    while !request.ends_with(b"\r\n\r\n") && stream.read(&mut byte).is_ok_and(|n| n == 1) {
        request.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&request).to_ascii_lowercase();
    let length = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .map_or(0, |n| n.trim().parse().unwrap());
    let mut body = vec![0; length];
    stream.read_exact(&mut body).unwrap();
    let body = if head.starts_with("post") { DONE } else { LIST };
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

/// The key that stops a process, on a new terminal.
const CTRL_Z: u8 = 0x1a;

/// A terminal with the command asking for a password at it.
struct Asking {
    /// The side of the person.
    person: File,
    /// The side of the command.
    terminal: File,
    command: Child,
    _home: tempfile::TempDir,
}

impl Asking {
    fn start() -> Self {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in server.incoming() {
                answer(&stream.unwrap());
            }
        });

        let person = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&person).unwrap();
        unlockpt(&person).unwrap();
        let name = ptsname(&person, Vec::new()).unwrap().into_bytes();
        let terminal = OpenOptions::new()
            .read(true)
            .write(true)
            .open(PathBuf::from(std::ffi::OsString::from_vec(name)))
            .unwrap();
        let home = tempfile::tempdir().unwrap();
        let command = Command::new(krishiv())
            .args(["connection", "rotate", "shop"])
            .env_clear()
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", home.path())
            .env("KRISHIV_WORKSPACE", "ws_01jde6x3rgf8xsrbaebxn7q34x")
            .env("KRISHIV_HOST", &url)
            .env("KRISHIV_TOKEN", "krt_x")
            .stdin(Stdio::from(terminal.try_clone().unwrap()))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut asking = Self {
            person: File::from(person),
            terminal,
            command,
            _home: home,
        };
        asking.wait_for_echo(false);
        asking
    }

    fn modes(&self) -> Termios {
        tcgetattr(&self.terminal).unwrap()
    }

    fn echo(&self) -> bool {
        self.modes().local_modes.contains(LocalModes::ECHO)
    }

    /// Waits until what is typed is shown (`true`) or hidden.
    fn wait_for_echo(&mut self, shown: bool) {
        let began = Instant::now();
        while self.echo() != shown {
            assert!(
                began.elapsed() < Duration::from_secs(30),
                "the echo stays {}; the command: {:?}",
                self.echo(),
                self.command.try_wait()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn signal(&self, signal: Signal) {
        let pid = Pid::from_child(&self.command);
        kill_process(pid, signal).unwrap();
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        let _ = self.command.kill();
        let _ = self.command.wait();
    }
}

#[test]
fn a_typed_password_is_hidden_and_the_echo_comes_back() {
    let mut asking = Asking::start();
    asking.person.write_all(b"n3w\n").unwrap();
    let status = asking.command.wait().unwrap();
    assert!(status.success(), "{status}");
    assert!(asking.echo());
}

#[test]
fn the_echo_comes_back_when_a_signal_ends_the_command() {
    for (signal, code) in [
        (Signal::INT, Some(130)),
        (Signal::TERM, Some(130)),
        (Signal::QUIT, None),
        (Signal::HUP, None),
    ] {
        let mut asking = Asking::start();
        asking.signal(signal);
        let status = asking.command.wait().unwrap();
        assert_eq!(status.code(), code, "{signal:?}");
        if code.is_none() {
            assert_eq!(status.signal(), Some(signal.as_raw()));
        }
        assert!(asking.echo(), "{signal:?}");
    }
}

#[test]
fn no_key_stops_the_command_while_the_echo_is_off() {
    let mut asking = Asking::start();
    // An orphaned process group has no shell that would continue it.
    let suspend = asking.modes().special_codes[SpecialCodeIndex::VSUSP];
    assert_ne!(suspend, CTRL_Z);
    asking.person.write_all(b"n3w\n").unwrap();
    let status = asking.command.wait().unwrap();
    assert!(status.success(), "{status}");
    assert_eq!(
        asking.modes().special_codes[SpecialCodeIndex::VSUSP],
        CTRL_Z
    );
}

#[test]
fn a_command_that_goes_on_hides_the_echo_again() {
    let mut asking = Asking::start();
    // As a shell does that takes the terminal while the command is stopped.
    let mut modes = asking.modes();
    modes.local_modes.insert(LocalModes::ECHO);
    tcsetattr(&asking.terminal, OptionalActions::Now, &modes).unwrap();
    assert!(asking.echo());
    asking.signal(Signal::CONT);
    asking.wait_for_echo(false);
    asking.person.write_all(b"n3w\n").unwrap();
    let status = asking.command.wait().unwrap();
    assert!(status.success(), "{status}");
    assert!(asking.echo());
}
