// SPDX-License-Identifier: Apache-2.0
//! Reading a password: from the terminal without showing it, or from standard input. Never from an argument, which
//! other users of the machine can see and the shell writes to its history.

use std::io::{BufRead, Read, Write};

use crate::api::PlatformError;

/// The longest password that is read; the platform takes at most 64 KiB.
const MAX_BYTES: u64 = 64 * 1024;

/// The terminal's echo.
pub(crate) trait Echo {
    /// Stops showing what is typed.
    fn off(&mut self) -> std::io::Result<()>;
    /// Shows it again.
    fn on(&mut self);
}

/// Where a password comes from.
pub(crate) struct Ask<'a> {
    /// Whether a person sits at `input`.
    pub(crate) terminal: bool,
    /// Standard input.
    pub(crate) input: &'a mut dyn BufRead,
    /// Where the question goes: standard error, so that the output can be piped.
    pub(crate) prompt: &'a mut dyn Write,
    /// The echo of `input`.
    pub(crate) echo: &'a mut dyn Echo,
}

impl Ask<'_> {
    /// Says at once, before anything is asked of the platform, that no password can come.
    pub(crate) fn ready(&self, from_stdin: bool) -> Result<(), PlatformError> {
        if from_stdin || self.terminal {
            return Ok(());
        }
        Err(PlatformError::Usage(
            "nobody to ask for the password: add --password-stdin and write it to standard input"
                .to_owned(),
        ))
    }

    /// The password: what is on standard input when `from_stdin`, else what is typed after `question`. One line end
    /// after it is not part of it. A person at the terminal is asked in both cases, so that it is never shown.
    pub(crate) fn password(
        &mut self,
        question: &str,
        from_stdin: bool,
    ) -> Result<String, PlatformError> {
        self.ready(from_stdin)?;
        let from_stdin = from_stdin && !self.terminal;
        let mut bytes = Vec::new();
        let read = if from_stdin {
            // One byte more than the longest, and a line end: enough to tell that it is too long.
            self.input.take(MAX_BYTES + 3).read_to_end(&mut bytes)
        } else {
            self.echo.off().map_err(|e| {
                PlatformError::Usage(format!(
                    "cannot hide what is typed here ({e}): add --password-stdin and pipe the password to standard \
                     input"
                ))
            })?;
            let _ = write!(self.prompt, "{question}: ");
            let _ = self.prompt.flush();
            let read = self.input.take(MAX_BYTES + 3).read_until(b'\n', &mut bytes);
            self.echo.on();
            // The line end that was typed was not shown either.
            let _ = writeln!(self.prompt);
            read
        };
        read.map_err(|e| PlatformError::Other(format!("could not read the password: {e}")))?;
        if bytes.last() == Some(&b'\n') {
            bytes.pop();
            if bytes.last() == Some(&b'\r') {
                bytes.pop();
            }
        }
        if bytes.is_empty() {
            return Err(PlatformError::Usage("the password is empty".to_owned()));
        }
        // The keys that stop a process are typed as characters while the echo is off.
        if !from_stdin && bytes.iter().any(|b| matches!(b, 0x19 | 0x1a)) {
            return Err(PlatformError::Usage(
                "Ctrl-Z and Ctrl-Y do nothing while a password is typed, and cannot be part of it: start again"
                    .to_owned(),
            ));
        }
        if u64::try_from(bytes.len()).is_ok_and(|n| n > MAX_BYTES) {
            return Err(PlatformError::Usage(
                "the password is longer than 64 KiB".to_owned(),
            ));
        }
        String::from_utf8(bytes)
            .map_err(|_| PlatformError::Usage("the password is not UTF-8 text".to_owned()))
    }
}

/// The echo of the terminal on standard input.
#[derive(Debug, Default)]
pub(crate) struct Terminal;

#[cfg(unix)]
mod unix {
    use std::sync::{Mutex, OnceLock, PoisonError};

    use rustix::termios::{
        LocalModes, OptionalActions, SpecialCodeIndex, Termios, tcgetattr, tcsetattr,
    };
    use signal_hook::consts::{SIGCONT, SIGHUP, SIGINT, SIGQUIT, SIGTERM};
    use signal_hook::low_level::emulate_default_handler;

