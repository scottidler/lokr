//! Where passwords come from: the tty (rpassword, confirmed twice for a new archive and for
//! `passwd`'s new password) or `--password-stdin` (one line per prompt, in prompt order; a new
//! archive and a new password read the line twice, like the tty).
//! Every password lives in a `Zeroizing` buffer.

use std::io::{self, Read};

use eyre::{Context, Result, bail};
use zeroize::Zeroizing;

/// Reserved up front, and the longest password `--password-stdin` accepts: the buffer never
/// grows, so it never reallocates (a reallocation leaves an unzeroed copy behind).
const PASSWORD_CAPACITY: usize = 4096;

pub trait PasswordSource {
    /// The password for `archive`; `create` when the archive does not exist yet.
    fn password(&mut self, archive: &str, create: bool) -> Result<Zeroizing<String>>;

    /// `passwd`'s new password for `archive`, asked twice; the two must match.
    fn new_password(&mut self, archive: &str) -> Result<Zeroizing<String>>;
}

/// `--password-stdin`: reads one byte at a time from an unbuffered reader, so no buffer outside
/// the `Zeroizing` one ever holds the password, and nothing past the line is consumed.
pub struct StdinPasswords<R: Read> {
    reader: R,
}

impl<R: Read> StdinPasswords<R> {
    pub fn new(reader: R) -> Self {
        Self { reader }
    }
}

impl StdinPasswords<std::fs::File> {
    /// An unbuffered handle on fd 0 (std's `Stdin` always buffers).
    pub fn from_stdin() -> Result<Self> {
        use std::os::fd::AsFd;
        let fd = io::stdin()
            .as_fd()
            .try_clone_to_owned()
            .context("cannot duplicate stdin")?;
        Ok(Self::new(std::fs::File::from(fd)))
    }
}

impl<R: Read> StdinPasswords<R> {
    /// One line, without its newline or a trailing CR. The flag is true when stdin ended before
    /// any byte of the line arrived (nothing left to read, as opposed to an empty line).
    fn line(&mut self, archive: &str) -> Result<(Zeroizing<Vec<u8>>, bool)> {
        let mut bytes = Zeroizing::new(Vec::with_capacity(PASSWORD_CAPACITY));
        // Zeroized on every return, the read-error one included.
        let mut byte = Zeroizing::new([0u8; 1]);
        let mut exhausted = false;
        loop {
            match self.reader.read(&mut *byte) {
                Ok(0) => {
                    exhausted = bytes.is_empty();
                    break;
                }
                Ok(_) if byte[0] == b'\n' => break,
                Ok(_) if bytes.len() == PASSWORD_CAPACITY => {
                    bail!("--password-stdin: the password for {archive} is longer than {PASSWORD_CAPACITY} bytes")
                }
                Ok(_) => bytes.push(byte[0]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e).context("cannot read the password from stdin"),
            }
        }
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
        Ok((bytes, exhausted))
    }
}

/// What a stdin read is for: the words its errors use.
enum StdinRead<'a> {
    Existing,
    NewArchive,
    NewPassword(&'a str),
}

impl<R: Read> StdinPasswords<R> {
    /// One password line, plus a confirmation line that must match it unless `read` is
    /// [`StdinRead::Existing`].
    fn read(&mut self, archive: &str, read: StdinRead<'_>) -> Result<Zeroizing<String>> {
        let (bytes, _) = self.line(archive)?;
        if bytes.is_empty() {
            match read {
                StdinRead::NewPassword(_) => bail!("--password-stdin: no new password for {archive}"),
                _ => bail!("--password-stdin: no password for {archive}"),
            }
        }
        let missing_confirmation = match read {
            StdinRead::Existing => None,
            StdinRead::NewArchive => Some(format!(
                "--password-stdin: no confirmation line for new archive {archive}; a new archive reads its password twice"
            )),
            StdinRead::NewPassword(command) => Some(format!(
                "--password-stdin: no confirmation line for the new password of {archive}; {command} reads the new password twice"
            )),
        };
        if let Some(missing) = missing_confirmation {
            let (confirm, exhausted) = self.line(archive)?;
            if exhausted {
                bail!(missing);
            }
            if *confirm != *bytes {
                bail!("passwords do not match");
            }
        }
        let text = std::str::from_utf8(&bytes).context("--password-stdin: password is not UTF-8")?;
        let mut password = Zeroizing::new(String::with_capacity(text.len()));
        password.push_str(text);
        Ok(password)
    }
}

