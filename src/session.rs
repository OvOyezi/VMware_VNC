use crate::{
    auth::VncAuth,
    config::{Config, Endpoint, Profile},
    frame::Rect,
    guest,
    input::{EntryMode, Input, MouseButton, ScrollDirection, chord},
    picture::{ImageFormat, InspectOptions, Point, Reply, Shot},
    rfb::{Link, monotonic},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyboardField {
    CapsLock,
    NumLock,
    ScrollLock,
    ImeMode,
    CharacterWidth,
}

impl KeyboardField {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CapsLock => "caps_lock",
            Self::NumLock => "num_lock",
            Self::ScrollLock => "scroll_lock",
            Self::ImeMode => "ime_mode",
            Self::CharacterWidth => "character_width",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImeMode {
    Alphanumeric,
    Native,
}

impl ImeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Alphanumeric => "alphanumeric",
            Self::Native => "native",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TextMethod {
    Auto,
    Clipboard,
    Guest,
    GuestUnicode,
}

impl TextMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Clipboard => "clipboard",
            Self::Guest => "guest",
            Self::GuestUnicode => "guest-unicode",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PasteKey {
    CtrlV,
    CtrlShiftV,
    ShiftInsert,
    MetaV,
}

impl PasteKey {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CtrlV => "ctrl-v",
            Self::CtrlShiftV => "ctrl-shift-v",
            Self::ShiftInsert => "shift-insert",
            Self::MetaV => "meta-v",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WaitCondition {
    Changed,
    Matches,
    Stable,
}

impl WaitCondition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Changed => "changed",
            Self::Matches => "matches",
            Self::Stable => "stable",
        }
    }
}

pub struct ScreenshotParams {
    pub image_format: ImageFormat,
    pub quality: u8,
    pub region: Option<Rect>,
    pub remember: bool,
}

pub struct InspectParams {
    pub region: Option<Rect>,
    pub reference_id: Option<String>,
    pub points: Vec<Point>,
    pub detail_region: Option<Rect>,
    pub zoom: u32,
    pub pixel_threshold: u8,
    pub frame_id: Option<String>,
}

pub struct ClickIfMatchesParams {
    pub x: u32,
    pub y: u32,
    pub button: MouseButton,
    pub reference_id: String,
    pub region: Option<Rect>,
    pub pixel_threshold: u8,
    pub verify_after_move: bool,
}

pub struct TextParams {
    pub text: String,
    pub method: TextMethod,
    pub paste_key: PasteKey,
    pub focus: Option<(u32, u32)>,
}

pub struct TypeKeysParams {
    pub text: String,
    pub delay_ms: u64,
    pub entry_mode: EntryMode,
    pub expect_caps_lock: Option<bool>,
    pub ime_mode: Option<ImeMode>,
}

pub struct WaitParams {
    pub condition: WaitCondition,
    pub reference_id: Option<String>,
    pub region: Option<Rect>,
    pub timeout_secs: f64,
    pub interval_secs: f64,
    pub stable_secs: f64,
    pub pixel_threshold: u8,
    pub max_changed_ratio: f64,
    pub image_format: ImageFormat,
    pub quality: u8,
}

pub struct WaitTracker {
    condition: WaitCondition,
    reference_id: Option<String>,
    pub duration: Duration,
    pub interval: Duration,
    stable: Duration,
    pixel_threshold: u8,
    max_changed_ratio: f64,
    image_format: ImageFormat,
    quality: u8,
    start: Instant,
    stable_start: Instant,
    pub anchor: Option<Shot>,
    samples: usize,
    comparisons: usize,
    total_bytes: u64,
    capture_seconds: f64,
    difference: Value,
    stable_elapsed: Duration,
    pub last: Option<Shot>,
    pub matched: bool,
}

