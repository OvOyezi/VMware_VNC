use crate::{
    api::Fields,
    frame::Rect,
    rfb::{self, Link},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::time::Duration;
use tokio::time::sleep;

#[derive(Clone, Debug)]
pub struct Chord {
    pub name: String,
    pub codes: Vec<u32>,
    pub mod_count: usize,
}

const SHIFT_L: u32 = 0xffe1;
const ALT_L: u32 = 0xffe9;
const NUMLOCK: u32 = 0xff7f;
const KEY_HOLD: Duration = Duration::from_millis(30);
const MOD_SETTLE: Duration = Duration::from_millis(10);
const INTER_KEY_GAP_CAP: Duration = Duration::from_millis(20);
const NUMLOCK_WAIT: Duration = Duration::from_millis(500);

const MODS: [(&str, u32); 8] = [
    ("ctrl", 0xffe3),
    ("ctrl_r", 0xffe4),
    ("alt", ALT_L),
    ("alt_r", 0xffea),
    ("shift", SHIFT_L),
    ("shift_r", 0xffe2),
    ("super", 0xffeb),
    ("super_r", 0xffec),
];

fn symbol(s: &str) -> Result<(String, u32)> {
    let name = s.to_ascii_lowercase();
    let named = match name.as_str() {
        "ctrl" | "control" | "control_l" | "ctrl_l" | "lctrl" => ("ctrl", 0xffe3),
        "ctrl_r" | "control_r" | "rctrl" => ("ctrl_r", 0xffe4),
        "alt" | "alt_l" | "lalt" => ("alt", ALT_L),
        "alt_r" | "ralt" | "altgr" => ("alt_r", 0xffea),
        "shift" | "shift_l" | "lshift" => ("shift", SHIFT_L),
        "shift_r" | "rshift" => ("shift_r", 0xffe2),
        "super" | "super_l" | "win" | "windows" | "meta" | "cmd" | "command" => ("super", 0xffeb),
        "super_r" | "win_r" | "meta_r" => ("super_r", 0xffec),
        "bsp" | "backspace" => ("bsp", 0xff08),
        "tab" => ("tab", 0xff09),
        "enter" | "return" => ("enter", 0xff0d),
        "pause" => ("pause", 0xff13),
        "escape" | "esc" => ("esc", 0xff1b),
        "home" => ("home", 0xff50),
        "left" => ("left", 0xff51),
        "up" => ("up", 0xff52),
        "right" => ("right", 0xff53),
        "down" => ("down", 0xff54),
        "pgup" | "pageup" | "prior" => ("pgup", 0xff55),
        "pgdn" | "pagedown" | "next" => ("pgdn", 0xff56),
        "end" => ("end", 0xff57),
        "ins" | "insert" => ("ins", 0xff63),
        "del" | "delete" => ("delete", 0xffff),
        "space" => ("space", 32),
        "print" | "printscreen" => ("print", 0xff61),
        "sysrq" => ("sysrq", 0xff15),
        "break" => ("break", 0xff6b),
        "equal" => ("equal", 61),
        "slash" => ("slash", 47),
        "backslash" => ("backslash", 92),
        "capslock" | "caps_lock" => ("capslock", 0xffe5),
        "numlock" | "num_lock" => ("numlock", NUMLOCK),
        "scrolllock" | "scroll_lock" => ("scrolllock", 0xff14),
        "menu" => ("menu", 0xff67),
        "kp_enter" => ("kp_enter", 0xff8d),
        "kp_multiply" => ("kp_multiply", 0xffaa),
        "kp_add" => ("kp_add", 0xffab),
        "kp_subtract" => ("kp_subtract", 0xffad),
        "kp_decimal" => ("kp_decimal", 0xffae),
        "kp_divide" => ("kp_divide", 0xffaf),
        "dead_grave" => ("dead_grave", 0xfe50),
        "dead_acute" => ("dead_acute", 0xfe51),
        "dead_circumflex" => ("dead_circumflex", 0xfe52),
        "dead_tilde" => ("dead_tilde", 0xfe53),
        "dead_diaeresis" => ("dead_diaeresis", 0xfe57),
        "plus" => ("+", 43),
        "minus" => ("-", 45),
        _ => {
            if let Some([digit @ b'0'..=b'9']) = name.strip_prefix("kp_").map(str::as_bytes) {
                let code = 0xffb0 + u32::from(digit - b'0');
                return Ok((name, code));
            }
            if let Some(n) = name
                .strip_prefix('f')
                .and_then(|n| n.parse::<u32>().ok())
                .filter(|n| (1..=35).contains(n))
            {
                return Ok((name, 0xffbd + n));
            }
            ensure!(s.chars().count() == 1, "unknown key {s}");
            let c = s.chars().next().unwrap();
            ensure!(!c.is_control(), "unsupported control character");
            return Ok((
                s.into(),
                if c as u32 <= 255 {
                    c as u32
                } else {
                    0x0100_0000 | c as u32
                },
            ));
        }
    };
    Ok((named.0.into(), named.1))
}

pub fn chord(text: &str) -> Result<Chord> {
    ensure!(
        !text.chars().any(char::is_control),
        "use a named control key"
    );
    let mut source = if text == " " {
        "space".into()
    } else {
        text.trim_ascii().to_owned()
    };
    ensure!(!source.is_empty(), "missing key");
    if source == "+" {
        source = "plus".into()
    } else if source == "-" {
        source = "minus".into()
    } else if source.ends_with(['+', '-']) {
        let last = source.pop().unwrap();
        ensure!(source.ends_with(['+', '-']), "empty key component");
        source.push_str(if last == '+' { "plus" } else { "minus" });
    }
    let mut mods = BTreeSet::new();
    let mut keys = Vec::new();
    for item in source.split(['+', '-']) {
        let (name, code) = symbol(item.trim_ascii())?;
        if let Some(i) = MODS.iter().position(|(_, v)| *v == code) {
            mods.insert(i);
        } else {
            keys.push((name, code));
        }
    }
    let shortcuts = mods.iter().any(|i| !matches!(i, 4 | 5));
    let mut tail = std::collections::BTreeMap::new();
    let mut shifted = false;
    for (mut name, mut code) in keys {
        if shortcuts && (65..=90).contains(&code) {
            code += 32;
            name = name.to_ascii_lowercase();
        }
        let implicit =
            (65..=90).contains(&code) || "~!@#$%^&*()_+{}|:\"<>?".chars().any(|c| c as u32 == code);
        shifted |= implicit;
        ensure!(tail.insert(code, name).is_none(), "duplicate key in chord");
    }
    if shifted && !mods.contains(&5) {
        mods.insert(4);
    }
    let mut display = mods.clone();
    if shifted && !mods.contains(&5) {
        display.remove(&4);
    }
    let mod_count = mods.len();
    let mut codes: Vec<_> = mods.iter().map(|i| MODS[*i].1).collect();
    let mut parts: Vec<String> = display.iter().map(|i| MODS[*i].0.into()).collect();
    let multi = parts.len() + tail.len() > 1;
    for (code, label) in tail {
        let label = if multi && label == "+" {
            "plus".into()
        } else if multi && label == "-" {
            "minus".into()
        } else {
            label
        };
        parts.push(label);
        codes.push(code);
    }
    ensure!(!codes.is_empty(), "empty chord");
    Ok(Chord {
        name: parts.join("-"),
        codes,
        mod_count,
    })
}

fn implicit_left_shift(c: &Chord) -> Option<u32> {
    (c.mod_count == 1 && c.codes.len() == 2 && c.codes[0] == SHIFT_L).then(|| c.codes[1])
}

enum WinAltItem {
    Key(u32),
    AltCode(Vec<u32>),
}

fn parse_win_alt(text: &str) -> Result<Vec<WinAltItem>> {
    let mut items = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                chars.next_if_eq(&'\n');
                items.push(WinAltItem::Key(0xff0d));
            }
            '\n' => items.push(WinAltItem::Key(0xff0d)),
            '\t' => items.push(WinAltItem::Key(0xff09)),
            ' '..='~' => {
                let digits = format!("{}", c as u32)
                    .bytes()
                    .map(|b| 0xffb0 + u32::from(b - b'0'))
                    .collect();
                items.push(WinAltItem::AltCode(digits));
            }
            _ => bail!(
                "win-alt mode only supports printable ASCII, tab, and newline; use vnc_text for other characters"
            ),
        }
    }
    Ok(items)
}

