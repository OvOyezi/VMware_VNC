use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
};
use zeroize::{Zeroize, Zeroizing};

#[cfg(unix)]
#[path = "password/unix.rs"]
mod terminal;
#[cfg(windows)]
#[path = "password/windows.rs"]
mod terminal;

struct InputMode<'a> {
    input: &'a File,
    original: Option<terminal::Mode>,
}

impl<'a> InputMode<'a> {
    fn hide(input: &'a File) -> io::Result<Self> {
        Ok(Self {
            input,
            original: Some(terminal::hide_input(input)?),
        })
    }

    fn restore(&mut self) -> io::Result<()> {
        if let Some(mode) = self.original.as_ref() {
            terminal::set_mode(self.input, mode)?;
            self.original = None;
        }
        Ok(())
    }
}

impl Drop for InputMode<'_> {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

pub(super) fn prompt() -> io::Result<Zeroizing<String>> {
    let input = OpenOptions::new()
        .read(true)
        .write(true)
        .open(terminal::INPUT)?;
    let mut output = OpenOptions::new().write(true).open(terminal::OUTPUT)?;
    let mut mode = InputMode::hide(&input)?;
    output.write_all(b"VNC password: ")?;
    output.flush()?;
    let password = edit(|| terminal::read_char(&input));
    mode.restore()?;
    let interrupted = matches!(&password, Err(err) if err.kind() == io::ErrorKind::Interrupted);
    if password.is_ok() || interrupted {
        output.write_all(b"\n")?;
        output.flush()?;
    }
    if interrupted {
        terminal::interrupt()?;
    }
    password
}

fn edit(mut next: impl FnMut() -> io::Result<Option<char>>) -> io::Result<Zeroizing<String>> {
    let mut chars = Zeroizing::new(Vec::<char>::with_capacity(32));
    while let Some(key) = next()? {
        let keep = match key {
            '\r' | '\n' => break,
            '\u{3}' => return Err(io::ErrorKind::Interrupted.into()),
            '\u{4}' if chars.is_empty() => return Err(io::ErrorKind::UnexpectedEof.into()),
            '\u{8}' | '\u{7f}' => chars.len().saturating_sub(1),
            '\u{15}' => 0,
            '\u{17}' => {
                let end = chars
                    .iter()
                    .rposition(|c| !c.is_whitespace())
                    .map_or(0, |i| i + 1);
                chars[..end]
                    .iter()
                    .rposition(|c| *c == ' ')
                    .map_or(0, |i| i + 1)
            }
            '\u{1b}' => {
                if matches!(next()?, Some('[' | 'O')) {
                    while let Some(c) = next()? {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                continue;
            }
            c => {
                if !c.is_control() {
                    if chars.len() == chars.capacity() {
                        // Wipe the old allocation before releasing it.
                        let mut larger = Zeroizing::new(Vec::with_capacity(chars.len() * 2));
                        larger.extend_from_slice(&chars);
                        chars = larger;
                    }
                    chars.push(c);
                }
                continue;
            }
        };
        chars[keep..].zeroize();
        chars.truncate(keep);
    }
    let mut value = Zeroizing::new(String::with_capacity(
        chars.iter().map(|c| c.len_utf8()).sum(),
    ));
    value.extend(chars.iter());
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn type_keys(input: &str) -> io::Result<Zeroizing<String>> {
        let mut keys = input.chars();
        edit(|| Ok(keys.next()))
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pseudoterminal_restores_echo_after_input_and_cancellation() -> io::Result<()> {
        use rustix::{pty, termios};
        let flags = pty::OpenptFlags::RDWR | pty::OpenptFlags::NOCTTY | pty::OpenptFlags::CLOEXEC;
        let mut master = File::from(pty::openpt(flags)?);
        pty::unlockpt(&master)?;
        let slave = File::from(pty::ioctl_tiocgptpeer(&master, flags)?);
        let original = termios::tcgetattr(&slave)?;
        for keys in [
            "a🙂\u{7f}中\n".as_bytes(),
            b"a\xff\x7f\xe4\xb8\xad\n",
            b"discard\x03",
        ] {
            {
                let _mode = InputMode::hide(&slave)?;
                let active = termios::tcgetattr(&slave)?;
                assert!(
                    !active
                        .local_modes
                        .intersects(termios::LocalModes::ECHO | termios::LocalModes::ICANON)
                );
                master.write_all(keys)?;
                let result = edit(|| terminal::read_char(&slave));
                if keys.ends_with(b"\n") {
                    assert_eq!(result?.as_str(), "a中");
                } else {
                    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
                }
            }
            let restored = termios::tcgetattr(&slave)?;
            assert_eq!(restored.local_modes, original.local_modes);
            assert_eq!(restored.input_modes, original.input_modes);
        }
        Ok(())
    }

    #[test]
    fn editing_preserves_unicode_and_ignores_navigation_keys() {
        let long = "é🙂".repeat(65);
        assert_eq!(type_keys(&format!("{long}\r")).unwrap().as_str(), long);
        assert_eq!(
            type_keys("ab🙂\u{7f}中\u{1b}[D\r").unwrap().as_str(),
            "ab中"
        );
        assert_eq!(
            type_keys("old\u{15}two words  \u{17}字\n")
                .unwrap()
                .as_str(),
            "two 字"
        );
        assert_eq!(type_keys("\r").unwrap().as_str(), "");
    }

    #[test]
    fn interrupt_and_end_of_input_abort_the_prompt() {
        assert_eq!(
            type_keys("secret\u{3}").unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
        assert_eq!(
            type_keys("\u{4}").unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert_eq!(type_keys("abc\u{4}d\n").unwrap().as_str(), "abcd");
    }
}
