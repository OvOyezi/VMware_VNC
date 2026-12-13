use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};
use std::{mem, ptr, thread, time::Duration};
use windows_sys::Win32::{
    Foundation::{GlobalFree, HWND},
    System::{
        DataExchange::{
            CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
        },
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
    },
    UI::{
        Input::{
            Ime::{
                IMC_SETCONVERSIONMODE, IMC_SETOPENSTATUS, IME_CMODE_FULLSHAPE, IME_CMODE_NATIVE,
                IME_CMODE_SYMBOL, ImmGetDefaultIMEWnd,
            },
            KeyboardAndMouse::{
                GetKeyboardLayout, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
                KEYEVENTF_UNICODE, SendInput, VK_RETURN, VK_TAB,
            },
        },
        WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo,
            GetWindowThreadProcessId, SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW,
            WM_IME_CONTROL,
        },
    },
};

const UNICODE: u32 = 13;
const INPUT_CHUNK_SIZE: usize = 128;
const IMC_GETCONVERSIONMODE: usize = 0x0001;
const IMC_GETOPENSTATUS: usize = 0x0005;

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

fn key_input(vk: u16, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

pub fn inject_unicode(text: &str) -> Result<Value> {
    let fg = unsafe { GetForegroundWindow() };
    ensure!(
        !fg.is_null(),
        "no foreground window is available for Unicode input"
    );
    let mut events = Vec::with_capacity(text.len() * 2);
    let mut chars = text.chars().peekable();
    let mut utf16 = [0u16; 2];
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                chars.next_if_eq(&'\n');
                events.push(key_input(VK_RETURN, 0, 0));
                events.push(key_input(VK_RETURN, 0, KEYEVENTF_KEYUP));
            }
            '\n' => {
                events.push(key_input(VK_RETURN, 0, 0));
                events.push(key_input(VK_RETURN, 0, KEYEVENTF_KEYUP));
            }
            '\t' => {
                events.push(key_input(VK_TAB, 0, 0));
                events.push(key_input(VK_TAB, 0, KEYEVENTF_KEYUP));
            }
            _ => {
                for unit in c.encode_utf16(&mut utf16).iter().copied() {
                    events.push(key_input(0, unit, KEYEVENTF_UNICODE));
                    events.push(key_input(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
                }
            }
        }
    }
    let chunks = events.chunks(INPUT_CHUNK_SIZE);
    let total_chunks = chunks.len();
    let mut sent_total = 0usize;
    for (index, chunk) in chunks.enumerate() {
        let sent = unsafe {
            SendInput(
                chunk.len() as u32,
                chunk.as_ptr(),
                mem::size_of::<INPUT>() as i32,
            )
        } as usize;
        sent_total += sent;
        if sent != chunk.len() {
            return Ok(json!({
                "backend": "windows-sendinput",
                "blocked": true,
                "events_sent": sent_total,
                "expected_events": events.len()
            }));
        }
        if index + 1 < total_chunks {
            thread::sleep(Duration::from_millis(2));
        }
    }
    Ok(json!({
        "backend": "windows-sendinput",
        "blocked": false,
        "events_sent": sent_total,
        "expected_events": events.len()
    }))
}

fn focused_window() -> Result<(HWND, u32)> {
    let fg = unsafe { GetForegroundWindow() };
    ensure!(!fg.is_null(), "no foreground window is available");
    let fg_tid = unsafe { GetWindowThreadProcessId(fg, ptr::null_mut()) };
    ensure!(fg_tid != 0, "could not resolve foreground thread");
    let mut info: GUITHREADINFO = unsafe { mem::zeroed() };
    info.cbSize = mem::size_of::<GUITHREADINFO>() as u32;
    if unsafe { GetGUIThreadInfo(fg_tid, &mut info) } != 0 && !info.hwndFocus.is_null() {
        let focus_tid = unsafe { GetWindowThreadProcessId(info.hwndFocus, ptr::null_mut()) };
        if focus_tid != 0 {
            return Ok((info.hwndFocus, focus_tid));
        }
    }
    Ok((fg, fg_tid))
}