impl WaitTracker {
    pub fn new(params: &WaitParams) -> Result<Self> {
        let duration =
            crate::config::seconds(params.timeout_secs, 0., crate::config::MAX_DURATION_SECS)?;
        let interval = crate::config::seconds(params.interval_secs, 0.1, 30.)?;
        let stable = crate::config::seconds(params.stable_secs, 0.1, 60.)?;
        ensure!(
            (0.0..=1.0).contains(&params.max_changed_ratio),
            "invalid visual comparison tolerance"
        );
        ensure!(
            params.condition != WaitCondition::Stable || stable <= duration,
            "stable interval exceeds the wait budget"
        );
        ensure!(
            (params.condition == WaitCondition::Stable) == params.reference_id.is_none(),
            "changed/matches require a reference; stable has its own reference"
        );
        let now = Instant::now();
        Ok(Self {
            condition: params.condition,
            reference_id: params.reference_id.clone(),
            duration,
            interval,
            stable,
            pixel_threshold: params.pixel_threshold,
            max_changed_ratio: params.max_changed_ratio,
            image_format: params.image_format,
            quality: params.quality,
            start: now,
            stable_start: now,
            anchor: None,
            samples: 0,
            comparisons: 0,
            total_bytes: 0,
            capture_seconds: 0.0,
            difference: Value::Null,
            stable_elapsed: Duration::ZERO,
            last: None,
            matched: false,
        })
    }

    pub fn expired(&self) -> bool {
        self.samples > 0 && self.start.elapsed() >= self.duration
    }

    pub fn remaining(&self, fallback: Duration) -> Duration {
        if self.duration.is_zero() {
            fallback
        } else {
            self.duration.saturating_sub(self.start.elapsed())
        }
    }

    pub fn next_sleep(&self) -> Duration {
        self.interval
            .min(self.duration.saturating_sub(self.start.elapsed()))
    }

    pub async fn record(&mut self, sampled: Shot) -> Result<bool> {
        self.samples += 1;
        self.total_bytes += sampled.received_bytes;
        self.capture_seconds += sampled.duration.as_secs_f64();
        if let Some(origin) = &self.anchor {
            let s_clone = sampled.clone();
            let o_clone = origin.clone();
            let thresh = self.pixel_threshold;
            self.difference =
                tokio::task::spawn_blocking(move || s_clone.difference(&o_clone, thresh)).await??;
            self.comparisons += 1;
            let within =
                self.difference["changed_ratio"].as_f64().unwrap() <= self.max_changed_ratio;
            self.matched = match self.condition {
                WaitCondition::Matches => within,
                WaitCondition::Changed => !within,
                WaitCondition::Stable => {
                    if !within {
                        self.anchor = Some(sampled.clone());
                        self.stable_start = Instant::now();
                    }
                    self.stable_elapsed = self.stable_start.elapsed();
                    within && self.stable_elapsed >= self.stable
                }
            };
        } else {
            self.anchor = Some(sampled.clone());
            self.stable_start = Instant::now();
        }
        self.last = Some(sampled);
        Ok(self.matched || self.start.elapsed() >= self.duration)
    }

    pub async fn finish(self) -> Result<Reply> {
        let last = self
            .last
            .context("visual wait expired before the first sample")?;
        let last_received = last.frame.received;
        let format = self.image_format;
        let quality = self.quality;
        let mut out =
            tokio::task::spawn_blocking(move || last.screenshot(format, quality)).await??;
        let extras = json!({
            "condition": self.condition.as_str(),
            "matched": self.matched,
            "timed_out": !self.matched,
            "samples": self.samples,
            "comparisons": self.comparisons,
            "elapsed_seconds": self.start.elapsed().as_secs_f64(),
            "timeout_seconds": self.duration.as_secs_f64(),
            "stable_for_seconds": if self.condition == WaitCondition::Stable { Some(self.stable.as_secs_f64()) } else { None },
            "observed_stable_seconds": if self.condition == WaitCondition::Stable { Some(self.stable_elapsed.as_secs_f64()) } else { None },
            "pixel_threshold": self.pixel_threshold,
            "max_changed_ratio": self.max_changed_ratio,
            "difference": self.difference,
            "reference_id": self.reference_id,
            "sampled_transport_bytes": self.total_bytes,
            "sampled_capture_seconds": self.capture_seconds,
            "last_sample_age_seconds": last_received.elapsed().as_secs_f64()
        });
        out.data
            .as_object_mut()
            .unwrap()
            .extend(extras.as_object().unwrap().clone());
        Ok(out)
    }
}

pub fn id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

pub fn offline(config: &Config) -> Value {
    json!({
        "connected": false,
        "connection_id": null,
        "screenshot_mode": config.mode,
        "host": null,
        "port": null,
        "transport": null,
        "name": null,
        "width": null,
        "height": null,
        "display_state": "disconnected",
        "guest_profile": null,
        "keyboard_state": {"ime_mode": null, "leds": null},
        "capabilities": {
            "literal_text_transport": null,
            "utf8_clipboard": false,
            "guest_text": false,
            "guest_unicode": false,
            "guest_ime": false,
            "preferred_encoding": config.encoding,
            "wire_encoding": null,
            "engine": "rust-rfb",
            "refresh_strategy": if config.mode == "auto" { "probe" } else { &config.mode },
            "fence": false
        }
    })
}

