use std::{fs::File, io, os::windows::io::AsRawHandle, ptr};
use windows_sys::Win32::System::Console::{
    ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT, ENABLE_VIRTUAL_TERMINAL_INPUT,
    GetConsoleMode, ReadConsoleW, SetConsoleMode,
};

pub(super) const INPUT: &str = "CONIN$";
pub(super) const OUTPUT: &str = "CONOUT$";
pub(super) type Mode = u32;

pub(super) fn interrupt() -> io::Result<()> {
    std::process::exit(windows_sys::Win32::Foundation::STATUS_CONTROL_C_EXIT)
}

pub(super) fn hide_input(input: &File) -> io::Result<Mode> {
    let mut original = 0;
    if unsafe { GetConsoleMode(input.as_raw_handle(), &mut original) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let flags = ENABLE_ECHO_INPUT
        | ENABLE_LINE_INPUT
        | ENABLE_PROCESSED_INPUT
        | ENABLE_VIRTUAL_TERMINAL_INPUT;
    set_mode(input, &(original & !flags))?;
    Ok(original)
}

pub(super) fn set_mode(input: &File, mode: &Mode) -> io::Result<()> {
    if unsafe { SetConsoleMode(input.as_raw_handle(), *mode) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn read_unit(input: &File) -> io::Result<Option<u16>> {
    let mut unit = 0u16;
    let mut count = 0;
    if unsafe {
        ReadConsoleW(
            input.as_raw_handle(),
            (&mut unit as *mut u16).cast(),
            1,
            &mut count,
            ptr::null(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok((count != 0).then_some(unit))
}

pub(super) fn read_char(input: &File) -> io::Result<Option<char>> {
    let Some(first) = read_unit(input)? else {
        return Ok(None);
    };
    if (0xd800..=0xdbff).contains(&first) {
        let units = std::iter::once(first).chain(read_unit(input)?);
        let c = char::decode_utf16(units)
            .next()
            .unwrap()
            .unwrap_or(char::REPLACEMENT_CHARACTER);
        return Ok(Some(c));
    }
    Ok(Some(
        char::from_u32(first.into()).unwrap_or(char::REPLACEMENT_CHARACTER),
    ))
}