    /// The value of a special character that no key gives (`_POSIX_VDISABLE`).
    const NO_KEY: u8 = if cfg!(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    )) {
        0xff
    } else {
        0
    };

    /// How the terminal was while its echo is off.
    static BEFORE: Mutex<Option<Termios>> = Mutex::new(None);

    fn set(modes: &Termios) {
        // Nothing is left to do when the terminal is gone.
        let _ = tcsetattr(std::io::stdin(), OptionalActions::Now, modes);
    }

    /// `modes` without the echo and without the keys that stop the process: nobody might continue it, and what is
    /// typed at a stopped process is shown when the shell turns the echo on.
    fn without_echo(modes: &Termios) -> Termios {
        let mut hidden = modes.clone();
        hidden.local_modes.remove(LocalModes::ECHO);
        hidden.special_codes[SpecialCodeIndex::VSUSP] = NO_KEY;
        #[cfg(any(
            target_vendor = "apple",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd",
            target_os = "dragonfly"
        ))]
        {
            hidden.special_codes[SpecialCodeIndex::VDSUSP] = NO_KEY;
        }
        hidden
    }

    /// What `signal` does while a password may be asked for: the terminal has its echo back before the process
    /// ends, and loses it again when a process that was stopped from outside goes on.
    fn on_signal(signal: i32) {
        let before = BEFORE.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(modes) = &*before {
            if signal == SIGCONT {
                // The shell gives a job its terminal back with the echo on.
                set(&without_echo(modes));
            } else {
                set(modes);
            }
        }
        match signal {
            SIGCONT => {}
            // These two end the process with the lock held, so that `off` cannot hide the echo in between.
            SIGHUP | SIGQUIT => {
                let _ = emulate_default_handler(signal);
            }
            _ => std::process::exit(crate::platform::EXIT_INTERRUPTED),
        }
    }

    /// From the first call on, signals go through [`on_signal`].
    fn handle_signals() -> std::io::Result<()> {
        static INSTALLED: OnceLock<()> = OnceLock::new();
        if INSTALLED.get().is_some() {
            return Ok(());
        }
        let mut signals =
            signal_hook::iterator::Signals::new([SIGCONT, SIGHUP, SIGINT, SIGQUIT, SIGTERM])?;
        INSTALLED.get_or_init(|| {
            std::thread::spawn(move || {
                for signal in signals.forever() {
                    on_signal(signal);
                }
            });
        });
        Ok(())
    }

    impl super::Echo for super::Terminal {
        fn off(&mut self) -> std::io::Result<()> {
            handle_signals()?;
            let mut before = BEFORE.lock().unwrap_or_else(PoisonError::into_inner);
            let modes = tcgetattr(std::io::stdin())?;
            // `Flush` drops what was typed before the question.
            tcsetattr(
                std::io::stdin(),
                OptionalActions::Flush,
                &without_echo(&modes),
            )?;
            *before = Some(modes);
            Ok(())
        }

        fn on(&mut self) {
            let mut before = BEFORE.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(modes) = before.take() {
                set(&modes);
            }
        }
    }
}

#[cfg(not(unix))]
impl Echo for Terminal {
    fn off(&mut self) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "not supported on this system",
        ))
    }

    fn on(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An echo that notes what is asked of it.
    #[derive(Default)]
    struct Noted(Vec<&'static str>, bool);

    impl Echo for Noted {
        fn off(&mut self) -> std::io::Result<()> {
            if self.1 {
                return Err(std::io::Error::other("no terminal"));
            }
            self.0.push("off");
            Ok(())
        }

        fn on(&mut self) {
            self.0.push("on");
        }
    }

    type Asked = (Result<String, (i32, String)>, String, Vec<&'static str>);

    fn ask(input: &[u8], terminal: bool, from_stdin: bool, broken: bool) -> Asked {
        let mut echo = Noted(Vec::new(), broken);
        let mut prompt = Vec::new();
        let mut reader = input;
        let answer = Ask {
            terminal,
            input: &mut reader,
            prompt: &mut prompt,
            echo: &mut echo,
        }
        .password("Password", from_stdin)
        .map_err(|e| (e.exit_code(), e.to_string()));
        (answer, String::from_utf8(prompt).unwrap(), echo.0)
    }

    #[test]
    fn a_typed_password_is_hidden_and_ends_at_the_line_end() {
        let (answer, prompt, echo) = ask(b" se cret \nmore", true, false, false);
        assert_eq!(answer.unwrap(), " se cret ");
        assert_eq!(prompt, "Password: \n");
        assert_eq!(echo, ["off", "on"]);
        // `--password-stdin` with nothing piped to it: what is typed is hidden all the same.
        assert_eq!(
            ask(b"secret\nmore", true, true, false),
            (
                Ok("secret".to_owned()),
                "Password: \n".to_owned(),
                vec!["off", "on"]
            )
        );
        // The echo comes back when nothing was typed.
        let (answer, _, echo) = ask(b"", true, false, false);
        assert_eq!(answer.unwrap_err().0, 2);
        assert_eq!(echo, ["off", "on"]);
    }

    #[test]
    fn standard_input_is_read_whole_without_its_last_line_end() {
        for (input, want) in [
            (&b"a\nb\n"[..], "a\nb"),
            (b"a\r\n", "a"),
            (b"a", "a"),
            (b"a\n\n", "a\n"),
        ] {
            let (answer, prompt, echo) = ask(input, false, true, false);
            assert_eq!(answer.unwrap(), want);
            assert_eq!((prompt.as_str(), echo.len()), ("", 0));
        }
    }

    #[test]
    fn no_password_is_a_usage_error() {
        let long = vec![b'x'; 64 * 1024 + 1];
        for (input, says) in [
            (&b"\n"[..], "empty"),
            (&long, "longer than 64 KiB"),
            (&[0xff, b'\n'], "not UTF-8"),
        ] {
            let (code, message) = ask(input, false, true, false).0.unwrap_err();
            assert_eq!(code, 2);
            assert!(message.contains(says), "{message}");
        }
        // Ctrl-Z does not stop the command here, and does not end up in the password unseen.
        let (code, message) = ask(b"a\x1ab\n", true, false, false).0.unwrap_err();
        assert_eq!(code, 2);
        assert!(message.contains("Ctrl-Z"), "{message}");
        assert_eq!(ask(b"a\x1ab\n", false, true, false).0.unwrap(), "a\x1ab");
        let longest = [&long[1..], b"\r\n"].concat();
        let (answer, ..) = ask(&longest, false, true, false);
        assert_eq!(answer.unwrap().len(), 64 * 1024);
        let (code, message) = ask(b"x\n", false, false, false).0.unwrap_err();
        assert_eq!(code, 2);
        assert!(message.contains("--password-stdin"), "{message}");
    }

    #[test]
    fn a_password_is_not_read_when_it_would_be_shown() {
        let (answer, prompt, _) = ask(b"x\n", true, false, true);
        let (code, message) = answer.unwrap_err();
        assert_eq!(code, 2);
        assert!(message.contains("--password-stdin"), "{message}");
        assert_eq!(prompt, "");
    }
}