impl<R: Read> PasswordSource for StdinPasswords<R> {
    /// An existing archive takes one line. A new archive takes two, which must match, like the
    /// tty's confirmation prompt: a typo must not become the archive's password.
    fn password(&mut self, archive: &str, create: bool) -> Result<Zeroizing<String>> {
        log::debug!("password: reading stdin for {archive} (create={create})");
        self.read(
            archive,
            if create {
                StdinRead::NewArchive
            } else {
                StdinRead::Existing
            },
        )
    }

    /// Two lines, which must match, as for a new archive.
    fn new_password(&mut self, archive: &str) -> Result<Zeroizing<String>> {
        log::debug!("password: reading stdin for the new password of {archive}");
        self.read(archive, StdinRead::NewPassword("passwd"))
    }
}

/// Why the tty prompt failed. No controlling terminal (a `setsid` child, cron, an agent session)
/// opens `/dev/tty` with ENXIO; that is the user's cue to unlock in a terminal.
fn read_error(archive: &str, error: io::Error) -> eyre::Report {
    if error.raw_os_error() == Some(libc::ENXIO) {
        return eyre::eyre!(
            "no terminal to ask for the password of {archive}; run lokr unlock {archive} in a terminal, or pass --password-stdin"
        );
    }
    eyre::Report::new(error).wrap_err("cannot read the password")
}

/// No terminal for `passwd`'s new password: only `--password-stdin` can supply it.
fn new_password_read_error(archive: &str, error: io::Error) -> eyre::Report {
    if error.raw_os_error() == Some(libc::ENXIO) {
        return eyre::eyre!(
            "no terminal to ask for the new password of {archive}; run lokr passwd {archive} in a terminal, or pass --password-stdin"
        );
    }
    eyre::Report::new(error).wrap_err("cannot read the new password")
}

/// Show a prompt and read one line with echo off.
pub type Prompt = Box<dyn FnMut(&str) -> io::Result<String>>;

/// The tty prompt. A new archive is prompted twice and the two must match.
pub struct TtyPasswords {
    prompt: Prompt,
}

impl Default for TtyPasswords {
    fn default() -> Self {
        Self::with_prompt(Box::new(|prompt| rpassword::prompt_password(prompt)))
    }
}

impl TtyPasswords {
    /// Read through `prompt` instead of the terminal.
    pub fn with_prompt(prompt: Prompt) -> Self {
        Self { prompt }
    }

    fn ask(&mut self, prompt: &str) -> io::Result<Zeroizing<String>> {
        (self.prompt)(prompt).map(Zeroizing::new)
    }
}

impl PasswordSource for TtyPasswords {
    fn password(&mut self, archive: &str, create: bool) -> Result<Zeroizing<String>> {
        // A new archive is the command's one operand: no name needed. An existing one keeps its
        // name, since merge asks for several in a row.
        let prompt = if create {
            "Password: ".to_string()
        } else {
            format!("Password for {archive}: ")
        };
        let password = self.ask(&prompt).map_err(|e| read_error(archive, e))?;
        if password.is_empty() {
            bail!("an archive password must not be empty");
        }
        if create {
            let confirm = self.ask("Confirm: ").map_err(|e| read_error(archive, e))?;
            if *confirm != *password {
                bail!("passwords do not match");
            }
        }
        Ok(password)
    }