pub struct Desktop {
    pub id: String,
    endpoint: Endpoint,
    snapshot_auth: VncAuth,
    profile: Option<(String, Profile)>,
    pub link: Link,
    input: Input,
    guest: guest::Helper,
    last_ime_mode: Option<String>,
    observed: Option<Rect>,
    observed_resize: u64,
    ready: bool,
    strategy: String,
    refresh_failures: u8,
    pub latest: Option<Shot>,
    pub reference: Option<(String, Shot)>,
    sequence: u64,
}

impl Desktop {
    pub async fn connect(
        config: &Config,
        endpoint: Endpoint,
        auth: VncAuth,
        profile: Option<(String, Profile)>,
        fetch_initial_frame: bool,
    ) -> Result<Self> {
        let started = Instant::now();
        let link = Link::open(&endpoint, &auth, config, fetch_initial_frame).await?;
        let received_bytes = link.bytes.load(Ordering::Relaxed);
        let (initial_frame, observed, observed_resize) = {
            let live = link.state.lock();
            let frame = live.frame.clone();
            let bounds = frame.as_ref().map(|s| s.bounds());
            (frame, bounds, live.resizes)
        };
        let conn_id = id();
        let (latest, sequence) = if let (Some(frame), Some(bounds)) = (initial_frame, observed) {
            (
                Some(Shot {
                    frame,
                    desktop: bounds,
                    bounds,
                    image_origin: (0, 0),
                    id: format!("{conn_id}:1"),
                    received_bytes,
                    duration: started.elapsed(),
                    source: "framebuffer-update",
                }),
                1,
            )
        } else {
            (None, 0)
        };
        Ok(Self {
            id: conn_id,
            endpoint,
            snapshot_auth: if config.mode == "refresh" {
                VncAuth::Empty
            } else {
                auth
            },
            profile,
            link,
            input: Input::default(),
            guest: guest::Helper::default(),
            last_ime_mode: None,
            observed,
            observed_resize,
            ready: observed.is_some(),
            strategy: if config.mode == "auto" {
                "probe".into()
            } else {
                config.mode.clone()
            },
            refresh_failures: 0,
            latest,
            reference: None,
            sequence,
        })
    }

    pub fn ensure_connected(&self) -> Result<()> {
        ensure!(self.link.state.lock().connected, "desktop is disconnected");
        Ok(())
    }

    pub fn screen_bounds(&self) -> Result<Rect> {
        let live = self.link.state.lock();
        ensure!(live.connected, "desktop is disconnected");
        ensure!(live.desktop.area() > 0, "desktop geometry is unavailable");
        Ok(live.desktop)
    }

    fn observed_screen(&self, live: &crate::rfb::Live) -> Option<Rect> {
        self.observed.filter(|&seen| {
            self.ready
                && live.connected
                && live.desktop == seen
                && live.resizes == self.observed_resize
        })
    }

    fn observed_visual(&self) -> Result<Rect> {
        let live = self.link.state.lock();
        ensure!(live.connected, "desktop is disconnected");
        self.observed_screen(&live)
            .context("visual state belongs to an unavailable or resized desktop")
    }

    pub fn cached_status(&self, config: &Config) -> Value {
        let live = self.link.state.lock();
        if !live.connected {
            drop(live);
            return offline(config);
        }
        let utf8 = live.clipboard.enabled;
        let guest = self.profile.is_some();
        let windows_guest = self
            .profile
            .as_ref()
            .is_some_and(|(_, p)| p.guest_os == "windows");
        let observed = self.observed_screen(&live);
        let dims = if live.desktop.area() > 0 {
            Some(live.desktop)
        } else {
            observed
        };
        let wire_encoding = live.frame.as_ref().map(|f| f.encoding);
        let fence = live.fence;
        let leds = live.leds.clone();
        drop(live);
        json!({
            "connected": true,
            "connection_id": self.id,
            "screenshot_mode": config.mode,
            "host": self.endpoint.host,
            "port": self.endpoint.port,
            "transport": self.endpoint.kind,
            "name": self.link.name,
            "width": dims.map(|r| r.width),
            "height": dims.map(|r| r.height),
            "display_state": if observed.is_some() { "ready" } else { "unavailable" },
            "guest_profile": self.profile.as_ref().map(|(name, _)| name),
            "keyboard_state": {"ime_mode": self.last_ime_mode, "leds": leds},
            "capabilities": {
                "literal_text_transport": if utf8 { Some("clipboard") } else if guest { Some("guest") } else { None },
                "utf8_clipboard": utf8,
                "guest_text": guest,
                "guest_unicode": windows_guest,
                "guest_ime": windows_guest,
                "preferred_encoding": config.encoding,
                "wire_encoding": wire_encoding,
                "engine": "rust-rfb",
                "refresh_strategy": self.strategy,
                "fence": fence
            }
        })
    }

