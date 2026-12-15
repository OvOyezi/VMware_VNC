use rustix::termios::{self, LocalModes, OptionalActions};
use std::{
    fs::File,
    io::{self, BufRead, BufReader},
};

pub(super) const INPUT: &str = "/dev/tty";
pub(super) const OUTPUT: &str = "/dev/tty";
pub(super) type Mode = termios::Termios;

pub(super) fn hide_echo(input: &File) -> io::Result<Mode> {
    let original = termios::tcgetattr(input)?;
    let mut hidden = original.clone();
    hidden
        .local_modes
        .remove(LocalModes::ECHO | LocalModes::ECHONL);
    set_mode(input, &hidden)?;
    Ok(original)
}

pub(super) fn set_mode(input: &File, mode: &Mode) -> io::Result<()> {
    Ok(termios::tcsetattr(input, OptionalActions::Now, mode)?)
}

pub(super) fn read_line(input: &File) -> io::Result<String> {
    let mut reader = BufReader::new(input);
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    while line.ends_with(['\n', '\r']) {
        line.pop();
    }
    Ok(line)
}
