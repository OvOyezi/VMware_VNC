use rustix::termios::{self, InputModes, LocalModes, OptionalActions, SpecialCodeIndex};
use std::{
    fs::File,
    io::{self, Read},
};

pub(super) const INPUT: &str = "/dev/tty";
pub(super) const OUTPUT: &str = "/dev/tty";
pub(super) type Mode = termios::Termios;

pub(super) fn interrupt() -> io::Result<()> {
    use rustix::process::{Signal, getpid, kill_process};
    Ok(kill_process(getpid(), Signal::INT)?)
}

pub(super) fn hide_input(input: &File) -> io::Result<Mode> {
    let original = termios::tcgetattr(input)?;
    let mut hidden = original.clone();
    hidden.local_modes.remove(
        LocalModes::ECHO
            | LocalModes::ECHONL
            | LocalModes::ICANON
            | LocalModes::IEXTEN
            | LocalModes::ISIG,
    );
    hidden.input_modes.remove(InputModes::IXON);
    hidden.special_codes[SpecialCodeIndex::VMIN] = 1;
    hidden.special_codes[SpecialCodeIndex::VTIME] = 0;
    set_mode(input, &hidden)?;
    Ok(original)
}

pub(super) fn set_mode(input: &File, mode: &Mode) -> io::Result<()> {
    Ok(termios::tcsetattr(input, OptionalActions::Now, mode)?)
}

pub(super) fn read_char(mut input: &File) -> io::Result<Option<char>> {
    let mut bytes = [0u8; 4];
    loop {
        match input.read(&mut bytes[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    let len = match bytes[0] {
        0..=0x7f => return Ok(Some(bytes[0] as char)),
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => return Ok(Some(char::REPLACEMENT_CHARACTER)),
    };
    if let Err(err) = input.read_exact(&mut bytes[1..len]) {
        return if err.kind() == io::ErrorKind::UnexpectedEof {
            Ok(Some(char::REPLACEMENT_CHARACTER))
        } else {
            Err(err)
        };
    }
    let value = std::str::from_utf8(&bytes[..len])
        .ok()
        .and_then(|s| s.chars().next());
    Ok(Some(value.unwrap_or(char::REPLACEMENT_CHARACTER)))
}