    pub async fn status(
        &mut self,
        config: &Config,
        keyboard_fields: Option<&[KeyboardField]>,
    ) -> Result<Value> {
        let mut status = self.cached_status(config);
        let Some(fields_req) = keyboard_fields else {
            return Ok(status);
        };
        if status["connected"] != true {
            return Ok(status);
        }
        let leds = self.link.state.lock().leds.clone();
        let wants_ime = fields_req
            .iter()
            .any(|f| matches!(f, KeyboardField::ImeMode | KeyboardField::CharacterWidth));
        let mut ime_report = None;
        let mut ime_error = None;
        if wants_ime
            && let Some((_, profile)) = self
                .profile
                .as_ref()
                .filter(|(_, p)| p.guest_os == "windows")
                .cloned()
        {
            match self.guest.query_ime(&profile).await {
                Ok(report) => {
                    if let Some(mode) = report["ime_mode"].as_str() {
                        self.last_ime_mode = Some(mode.to_owned());
                        status["keyboard_state"]["ime_mode"] = mode.into();
                    }
                    ime_report = Some(report);
                }
                Err(err) => ime_error = Some(format!("{err:#}")),
            }
        }
        let mut fields = json!({});
        let mut unresolved = Vec::new();
        for &field in fields_req {
            let k = field.as_str();
            let (value, source) = match field {
                KeyboardField::CapsLock | KeyboardField::NumLock | KeyboardField::ScrollLock => {
                    let v = leds.as_ref().and_then(|r| r.field(k)).map(Value::Bool);
                    let src = v
                        .as_ref()
                        .and_then(|_| leds.as_ref().map(|r| Value::String(r.source.into())));
                    (v, src)
                }
                KeyboardField::ImeMode | KeyboardField::CharacterWidth => {
                    let v = ime_report
                        .as_ref()
                        .and_then(|r| r.get(k))
                        .filter(|v| !v.is_null())
                        .cloned();
                    let src = v
                        .as_ref()
                        .map(|_| Value::String("windows-guest-ime".into()));
                    (v, src)
                }
            };
            fields[k] = json!({"value": value, "source": source});
            if value.is_none() && !unresolved.contains(&k) {
                unresolved.push(k);
            }
        }
        status["keyboard_state"]["fields"] = fields;
        status["keyboard_state"]["unresolved_fields"] = json!(unresolved);
        if let Some(report) = ime_report {
            status["keyboard_state"]["guest_ime"] = report;
        }
        if let Some(err) = ime_error {
            status["keyboard_state"]["guest_ime_error"] = err.into();
        }
        Ok(status)
    }

