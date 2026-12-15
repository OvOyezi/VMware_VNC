use std::{fs::File, io, os::windows::io::AsRawHandle, ptr};
use windows_sys::Win32::System::Console::{
    ENABLE_ECHO_INPUT, GetConsoleMode, ReadConsoleW, SetConsoleMode,
};

pub(super) const INPUT: &str = "CONIN$";
pub(super) const OUTPUT: &str = "CONOUT$";
pub(super) type Mode = u32;

pub(super) fn hide_echo(input: &File) -> io::Result<Mode> {
    let mut original = 0;
    if unsafe { GetConsoleMode(input.as_raw_handle(), &mut original) } == 0 {
        return Err(io::Error::last_os_error());
    }
    set_mode(input, &(original & !ENABLE_ECHO_INPUT))?;
    Ok(original)
}

pub(super) fn set_mode(input: &File, mode: &Mode) -> io::Result<()> {
    if unsafe { SetConsoleMode(input.as_raw_handle(), *mode) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn read_line(input: &File) -> io::Result<String> {
    let mut units = Vec::new();
    let mut chunk = [0u16; 256];
    loop {
        let mut count = 0u32;
        if unsafe {
            ReadConsoleW(
                input.as_raw_handle(),
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                &mut count,
                ptr::null(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if count == 0 {
            if units.is_empty() {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            break;
        }
        let slice = &chunk[..count as usize];
        units.extend_from_slice(slice);
        if slice.contains(&(b'\n' as u16)) || slice.contains(&(b'\r' as u16)) {
            break;
        }
    }
    while units
        .last()
        .is_some_and(|&u| u == b'\n' as u16 || u == b'\r' as u16)
    {
        units.pop();
    }
    String::from_utf16(&units).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}