    fn new_password(&mut self, archive: &str) -> Result<Zeroizing<String>> {
        let password = self
            .ask("New password: ")
            .map_err(|e| new_password_read_error(archive, e))?;
        if password.is_empty() {
            bail!("an archive password must not be empty");
        }
        let confirm = self.ask("Confirm: ").map_err(|e| new_password_read_error(archive, e))?;
        if *confirm != *password {
            bail!("passwords do not match");
        }
        Ok(password)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn no_terminal_names_unlock_and_password_stdin() {
        let err = read_error("/a.7z", io::Error::from_raw_os_error(libc::ENXIO));
        assert_eq!(
            err.to_string(),
            "no terminal to ask for the password of /a.7z; run lokr unlock /a.7z in a terminal, or pass --password-stdin"
        );
    }

    #[test]
    fn another_read_failure_keeps_its_cause() {
        let err = read_error("/a.7z", io::Error::from_raw_os_error(libc::EIO));
        assert!(format!("{err:#}").starts_with("cannot read the password: "), "{err:#}");
    }

    /// A tty that answers `answers` in order and records each prompt it was shown.
    fn scripted(answers: &[&str]) -> (TtyPasswords, std::rc::Rc<std::cell::RefCell<Vec<String>>>) {
        let shown = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut answers: std::collections::VecDeque<String> = answers.iter().map(|a| a.to_string()).collect();
        let log = std::rc::Rc::clone(&shown);
        let tty = TtyPasswords::with_prompt(Box::new(move |prompt| {
            log.borrow_mut().push(prompt.to_string());
            answers.pop_front().ok_or_else(|| io::Error::other("no more answers"))
        }));
        (tty, shown)
    }

    #[test]
    fn a_new_archive_asks_password_then_confirm() {
        let (mut tty, shown) = scripted(&["pw", "pw"]);
        assert_eq!(tty.password("~/t.7z", true).unwrap().as_str(), "pw");
        assert_eq!(*shown.borrow(), ["Password: ", "Confirm: "]);
    }

    #[test]
    fn an_existing_archive_is_named_and_asked_once() {
        let (mut tty, shown) = scripted(&["pw"]);
        assert_eq!(tty.password("~/t.7z", false).unwrap().as_str(), "pw");
        assert_eq!(*shown.borrow(), ["Password for ~/t.7z: "]);
    }

    #[test]
    fn a_new_password_asks_new_password_then_confirm() {
        let (mut tty, shown) = scripted(&["new", "new"]);
        assert_eq!(tty.new_password("~/t.7z").unwrap().as_str(), "new");
        assert_eq!(*shown.borrow(), ["New password: ", "Confirm: "]);
    }

    #[test]
    fn a_tty_confirm_that_differs_is_refused() {
        let (mut tty, _) = scripted(&["pw", "other"]);
        assert_eq!(
            tty.password("~/t.7z", true).unwrap_err().to_string(),
            "passwords do not match"
        );
        let (mut tty, _) = scripted(&["new", "other"]);
        assert_eq!(
            tty.new_password("~/t.7z").unwrap_err().to_string(),
            "passwords do not match"
        );
    }

    #[test]
    fn an_empty_tty_password_is_refused() {
        let (mut tty, _) = scripted(&[""]);
        assert_eq!(
            tty.password("~/t.7z", false).unwrap_err().to_string(),
            "an archive password must not be empty"
        );
        let (mut tty, _) = scripted(&[""]);
        assert_eq!(
            tty.new_password("~/t.7z").unwrap_err().to_string(),
            "an archive password must not be empty"
        );
    }

    #[test]
    fn one_line_per_prompt_in_order() {
        let mut source = StdinPasswords::new(&b"first\r\nsecond\nthird"[..]);
        assert_eq!(source.password("/a.7z", false).unwrap().as_str(), "first");
        assert_eq!(source.password("/b.7z", false).unwrap().as_str(), "second");
        assert_eq!(source.password("/c.7z", false).unwrap().as_str(), "third");
    }

    #[test]
    fn a_new_archive_reads_its_password_twice() {
        let mut source = StdinPasswords::new(&b"a\r\na\nnext\n"[..]);
        assert_eq!(source.password("/new.7z", true).unwrap().as_str(), "a");
        assert_eq!(source.password("/old.7z", false).unwrap().as_str(), "next");
    }

    #[test]
    fn a_new_archive_refuses_a_mismatch() {
        let err = StdinPasswords::new(&b"a\nb\n"[..])
            .password("/new.7z", true)
            .unwrap_err();
        assert_eq!(err.to_string(), "passwords do not match");
        let err = StdinPasswords::new(&b"a\n\n"[..])
            .password("/new.7z", true)
            .unwrap_err();
        assert_eq!(err.to_string(), "passwords do not match");
    }

    /// `passwd`: after the current password (one line, only when no key is cached), the new one
    /// takes two lines that must match.
    #[test]
    fn a_new_password_reads_two_lines_after_the_current_one() {
        let mut source = StdinPasswords::new(&b"old\nnew\r\nnew\n"[..]);
        assert_eq!(source.password("/a.7z", false).unwrap().as_str(), "old");
        assert_eq!(source.new_password("/a.7z").unwrap().as_str(), "new");
    }

    #[test]
    fn a_new_password_refuses_a_mismatch_an_empty_line_and_a_missing_confirmation() {
        let err = StdinPasswords::new(&b"new\nnwe\n"[..])
            .new_password("/a.7z")
            .unwrap_err();
        assert_eq!(err.to_string(), "passwords do not match");
        let err = StdinPasswords::new(&b"\nnew\n"[..]).new_password("/a.7z").unwrap_err();
        assert_eq!(err.to_string(), "--password-stdin: no new password for /a.7z");
        let err = StdinPasswords::new(&b"new\n"[..]).new_password("/a.7z").unwrap_err();
        assert_eq!(
            err.to_string(),
            "--password-stdin: no confirmation line for the new password of /a.7z; passwd reads the new password twice"
        );
    }

    #[test]
    fn no_terminal_for_a_new_password_names_passwd_and_password_stdin() {
        let err = new_password_read_error("/a.7z", io::Error::from_raw_os_error(libc::ENXIO));
        assert_eq!(
            err.to_string(),
            "no terminal to ask for the new password of /a.7z; run lokr passwd /a.7z in a terminal, or pass --password-stdin"
        );
        let err = new_password_read_error("/a.7z", io::Error::from_raw_os_error(libc::EIO));
        assert!(
            format!("{err:#}").starts_with("cannot read the new password: "),
            "{err:#}"
        );
    }

    #[test]
    fn a_new_archive_without_a_confirmation_line_is_refused() {
        for input in [&b"a\n"[..], &b"a"[..]] {
            let err = StdinPasswords::new(input).password("/new.7z", true).unwrap_err();
            assert!(err.to_string().contains("no confirmation line"), "{err}");
        }
    }

    /// Audit round 3 finding 9: the buffer never grows past its reserved capacity (a reallocation
    /// would leave an unzeroed copy of the password behind): a longer line is refused.
    #[test]
    fn a_password_longer_than_the_buffer_is_refused() {
        let mut longest = vec![b'p'; PASSWORD_CAPACITY];
        longest.push(b'\n');
        let mut source = StdinPasswords::new(&longest[..]);
        assert_eq!(source.password("/a.7z", false).unwrap().len(), PASSWORD_CAPACITY);

        let too_long = vec![b'p'; PASSWORD_CAPACITY + 1];
        let mut source = StdinPasswords::new(&too_long[..]);
        let err = source.password("/a.7z", false).unwrap_err();
        assert!(err.to_string().contains("longer than 4096 bytes"), "{err}");
    }

    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("stdin went away"))
        }
    }

    #[test]
    fn a_read_error_is_an_error() {
        let err = StdinPasswords::new(FailingReader).password("/a.7z", false).unwrap_err();
        assert!(format!("{err:#}").contains("stdin went away"), "{err:#}");
    }

    #[test]
    fn exhausted_or_empty_stdin_is_an_error() {
        let mut source = StdinPasswords::new(&b"\n"[..]);
        let err = source.password("/a.7z", false).unwrap_err();
        assert!(err.to_string().contains("no password for /a.7z"), "{err}");
        let err = source.password("/a.7z", false).unwrap_err();
        assert!(err.to_string().contains("no password"), "{err}");
    }
}