    pub async fn capture(&mut self, region: Option<Rect>, cfg: &Config) -> Result<Shot> {
        let started = Instant::now();
        let before = self.link.bytes.load(Ordering::Relaxed);
        if let Some(r) = region {
            let bounds = self.link.state.lock().desktop;
            if bounds.area() > 0 {
                ensure!(bounds.contains(r), "region outside desktop");
            }
        }
        let sampled = async {
            if self.strategy != "fresh" {
                let probing = self.strategy == "probe";
                let budget = if probing {
                    cfg.timeout.min(Duration::from_millis(500))
                } else {
                    cfg.timeout
                };
                match self.link.capture(region, budget).await {
                    Ok((frame, epoch)) => {
                        if cfg.mode == "auto" {
                            self.strategy = "refresh".into();
                            self.refresh_failures = 0;
                        }
                        return Ok((
                            frame,
                            self.link.bytes.load(Ordering::Relaxed) - before,
                            "framebuffer-update",
                            epoch,
                        ));
                    }
                    Err(e) if cfg.mode != "auto" || !self.link.state.lock().connected => {
                        return Err(e);
                    }
                    Err(_) => {
                        if probing {
                            self.strategy = "fresh".into();
                        } else {
                            self.refresh_failures = self.refresh_failures.saturating_add(1);
                        }
                    }
                }
            }
            let epoch = {
                let live = self.link.state.lock();
                ensure!(live.connected, "desktop is disconnected");
                live.resizes
            };
            let (frame, bytes) =
                Link::snapshot(&self.endpoint, &self.snapshot_auth, cfg, region).await?;
            if cfg.mode == "auto" && self.refresh_failures >= 3 {
                self.strategy = "fresh".into();
            }
            Ok((frame, bytes, "fresh-connection", epoch))
        }
        .await;
        let sampled = sampled.and_then(|sample| {
            let (frame, _, _, epoch) = &sample;
            let live = self.link.state.lock();
            ensure!(live.connected, "desktop disconnected during capture");
            ensure!(
                live.resizes == *epoch && live.desktop == frame.bounds(),
                "desktop geometry changed during capture; capture the screen again"
            );
            if let Some(requested) = region {
                ensure!(
                    frame.bounds().contains(requested),
                    "capture region outside resized desktop"
                );
            }
            let full_observed = self.observed_screen(&live).is_some()
                || live.frame.is_some()
                || region.is_none_or(|r| r == frame.bounds());
            Ok((sample, full_observed))
        });
        let ((frame, received_bytes, source, resize), full_observed) = match sampled {
            Ok(v) => v,
            Err(e) => {
                let live = self.link.state.lock();
                if !live.connected || live.resizes != self.observed_resize {
                    self.ready = false;
                    self.observed = None;
                    self.latest = None;
                    self.reference = None;
                }
                return Err(e);
            }
        };
        let full = frame.bounds();
        let bounds = region.unwrap_or(full);
        if self.observed.is_some_and(|r| r != full) || resize != self.observed_resize {
            self.reference = None;
        }
        self.observed_resize = resize;
        self.sequence += 1;
        let shot = Shot {
            frame,
            desktop: full,
            bounds,
            image_origin: (0, 0),
            id: format!("{}:{}", self.id, self.sequence),
            received_bytes,
            duration: started.elapsed(),
            source,
        };
        self.ready = full_observed;
        self.observed = Some(full);
        self.latest = Some(shot.clone());
        Ok(shot)
    }

    pub fn initial_shot(&self, region: Option<Rect>) -> Result<Option<Shot>> {
        if self.observed_visual().is_err() {
            return Ok(None);
        }
        let Some(shot) = &self.latest else {
            return Ok(None);
        };
        if let Some(r) = region {
            Ok(Some(shot.view(r)?))
        } else {
            Ok(Some(shot.clone()))
        }
    }

    pub fn set_external_reference(
        &mut self,
        path: &std::path::Path,
        region: Option<Rect>,
    ) -> Result<String> {
        let desktop = self.screen_bounds()?;
        let r = region.unwrap_or(desktop);
        ensure!(desktop.contains(r), "invalid reference bounds");
        let shot = Shot::external(path, desktop, r)?;
        let key = id();
        self.observed = Some(desktop);
        self.observed_resize = self.link.state.lock().resizes;
        self.ready = true;
        self.reference = Some((key.clone(), shot));
        Ok(key)
    }

    pub fn remember_shot(&mut self, shot: Shot) -> String {
        let key = id();
        self.reference = Some((key.clone(), shot));
        key
    }

    pub fn reference(&self, key: &str) -> Result<&Shot> {
        self.observed_visual()
            .context("visual reference belongs to an unavailable or resized desktop")?;
        self.reference
            .as_ref()
            .filter(|(id, _)| id == key)
            .map(|(_, s)| s)
            .context("visual reference is missing or belongs to a different capture")
    }

    fn cached(&self, frame_id: &str, region: Option<Rect>) -> Result<Shot> {
        self.observed_visual()
            .context("frame_id no longer belongs to an available desktop")?;
        let s = self
            .latest
            .as_ref()
            .filter(|s| s.id == frame_id)
            .context("frame_id is stale or unknown")?;
        if let Some(r) = region {
            s.view(r)
        } else {
            Ok(s.clone())
        }
    }

