use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
};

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
            original: Some(terminal::hide_echo(input)?),
        })
    }

    fn restore(&mut self) -> io::Result<()> {
        if let Some(mode) = self.original.take() {
            terminal::set_mode(self.input, &mode)?;
        }
        Ok(())
    }
}

impl Drop for InputMode<'_> {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

pub(super) fn prompt() -> io::Result<String> {
    let input = OpenOptions::new()
        .read(true)
        .write(true)
        .open(terminal::INPUT)?;
    let mut output = OpenOptions::new().write(true).open(terminal::OUTPUT)?;
    let mut mode = InputMode::hide(&input)?;
    output.write_all(b"VNC password: ")?;
    output.flush()?;
    let password = terminal::read_line(&input);
    mode.restore()?;
    let _ = output.write_all(b"\n");
    let _ = output.flush();
    password
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use rustix::{pty, termios};

    #[test]
    fn pseudoterminal_hides_and_restores_echo_around_password_read() -> io::Result<()> {
        let flags = pty::OpenptFlags::RDWR | pty::OpenptFlags::NOCTTY | pty::OpenptFlags::CLOEXEC;
        let mut master = File::from(pty::openpt(flags)?);
        pty::unlockpt(&master)?;
        let slave = File::from(pty::ioctl_tiocgptpeer(&master, flags)?);
        let original = termios::tcgetattr(&slave)?;
        {
            let _mode = InputMode::hide(&slave)?;
            let active = termios::tcgetattr(&slave)?;
            assert!(!active.local_modes.contains(termios::LocalModes::ECHO));
            master.write_all(b"secret123\n")?;
            assert_eq!(terminal::read_line(&slave)?, "secret123");
        }
        let restored = termios::tcgetattr(&slave)?;
        assert_eq!(restored.local_modes, original.local_modes);
        Ok(())
    }
}