#[derive(Default)]
pub struct Input {
    held: Vec<Chord>,
    pressed: Vec<u32>,
    buttons: u8,
    position: (u32, u32),
}

pub(crate) fn button(name: &str) -> Result<u8> {
    match name {
        "left" => Ok(1),
        "middle" => Ok(2),
        "right" => Ok(4),
        _ => bail!("invalid mouse button"),
    }
}

impl Input {
    pub fn validate_chord(&self, c: &Chord) -> Result<()> {
        self.free_codes(&c.codes)
    }
    pub fn idle(&self) -> bool {
        self.pressed.is_empty() && self.buttons == 0
    }
    fn free_codes(&self, codes: &[u32]) -> Result<()> {
        ensure!(
            !codes.iter().any(|key| self.pressed.contains(key)),
            "chord overlaps held keys"
        );
        Ok(())
    }
    async fn press_codes(&mut self, link: &Link, codes: &[u32]) -> Result<()> {
        self.free_codes(codes)?;
        self.pressed.extend_from_slice(codes);
        if codes
            .iter()
            .any(|&code| matches!(code, 0xffe5 | NUMLOCK | 0xff14))
        {
            link.state.lock().leds = None;
        }
        Self::send_codes(link, codes, true).await
    }
    async fn release_codes(&mut self, link: &Link, codes: &[u32]) -> Result<()> {
        Self::send_codes(link, codes, false).await?;
        self.pressed.retain(|code| !codes.contains(code));
        Ok(())
    }
    async fn press(&mut self, link: &Link, c: &Chord) -> Result<()> {
        self.free_codes(&c.codes)?;
        if c.mod_count == 0 || c.mod_count == c.codes.len() {
            return self.press_codes(link, &c.codes).await;
        }
        let (mods, keys) = c.codes.split_at(c.mod_count);
        self.press_codes(link, mods).await?;
        sleep(MOD_SETTLE).await;
        self.press_codes(link, keys).await
    }
    async fn release(&mut self, link: &Link, c: &Chord) -> Result<()> {
        if c.mod_count == 0 || c.mod_count == c.codes.len() {
            return self.release_codes(link, &c.codes).await;
        }
        let (mods, keys) = c.codes.split_at(c.mod_count);
        self.release_codes(link, keys).await?;
        sleep(MOD_SETTLE).await;
        self.release_codes(link, mods).await
    }
    async fn send_codes(link: &Link, codes: &[u32], down: bool) -> Result<()> {
        if let [single] = codes {
            return link.send(&rfb::key(*single, down)).await;
        }
        let mut packet = Vec::with_capacity(8 * codes.len());
        if down {
            for code in codes {
                packet.extend_from_slice(&rfb::key(*code, true));
            }
        } else {
            for code in codes.iter().rev() {
                packet.extend_from_slice(&rfb::key(*code, false));
            }
        }
        link.send(&packet).await
    }
    pub async fn stroke(&mut self, link: &Link, c: &Chord, hold: Duration) -> Result<()> {
        self.press(link, c).await?;
        if !hold.is_zero() {
            sleep(hold).await;
        }
        self.release(link, c).await
    }
    async fn tap_code(&mut self, link: &Link, code: u32, hold: Duration) -> Result<()> {
        self.press_codes(link, &[code]).await?;
        if !hold.is_zero() {
            sleep(hold).await;
        }
        self.release_codes(link, &[code]).await
    }
    async fn motion(&mut self, link: &Link, x: u32, y: u32, mask: u8) -> Result<()> {
        self.position = (x, y);
        self.buttons = mask;
        link.send(&rfb::pointer(x, y, mask)).await
    }
    pub async fn cleanup(&mut self, link: &Link) {
        for key in self.pressed.drain(..).rev() {
            let _ = link.send(&rfb::key(key, false)).await;
        }
        if self.buttons != 0 {
            let _ = link
                .send(&rfb::pointer(self.position.0, self.position.1, 0))
                .await;
        }
        self.buttons = 0;
        self.held.clear();
    }
    pub fn validate_point(screen: Rect, x: i64, y: i64) -> Result<(u32, u32)> {
        let x = u32::try_from(x)?;
        let y = u32::try_from(y)?;
        ensure!(
            screen.has(x, y),
            "pointer coordinates are outside the observed desktop"
        );
        Ok((x, y))
    }
    pub async fn click(&mut self, link: &Link, x: u32, y: u32, bit: u8, count: i64) -> Result<()> {
        ensure!(self.buttons & bit == 0, "button is already held");
        self.position_for_click(link, x, y).await?;
        for i in 0..count {
            self.click_once(link, x, y, bit).await?;
            if i + 1 < count {
                sleep(Duration::from_millis(40)).await;
            }
        }
        Ok(())
    }
    pub(crate) async fn position_for_click(&mut self, link: &Link, x: u32, y: u32) -> Result<()> {
        self.motion(link, x, y, self.buttons).await?;
        sleep(Duration::from_millis(150)).await;
        Ok(())
    }
    pub(crate) async fn click_once(&mut self, link: &Link, x: u32, y: u32, bit: u8) -> Result<()> {
        ensure!(self.buttons & bit == 0, "button is already held");
        self.motion(link, x, y, self.buttons | bit).await?;
        sleep(Duration::from_millis(80)).await;
        self.motion(link, x, y, self.buttons & !bit).await
    }
    pub async fn act(
        &mut self,
        link: &Link,
        op: &str,
        a: &Value,
        screen: Rect,
        budget: Duration,
    ) -> Result<Value> {
        let ms = Duration::from_millis;
        let point = |kx, ky| Self::validate_point(screen, a.int(kx)?, a.int(ky)?);
        match op {
            "wake" => {
                ensure!(
                    self.pressed.is_empty() && self.buttons == 0,
                    "release held input before waking the display"
                );
                let (x, y) = self.position;
                let next = if x > 0 { x - 1 } else { 1 };
                self.motion(link, next, y, 0).await?;
                self.motion(link, x, y, 0).await?;
                Ok(
                    json!({"wake_sent":true,"input":"pointer-motion-only","application_verified":false,"next_action":"Capture the display to check its state."}),
                )
            }
            "keypress" | "key_down" | "key_up" => {
                let c = chord(a.string("key")?)?;
                match op {
                    "keypress" => {
                        self.stroke(link, &c, KEY_HOLD).await?;
                        Ok(json!({"pressed":c.name}))
                    }
                    "key_down" => {
                        self.press(link, &c).await?;
                        self.held.push(c.clone());
                        Ok(json!({"key_down":c.name}))
                    }
                    _ => {
                        let index = self
                            .held
                            .iter()
                            .position(|old| old.codes == c.codes)
                            .context("no matching complete held chord")?;
                        self.release(link, &c).await?;
                        self.held.remove(index);
                        Ok(json!({"key_up":c.name}))
                    }
                }
            }
            "move" => {
                let (x, y) = point("x", "y")?;
                self.motion(link, x, y, self.buttons).await?;
                Ok(json!({"moved":true,"x":x,"y":y}))
            }
            "click" | "scroll" => {
                let (x, y) = point("x", "y")?;
                if op == "click" {
                    let name = a.string("button")?;
                    let n = a.int("count")?;
                    ensure!((1..=3).contains(&n), "click count must be 1 to 3");
                    ensure!(
                        ms(150 + 80 * n as u64 + 40 * (n as u64 - 1)) <= budget,
                        "click exceeds action budget"
                    );
                    self.click(link, x, y, button(name)?, n).await?;
                    Ok(json!({"clicked":name,"count":n,"x":x,"y":y}))
                } else {
                    let direction = a.string("direction")?;
                    let n = a.int("amount")?;
                    ensure!((1..=20).contains(&n), "scroll amount must be 1 to 20");
                    let bit = match direction {
                        "up" => 8,
                        "down" => 16,
                        "left" => 32,
                        "right" => 64,
                        _ => bail!("invalid scroll direction"),
                    };
                    ensure!(
                        ms(150 + 80 * n as u64 + 40 * (n as u64 - 1)) <= budget,
                        "scroll exceeds action budget"
                    );
                    self.click(link, x, y, bit, n).await?;
                    Ok(json!({"scrolled":direction,"amount":n,"x":x,"y":y}))
                }
            }
            "mouse_down" | "mouse_up" => {
                let (x, y) = point("x", "y")?;
                let name = a.string("button")?;
                let bit = button(name)?;
                let down = op == "mouse_down";
                ensure!(
                    (self.buttons & bit == 0) == down,
                    "mouse button state does not match request"
                );
                self.motion(link, x, y, self.buttons).await?;
                sleep(ms(150)).await;
                self.motion(link, x, y, self.buttons ^ bit).await?;
                Ok(json!({(op):name,"x":x,"y":y}))
            }
            "drag" => {
                let (x, y) = point("x1", "y1")?;
                let (ex, ey) = point("x2", "y2")?;
                let name = a.string("button")?;
                let bit = button(name)?;
                ensure!(self.buttons & bit == 0, "drag button already held");
                let steps = i64::from(x.abs_diff(ex).max(y.abs_diff(ey))).clamp(1, 30);
                ensure!(
                    ms(310 + 20 * steps as u64) <= budget,
                    "drag exceeds action budget"
                );
                self.motion(link, x, y, self.buttons).await?;
                sleep(ms(150)).await;
                self.motion(link, x, y, self.buttons | bit).await?;
                sleep(ms(80)).await;
                for i in 1..=steps {
                    let lerp = |a: u32, b: u32| {
                        (a as f64 + (b as f64 - a as f64) * i as f64 / steps as f64).round() as u32
                    };
                    self.motion(link, lerp(x, ex), lerp(y, ey), self.buttons)
                        .await?;
                    sleep(ms(20)).await;
                }
                sleep(ms(80)).await;
                self.motion(link, ex, ey, self.buttons & !bit).await?;
                Ok(json!({"dragged":name,"from":[x,y],"to":[ex,ey]}))
            }
            "type_keys" => self.type_keys(link, a, budget).await,
            _ => bail!("unknown input operation"),
        }
    }
    async fn type_keys(&mut self, link: &Link, a: &Value, budget: Duration) -> Result<Value> {
        let text = a.string("text")?;
        let mode = a.string("entry_mode")?;
        let delay = a.int("delay_ms")?;
        ensure!(
            (0..=1000).contains(&delay) && text.chars().count() <= 100_000,
            "invalid text length or key delay"
        );
        ensure!(
            self.idle(),
            "release held keys and mouse buttons before text input"
        );
        let check_caps = || -> Result<()> {
            if let Some(expected) = a["expect_caps_lock"].as_bool() {
                let s = link.state.lock();
                ensure!(
                    s.leds.as_ref().and_then(|v| v["caps_lock"].as_bool()) == Some(expected),
                    "Caps Lock is unknown or differs from expectation"
                );
            }
            Ok(())
        };
        check_caps()?;
        let minimum_delay = match mode {
            "direct" | "win-alt" => 10,
            "richedit-hex" => 20,
            "gtk-hex" => 40,
            _ => bail!("unknown keyboard entry mode"),
        };
        let delay = Duration::from_millis(delay.max(minimum_delay) as u64);
        let gap = delay.min(INTER_KEY_GAP_CAP);
        if mode == "win-alt" {
            return self
                .type_win_alt(link, text, delay, gap, budget, &check_caps)
                .await;
        }
        let mut strokes = Vec::new();
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            if mode == "direct" {
                let key = match c {
                    '\r' => {
                        chars.next_if_eq(&'\n');
                        "enter".into()
                    }
                    '\n' => "enter".into(),
                    '\t' => "tab".into(),
                    ' ' => "space".into(),
                    _ => c.to_string(),
                };
                strokes.push(chord(&key)?);
            } else {
                ensure!(
                    !c.is_control(),
                    "control characters cannot be entered in hexadecimal mode"
                );
                let digits = format!("{:04x}", c as u32);
                if mode == "gtk-hex" {
                    strokes.push(chord("ctrl-shift-u")?);
                }
                for hex in digits.chars() {
                    strokes.push(chord(&hex.to_string())?);
                }
                if mode == "richedit-hex" {
                    for _ in 0..digits.len() {
                        strokes.push(chord("shift-left")?);
                    }
                    strokes.push(chord("alt-x")?);
                } else {
                    strokes.push(chord("enter")?);
                }
            }
        }
        for stroke in &strokes {
            self.free_codes(&stroke.codes)?;
        }
        let planned = if mode == "direct" {
            direct_duration(&strokes, delay, gap)
        } else {
            chord_sequence_duration(&strokes, delay, gap)
        };
        ensure!(
            planned <= budget,
            "expanded keyboard input exceeds action budget"
        );
        if mode == "direct" {
            self.send_direct(link, &strokes, delay, gap, &check_caps)
                .await?;
        } else {
            for (i, c) in strokes.iter().enumerate() {
                check_caps()?;
                self.stroke(link, c, delay).await?;
                if i + 1 < strokes.len() {
                    sleep(gap).await;
                }
            }
        }
        check_caps()?;
        let n = text.chars().count();
        let mut out = json!({
            "submitted_characters": n,
            "typed_characters": n,
            "effective_key_delay_ms": delay.as_millis() as u64,
            "inter_key_gap_ms": gap.as_millis() as u64,
            "transport": "keys",
            "input_method_sensitive": true,
            "paste_sent": false,
            "application_verified": false
        });
        if mode != "direct" {
            out["entry_mode"] = mode.into();
            out["key_strokes"] = strokes.len().into();
        }
        if mode == "gtk-hex" {
            out["next_action"] = "Check the resulting text. When the active input method intercepts GTK Unicode composition, use vnc_text with a negotiated clipboard or a bound guest profile.".into();
        } else if mode == "richedit-hex" {
            out["next_action"] = "Check the resulting text. Active Chinese input methods intercept lowercase hex letters a-f; use vnc_text or entry_mode=win-alt for Windows ASCII.".into();
        }
        Ok(out)
    }

    async fn send_direct(
        &mut self,
        link: &Link,
        strokes: &[Chord],
        delay: Duration,
        gap: Duration,
        check_caps: &impl Fn() -> Result<()>,
    ) -> Result<()> {
        // Hold Shift_L across consecutive shifted characters to avoid per-character Shift
        // flapping, which can trigger standalone-Shift IME toggles under VMware VNC load.
        let mut shift_held = false;
        for (i, stroke) in strokes.iter().enumerate() {
            check_caps()?;
            let has_next = i + 1 < strokes.len();
            if let Some(key) = implicit_left_shift(stroke) {
                if !shift_held {
                    self.press_codes(link, &[SHIFT_L]).await?;
                    sleep(MOD_SETTLE).await;
                    shift_held = true;
                }
                self.tap_code(link, key, delay).await?;
                let next_shifted = strokes
                    .get(i + 1)
                    .is_some_and(|next| implicit_left_shift(next).is_some());
                if next_shifted {
                    sleep(gap).await;
                } else {
                    sleep(MOD_SETTLE).await;
                    self.release_codes(link, &[SHIFT_L]).await?;
                    shift_held = false;
                    if has_next {
                        sleep(gap).await;
                    }
                }
            } else {
                self.stroke(link, stroke, delay).await?;
                if has_next {
                    sleep(gap).await;
                }
            }
        }
        Ok(())
    }

    async fn type_win_alt(
        &mut self,
        link: &Link,
        text: &str,
        delay: Duration,
        gap: Duration,
        budget: Duration,
        check_caps: &impl Fn() -> Result<()>,
    ) -> Result<Value> {
        let items = parse_win_alt(text)?;
        let needs_num_lock = items
            .iter()
            .any(|item| matches!(item, WinAltItem::AltCode(_)));
        let toggle_num_lock = if needs_num_lock {
            let num_lock = link
                .state
                .lock()
                .leds
                .as_ref()
                .and_then(|v| v["num_lock"].as_bool())
                .context("win-alt requires known Num Lock LED state from the VNC server")?;
            !num_lock
        } else {
            false
        };
        let planned = win_alt_duration(&items, delay, gap, toggle_num_lock);
        ensure!(
            planned <= budget,
            "expanded keyboard input exceeds action budget"
        );
        if toggle_num_lock {
            self.tap_code(link, NUMLOCK, KEY_HOLD).await?;
            let confirmed = link
                .await_led("num_lock", true, NUMLOCK_WAIT.min(budget))
                .await?;
            ensure!(
                confirmed,
                "could not confirm Num Lock ON before win-alt input"
            );
            sleep(gap).await;
        }
        let mut strokes = usize::from(toggle_num_lock) * 2;
        let typed = async {
            for (i, item) in items.iter().enumerate() {
                check_caps()?;
                match item {
                    WinAltItem::Key(code) => {
                        self.tap_code(link, *code, delay).await?;
                        strokes += 1;
                    }
                    WinAltItem::AltCode(digits) => {
                        self.press_codes(link, &[ALT_L]).await?;
                        sleep(MOD_SETTLE).await;
                        for (j, &kp) in digits.iter().enumerate() {
                            self.tap_code(link, kp, delay).await?;
                            strokes += 1;
                            if j + 1 < digits.len() {
                                sleep(gap).await;
                            }
                        }
                        sleep(MOD_SETTLE).await;
                        self.release_codes(link, &[ALT_L]).await?;
                    }
                }
                if i + 1 < items.len() {
                    sleep(gap).await;
                }
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;
        let restore = if toggle_num_lock {
            sleep(gap).await;
            let result = self.tap_code(link, NUMLOCK, KEY_HOLD).await;
            if result.is_ok() {
                let _ = link
                    .await_led("num_lock", false, NUMLOCK_WAIT.min(budget))
                    .await;
            }
            result
        } else {
            Ok(())
        };
        typed?;
        restore?;
        check_caps()?;
        let n = text.chars().count();
        Ok(json!({
            "submitted_characters": n,
            "typed_characters": n,
            "effective_key_delay_ms": delay.as_millis() as u64,
            "inter_key_gap_ms": gap.as_millis() as u64,
            "entry_mode": "win-alt",
            "key_strokes": strokes,
            "num_lock_toggled": toggle_num_lock,
            "transport": "keys",
            "input_method_sensitive": false,
            "paste_sent": false,
            "application_verified": false
        }))
    }
}

fn chord_duration(c: &Chord, hold: Duration) -> Duration {
    if c.mod_count > 0 && c.mod_count < c.codes.len() {
        hold + MOD_SETTLE * 2
    } else {
        hold
    }
}

fn chord_sequence_duration(strokes: &[Chord], hold: Duration, gap: Duration) -> Duration {
    let mut total = Duration::ZERO;
    for (i, c) in strokes.iter().enumerate() {
        total += chord_duration(c, hold);
        if i + 1 < strokes.len() {
            total += gap;
        }
    }
    total
}

fn direct_duration(strokes: &[Chord], hold: Duration, gap: Duration) -> Duration {
    let mut total = Duration::ZERO;
    let mut shift_held = false;
    for (i, stroke) in strokes.iter().enumerate() {
        let has_next = i + 1 < strokes.len();
        if implicit_left_shift(stroke).is_some() {
            if !shift_held {
                total += MOD_SETTLE;
                shift_held = true;
            }
            total += hold;
            let next_shifted = strokes
                .get(i + 1)
                .is_some_and(|next| implicit_left_shift(next).is_some());
            if next_shifted {
                total += gap;
            } else {
                total += MOD_SETTLE;
                shift_held = false;
                if has_next {
                    total += gap;
                }
            }
        } else {
            total += chord_duration(stroke, hold);
            if has_next {
                total += gap;
            }
        }
    }
    total
}

fn win_alt_duration(
    items: &[WinAltItem],
    hold: Duration,
    gap: Duration,
    toggle_num_lock: bool,
) -> Duration {
    let mut total = if toggle_num_lock {
        KEY_HOLD * 2 + gap * 2
    } else {
        Duration::ZERO
    };
    for (i, item) in items.iter().enumerate() {
        match item {
            WinAltItem::Key(_) => total += hold,
            WinAltItem::AltCode(digits) => {
                total += MOD_SETTLE * 2
                    + hold * digits.len() as u32
                    + gap * digits.len().saturating_sub(1) as u32;
            }
        }
        if i + 1 < items.len() {
            total += gap;
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keypad_and_dead_keys_have_distinct_wire_codes() {
        assert_eq!(chord("ctrl+KP_0").unwrap().codes, [0xffe3, 0xffb0]);
        assert_eq!(chord("kp_9").unwrap().codes, [0xffb9]);
        assert_eq!(chord("kp_enter").unwrap().codes, [0xff8d]);
        assert_eq!(chord("dead_acute").unwrap().codes, [0xfe51]);
        assert!(chord("kp_10").is_err());
    }

    #[test]
    fn unicode_whitespace_is_preserved_as_a_key() {
        assert_eq!(chord("\u{a0}").unwrap().codes, [0xa0]);
        assert_eq!(chord("\u{2009}").unwrap().codes, [0x0100_2009]);
        assert_eq!(chord(" ctrl + a ").unwrap().codes, [0xffe3, 0x61]);
    }

    #[test]
    fn chord_tracks_modifier_prefix_and_win_alt_rejects_non_ascii() {
        let upper = chord("A").unwrap();
        assert_eq!(upper.codes, [SHIFT_L, b'A' as u32]);
        assert_eq!(upper.mod_count, 1);
        assert_eq!(implicit_left_shift(&upper), Some(b'A' as u32));

        let lower = chord("a").unwrap();
        assert_eq!(lower.mod_count, 0);
        assert_eq!(implicit_left_shift(&lower), None);

        let items = parse_win_alt("Ah\r\n\t").unwrap();
        assert_eq!(items.len(), 4);
        assert!(matches!(&items[0], WinAltItem::AltCode(d) if d == &[0xffb6, 0xffb5]));
        assert!(matches!(&items[1], WinAltItem::AltCode(d) if d == &[0xffb1, 0xffb0, 0xffb4]));
        assert!(matches!(&items[2], WinAltItem::Key(0xff0d)));
        assert!(matches!(&items[3], WinAltItem::Key(0xff09)));
        assert!(parse_win_alt("中").is_err());
    }
}