    pub async fn screenshot(
        &mut self,
        req: &ScreenshotParams,
        cfg: &Config,
        reuse_initial: bool,
    ) -> Result<Reply> {
        self.ensure_connected()?;
        let shot = if reuse_initial {
            match self.initial_shot(req.region)? {
                Some(s) => s,
                None => self.capture(req.region, cfg).await?,
            }
        } else {
            self.capture(req.region, cfg).await?
        };
        let format = req.image_format;
        let quality = req.quality;
        let shot_for_encode = shot.clone();
        let mut out =
            tokio::task::spawn_blocking(move || shot_for_encode.screenshot(format, quality))
                .await??;
        if req.remember {
            let key = self.remember_shot(shot);
            out.data["reference_id"] = key.into();
        }
        Ok(out)
    }

    pub async fn inspect(
        &mut self,
        req: &InspectParams,
        cfg: &Config,
        reuse_initial: bool,
    ) -> Result<Reply> {
        self.ensure_connected()?;
        let reference = req
            .reference_id
            .as_deref()
            .map(|key| self.reference(key).cloned())
            .transpose()?;
        let shot = if let Some(frame_id) = &req.frame_id {
            self.cached(frame_id, req.region)?
        } else if reuse_initial {
            match self.initial_shot(req.region)? {
                Some(s) => s,
                None => self.capture(req.region, cfg).await?,
            }
        } else {
            self.capture(req.region, cfg).await?
        };
        let ref_frame = reference.as_ref().map(|s| s.id.clone());
        let target_shot = shot.clone();
        let opts = InspectOptions {
            points: req.points.clone(),
            detail_region: req.detail_region,
            zoom: req.zoom,
            pixel_threshold: req.pixel_threshold,
        };
        let mut out =
            tokio::task::spawn_blocking(move || target_shot.inspect(&opts, reference.as_ref()))
                .await??;
        out.data["frame_id"] = json!(Some(&shot.id));
        out.data["capture_source"] = json!(Some(shot.source));
        out.data["frame_received_monotonic"] = json!(Some(monotonic(shot.frame.received)));
        out.data["frame_age_seconds"] = json!(Some(shot.frame.received.elapsed().as_secs_f64()));
        out.data["reference_frame_id"] = json!(ref_frame);
        out.data["cached_frame"] = req.frame_id.is_some().into();
        out.data["image_order"] = json!(out.images.iter().map(|i| &i.0).collect::<Vec<_>>());
        Ok(out)
    }

    pub async fn click_if_matches(
        &mut self,
        req: &ClickIfMatchesParams,
        cfg: &Config,
    ) -> Result<Reply> {
        self.ensure_connected()?;
        let started = Instant::now();
        let reference = self.reference(&req.reference_id)?.clone();
        let region = req.region.unwrap_or(reference.bounds);
        ensure!(
            reference.bounds.contains(region),
            "comparison region is outside the reference"
        );
        let (x, y) = Input::validate_point(region, req.x, req.y)
            .context("click point must lie inside the comparison region")?;
        ensure!(
            !self.input.button_held(req.button),
            "button is already held"
        );
        let mut sampled = self.capture(Some(region), cfg).await?;
        self.reference(&req.reference_id)?;
        let mut difference = sampled.difference(&reference, req.pixel_threshold)?;
        let mut matched = difference["changed_pixels"] == 0;
        let mut positioned = false;
        if matched && req.verify_after_move {
            ensure!(
                cfg.budget.saturating_sub(started.elapsed()) >= Duration::from_millis(230),
                "insufficient time to position the pointer and click; no input sent"
            );
            self.input.position_for_click(&self.link, x, y).await?;
            positioned = true;
            sampled = self.capture(Some(region), cfg).await.context(
                "could not verify the target after positioning the pointer; no button press sent",
            )?;
            self.reference(&req.reference_id)?;
            difference = sampled.difference(&reference, req.pixel_threshold)?;
            matched = difference["changed_pixels"] == 0;
            if matched {
                ensure!(
                    cfg.budget.saturating_sub(started.elapsed()) >= Duration::from_millis(80),
                    "insufficient time to complete a click; no button press sent"
                );
                self.input
                    .click_once(&self.link, x, y, req.button.bit())
                    .await?;
            }
        } else if matched {
            ensure!(
                cfg.budget.saturating_sub(started.elapsed()) >= Duration::from_millis(80),
                "insufficient time to complete a click; no button press sent"
            );
            self.input
                .click_immediate(&self.link, x, y, req.button.bit())
                .await?;
            positioned = true;
        }
        Ok(Reply::json(json!({
            "matched": matched,
            "pointer_positioned": positioned,
            "click_sent": matched,
            "x": x,
            "y": y,
            "button": req.button.as_str(),
            "region": region,
            "reference_id": req.reference_id,
            "frame_id": sampled.id,
            "difference": difference
        })))
    }

