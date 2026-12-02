use anyhow::{Result, bail, ensure};
use std::{ptr, thread, time::Duration};
use windows_sys::Win32::{
    Foundation::{GlobalFree, HWND},
    System::{
        DataExchange::{
            CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
        },
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
    },
    UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow},
};
const UNICODE: u32 = 13;
struct Window(HWND);
impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}
struct Open;
impl Open {
    fn acquire(owner: HWND) -> Result<Self> {
        for _ in 0..60 {
            if unsafe { OpenClipboard(owner) } != 0 {
                return Ok(Self);
            }
            thread::sleep(Duration::from_millis(20));
        }
        bail!("clipboard is busy")
    }
}
impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}
pub fn prepare(text: &str) -> Result<&'static str> {
    let class: Vec<u16> = "STATIC".encode_utf16().chain([0]).collect();
    let owner = Window(unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            ptr::null(),
            0,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null(),
        )
    });
    ensure!(!owner.0.is_null(), "could not create a clipboard owner");
    let content: Vec<u16> = text.encode_utf16().chain([0]).collect();
    {
        let _open = Open::acquire(owner.0)?;
        unsafe {
            let mem = GlobalAlloc(GMEM_MOVEABLE, content.len() * 2);
            ensure!(!mem.is_null(), "clipboard allocation failed");
            let data = GlobalLock(mem).cast::<u16>();
            if data.is_null() {
                GlobalFree(mem);
                bail!("clipboard lock failed")
            }
            ptr::copy_nonoverlapping(content.as_ptr(), data, content.len());
            GlobalUnlock(mem);
            if EmptyClipboard() == 0 || SetClipboardData(UNICODE, mem).is_null() {
                GlobalFree(mem);
                bail!("clipboard update failed")
            }
        }
    }
    let _open = Open::acquire(owner.0)?;
    unsafe {
        let mem = GetClipboardData(UNICODE);
        ensure!(
            !mem.is_null() && GlobalSize(mem) >= content.len() * 2,
            "clipboard data missing"
        );
        let data = GlobalLock(mem).cast::<u16>();
        ensure!(!data.is_null(), "clipboard readback failed");
        let same = std::slice::from_raw_parts(data, content.len()) == content.as_slice();
        GlobalUnlock(mem);
        ensure!(same, "clipboard text differed on readback");
    }
    Ok("windows")
}