fn ime_control(ime_wnd: HWND, cmd: usize, arg: isize) -> Option<usize> {
    let mut out = 0usize;
    let ok = unsafe {
        SendMessageTimeoutW(
            ime_wnd,
            WM_IME_CONTROL,
            cmd,
            arg,
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            500,
            &mut out,
        )
    };
    (ok != 0).then_some(out)
}

pub fn query_ime() -> Result<Value> {
    let (target, tid) = focused_window()?;
    let hkl = unsafe { GetKeyboardLayout(tid) } as usize;
    let lang_id = (hkl & 0xffff) as u16;
    let ime_wnd = unsafe { ImmGetDefaultIMEWnd(target) };
    if ime_wnd.is_null() {
        let ime_mode = ((lang_id & 0x3ff) == 0x009).then_some("alphanumeric");
        return Ok(json!({
            "backend": "windows-ime",
            "hkl": format!("0x{hkl:08x}"),
            "lang_id": format!("0x{lang_id:04x}"),
            "ime_window": false,
            "ime_open": null,
            "conversion_mode": null,
            "ime_mode": ime_mode,
            "character_width": null,
            "punctuation": null
        }));
    }
    let open = ime_control(ime_wnd, IMC_GETOPENSTATUS, 0).map(|v| v != 0);
    let conv = ime_control(ime_wnd, IMC_GETCONVERSIONMODE, 0).map(|v| v as u32);
    let ime_mode = match (open, conv) {
        (Some(false), _) => Some("alphanumeric"),
        (_, Some(c)) if c & IME_CMODE_NATIVE != 0 => Some("native"),
        (_, Some(_)) => Some("alphanumeric"),
        _ => None,
    };
    let character_width = match (open, conv) {
        (Some(false), _) => Some("half"),
        (_, Some(c)) if c & IME_CMODE_FULLSHAPE != 0 => Some("full"),
        (_, Some(_)) => Some("half"),
        _ => None,
    };
    let punctuation = match (open, conv) {
        (Some(false), _) => Some("ascii"),
        (_, Some(c)) if c & IME_CMODE_SYMBOL != 0 => Some("native"),
        (_, Some(_)) => Some("ascii"),
        _ => None,
    };
    Ok(json!({
        "backend": "windows-ime",
        "hkl": format!("0x{hkl:08x}"),
        "lang_id": format!("0x{lang_id:04x}"),
        "ime_window": true,
        "ime_open": open,
        "conversion_mode": conv,
        "ime_mode": ime_mode,
        "character_width": character_width,
        "punctuation": punctuation
    }))
}

pub fn set_ime(requested: &str) -> Result<Value> {
    ensure!(
        matches!(requested, "alphanumeric" | "native"),
        "unsupported IME mode"
    );
    let (target, _) = focused_window()?;
    let ime_wnd = unsafe { ImmGetDefaultIMEWnd(target) };
    ensure!(
        !ime_wnd.is_null(),
        "focused window has no controllable IME window"
    );
    match requested {
        "alphanumeric" => {
            let _ = ime_control(ime_wnd, IMC_SETCONVERSIONMODE as usize, 0);
            let mut state = query_ime()?;
            if state["ime_mode"] != "alphanumeric" {
                let _ = ime_control(ime_wnd, IMC_SETOPENSTATUS as usize, 0);
                state = query_ime()?;
            }
            state["requested"] = requested.into();
            state["applied"] = (state["ime_mode"] == requested).into();
            Ok(state)
        }
        "native" => {
            let _ = ime_control(ime_wnd, IMC_SETOPENSTATUS as usize, 1);
            let mode = (IME_CMODE_NATIVE | IME_CMODE_SYMBOL) as isize;
            let _ = ime_control(ime_wnd, IMC_SETCONVERSIONMODE as usize, mode);
            let mut state = query_ime()?;
            state["requested"] = requested.into();
            state["applied"] = (state["ime_mode"] == requested).into();
            Ok(state)
        }
        _ => unreachable!(),
    }
}