    pub async fn text(&mut self, req: &TextParams, cfg: &Config) -> Result<Value> {
        self.ensure_connected()?;
        let n = req.text.chars().count();
        ensure!(
            n <= 100_000 && !req.text.contains('\0'),
            "invalid literal text"
        );
        ensure!(
            !self.input.has_held_keys(),
            "release held keys before text input"
        );
        let focus = if let Some((x, y)) = req.focus {
            Some(Input::validate_point(self.screen_bounds()?, x, y)?)
        } else {
            None
        };
        let can_clip = self.link.state.lock().clipboard.enabled;
        let windows_guest = self
            .profile
            .as_ref()
            .is_some_and(|(_, p)| p.guest_os == "windows");
        let route = match req.method {
            TextMethod::GuestUnicode => Some("guest-unicode"),
            TextMethod::Guest => Some("guest"),
            TextMethod::Clipboard if can_clip => Some("clipboard"),
            TextMethod::Auto if can_clip => Some("clipboard"),
            TextMethod::Auto if windows_guest && focus.is_none() => Some("guest-unicode"),
            TextMethod::Auto if self.profile.is_some() => Some("guest"),
            _ => None,
        };
        if req.text.is_empty() {
            return Ok(json!({
                "submitted_characters": 0,
                "typed_characters": 0,
                "paste_sent": false,
                "transport": if req.method == TextMethod::Auto {
                    route.unwrap_or("unavailable")
                } else {
                    req.method.as_str()
                }
            }));
        }
        let route = route.context(
            "literal input requires UTF-8 clipboard negotiation or a bound guest profile (for Windows ASCII over pure VNC, use vnc_type_keys with entry_mode=win-alt)",
        )?;
        if route == "guest-unicode" {
            let (profile_name, profile) = self
                .profile
                .as_ref()
                .context("no guest profile is bound")?
                .clone();
            if let Some((x, y)) = focus {
                self.input.click_raw(&self.link, x, y, 1, 1).await?;
                tokio::time::sleep(Duration::from_millis(150)).await;
                self.ensure_connected()?;
            }
            let injected = self.guest.inject_unicode(&profile, &req.text).await?;
            let mut result = json!({
                "submitted_characters": n,
                "typed_characters": n,
                "transport": "guest-unicode",
                "paste_sent": false,
                "unicode_sent": true,
                "guest_profile": profile_name
            });
            result
                .as_object_mut()
                .unwrap()
                .extend(injected.as_object().unwrap().clone());
            return Ok(result);
        }
        let paste_str = req.paste_key.as_str();
        let keys = chord(paste_str)?;
        self.input.validate_chord(&keys)?;
        let mut result = json!({
            "submitted_characters": n,
            "typed_characters": n,
            "transport": route,
            "paste_sent": true,
            "paste_key": paste_str
        });
        let mut delivery = None;
        if route == "guest" {
            let (profile_name, profile) = self
                .profile
                .as_ref()
                .context("no guest profile is bound")?
                .clone();
            let prepared = self.guest.prepare(&profile, &req.text).await?;
            result
                .as_object_mut()
                .unwrap()
                .extend(prepared.as_object().unwrap().clone());
            result["guest_profile"] = profile_name.into();
        } else {
            let (encoding, deferred) = self.link.set_clipboard(&req.text).await?;
            delivery = deferred;
            result["encoding"] = encoding.into();
            result["clipboard_offered"] = true.into();
            result["clipboard_characters"] = n.into();
        }
        self.ensure_connected()?;
        if let Some((x, y)) = focus {
            self.input.click_raw(&self.link, x, y, 1, 1).await?;
            tokio::time::sleep(Duration::from_millis(150)).await;
            self.ensure_connected()?;
        }
        self.input
            .stroke(&self.link, &keys, Duration::from_millis(80))
            .await?;
        if route == "clipboard" {
            let sent = match delivery {
                Some(epoch) => {
                    self.link
                        .await_clipboard(epoch, cfg.timeout.min(Duration::from_millis(500)))
                        .await?
                }
                None => true,
            };
            result["clipboard_data_sent"] = sent.into();
        }
        Ok(result)
    }

    pub async fn type_keys(&mut self, req: &TypeKeysParams, cfg: &Config) -> Result<Value> {
        self.ensure_connected()?;
        let started = Instant::now();
        let ime = if let Some(target_ime) = req.ime_mode {
            ensure!(
                !self.input.has_held_keys(),
                "release held keys before typing text"
            );
            let (_, profile) = self
                .profile
                .as_ref()
                .filter(|(_, p)| p.guest_os == "windows")
                .cloned()
                .context("ime_mode control requires a bound Windows guest profile; use entry_mode=win-alt for pure-VNC Windows ASCII")?;
            let mode_str = target_ime.as_str();
            let report = self.guest.set_ime(&profile, mode_str).await?;
            if let Some(mode) = report["ime_mode"].as_str() {
                self.last_ime_mode = Some(mode.to_owned());
            }
            ensure!(
                report["applied"] == true,
                "foreground window did not switch IME mode to {mode_str}; use vnc_text or entry_mode=win-alt instead"
            );
            Some(report)
        } else {
            None
        };
        let remaining = cfg.budget.saturating_sub(started.elapsed());
        let mut out = self
            .input
            .type_keys(
                &self.link,
                &req.text,
                req.delay_ms,
                req.entry_mode,
                req.expect_caps_lock,
                remaining,
            )
            .await?;
        if let Some(report) = ime {
            out["ime"] = report;
        }
        Ok(out)
    }

    pub fn clipboard_get(&self) -> Result<Value> {
        self.ensure_connected()?;
        let s = self.link.state.lock();
        Ok(json!({
            "text": s.clipboard.received,
            "encoding": s.clipboard.encoding,
            "cached": true
        }))
    }

    pub async fn clipboard_set(&mut self, text: &str) -> Result<Value> {
        self.ensure_connected()?;
        let (encoding, pending) = self.link.set_clipboard(text).await?;
        let mut receipt = json!({
            "encoding": encoding,
            "clipboard_characters": text.chars().count()
        });
        if encoding == "utf-8" {
            receipt["clipboard_offered"] = true.into();
            receipt["clipboard_data_sent"] = pending.is_none().into();
        }
        Ok(receipt)
    }

    pub async fn move_to(&mut self, x: u32, y: u32) -> Result<Value> {
        let screen = self.screen_bounds()?;
        self.input.move_to(&self.link, screen, x, y).await
    }

    pub async fn click(
        &mut self,
        x: u32,
        y: u32,
        button: MouseButton,
        count: u32,
        cfg: &Config,
    ) -> Result<Value> {
        let screen = self.screen_bounds()?;
        self.input
            .click(&self.link, screen, x, y, button, count, cfg.budget)
            .await
    }

    pub async fn scroll(
        &mut self,
        x: u32,
        y: u32,
        direction: ScrollDirection,
        amount: u32,
        cfg: &Config,
    ) -> Result<Value> {
        let screen = self.screen_bounds()?;
        self.input
            .scroll(&self.link, screen, x, y, direction, amount, cfg.budget)
            .await
    }

    pub async fn mouse_button(
        &mut self,
        x: u32,
        y: u32,
        button: MouseButton,
        down: bool,
    ) -> Result<Value> {
        let screen = self.screen_bounds()?;
        self.input
            .mouse_button(&self.link, screen, x, y, button, down)
            .await
    }

    pub async fn drag(
        &mut self,
        x1: u32,
        y1: u32,
        x2: u32,
        y2: u32,
        button: MouseButton,
        cfg: &Config,
    ) -> Result<Value> {
        let screen = self.screen_bounds()?;
        self.input
            .drag(&self.link, screen, x1, y1, x2, y2, button, cfg.budget)
            .await
    }

    pub async fn keypress(&mut self, key: &str) -> Result<Value> {
        self.ensure_connected()?;
        self.input.keypress(&self.link, key).await
    }

    pub async fn key_down(&mut self, key: &str) -> Result<Value> {
        self.ensure_connected()?;
        self.input.key_down(&self.link, key).await
    }

    pub async fn key_up(&mut self, key: &str) -> Result<Value> {
        self.ensure_connected()?;
        self.input.key_up(&self.link, key).await
    }

    pub async fn cleanup_input(&mut self) {
        let _ = tokio::time::timeout(Duration::from_secs(1), self.input.cleanup(&self.link)).await;
    }

    pub async fn close(&mut self) {
        self.cleanup_input().await;
        self.link.close().await;
    }
}
