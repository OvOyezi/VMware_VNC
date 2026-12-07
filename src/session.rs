use crate::{
    api::Fields,
    auth::VncAuth,
    config::{Config, Endpoint, Profile},
    frame::Rect,
    guest,
    input::{Input, button, chord},
    picture::{Reply, Shot, keyboard},
    rfb::{Link, monotonic},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
pub fn id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
pub fn offline(config: &Config) -> Value {
    json!({"connected":false,"connection_id":null,"screenshot_mode":config.mode,"host":null,"port":null,"transport":null,"name":null,"width":null,"height":null,"display_state":"disconnected","guest_profile":null,"keyboard_state":{"ime_mode":null,"leds":null},"capabilities":{"literal_text_transport":null,"utf8_clipboard":false,"guest_text":false,"preferred_encoding":config.encoding,"wire_encoding":null,"engine":"rust-rfb","refresh_strategy":if config.mode=="auto"{"probe"}else{&config.mode},"fence":false,"continuous_updates":false}})
}
pub struct Desktop {
    pub id: String,
    endpoint: Endpoint,
    snapshot_auth: VncAuth,
    profile: Option<(String, Profile)>,
    pub link: Link,
    input: Input,
    guest: guest::Preparation,
    observed: Option<Rect>,
    observed_resize: u64,
    ready: bool,
    strategy: String,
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
    ) -> Result<Self> {
        let started = Instant::now();
        let link = Link::open(&endpoint, &auth, config).await?;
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
                    bounds,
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
            guest: guest::Preparation::default(),
            observed,
            observed_resize,
            ready: observed.is_some(),
            strategy: if config.mode == "auto" {
                "probe".into()
            } else {
                config.mode.clone()
            },
            latest,
            reference: None,
            sequence,
        })
    }
    fn observed_screen(&self, live: &crate::rfb::Live) -> Option<Rect> {
        self.observed.filter(|&seen| {
            self.ready
                && live.connected
                && live.desktop == seen
                && live.resizes == self.observed_resize
        })
    }
    fn screen(&self) -> Result<Rect> {
        let live = self.link.state.lock();
        ensure!(live.connected, "desktop is disconnected");
        self.observed_screen(&live)
            .context("capture a complete desktop before sending input after a display change")
    }
    pub fn status(&self, config: &Config) -> Value {
        let live = self.link.state.lock();
        if !live.connected {
            drop(live);
            return offline(config);
        }
        let utf8 = live.clipboard.enabled;
        let guest = self.profile.is_some();
        let observed = self.observed_screen(&live);
        let dims = live
            .frame
            .as_ref()
            .map(|f| f.bounds())
            .filter(|_| live.desktop.area() > 0)
            .or(observed);
        let wire_encoding = live.frame.as_ref().map(|f| f.encoding);
        let (fence, continuous, leds) = (live.fence, live.continuous, live.leds.clone());
        drop(live);
        let mut status = json!({
            "connected": true, "connection_id": self.id, "screenshot_mode": config.mode,
            "host": self.endpoint.host, "port": self.endpoint.port, "transport": self.endpoint.kind,
            "name": self.link.name, "width": dims.map(|r| r.width), "height": dims.map(|r| r.height),
            "display_state": if observed.is_some() { "ready" } else { "unavailable" },
            "guest_profile": self.profile.as_ref().map(|(name, _)| name),
            "keyboard_state": {"ime_mode": null, "leds": null},
            "capabilities": {
                "literal_text_transport": if utf8 { Some("clipboard") } else if guest { Some("guest") } else { None },
                "utf8_clipboard": utf8, "guest_text": guest, "preferred_encoding": config.encoding,
                "wire_encoding": wire_encoding, "engine": "rust-rfb", "refresh_strategy": self.strategy,
                "fence": fence, "continuous_updates": continuous
            }
        });
        status["keyboard_state"]["leds"] = leds.unwrap_or(Value::Null);
        status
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
                let budget = if self.strategy == "probe" {
                    cfg.timeout.min(Duration::from_millis(500))
                } else {
                    cfg.timeout
                };
                match self.link.capture(region, budget).await {
                    Ok((frame, epoch)) => {
                        if cfg.mode == "auto" {
                            self.strategy = "refresh".into();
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
                    Err(_) => {}
                }
            }
            let epoch = {
                let live = self.link.state.lock();
                ensure!(live.connected, "desktop is disconnected");
                live.resizes
            };
            let (frame, bytes) =
                Link::snapshot(&self.endpoint, &self.snapshot_auth, cfg, region).await?;
            if cfg.mode == "auto" {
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
                self.ready = false;
                self.observed = None;
                self.latest = None;
                self.reference = None;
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
            bounds,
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
        if self.screen().is_err() {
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
    pub async fn inspect_initial(&mut self, a: &Value) -> Result<Option<Reply>> {
        if a["keyboard_fields"].is_array() || a.optional("frame_id").is_some() {
            return Ok(None);
        }
        let region = a.region("region")?;
        let Some(shot) = self.initial_shot(region)? else {
            return Ok(None);
        };
        let reference = a
            .optional("reference_id")
            .map(|key| self.reference(key).cloned())
            .transpose()?;
        let ref_frame = reference.as_ref().map(|s| s.id.clone());
        let target_shot = shot.clone();
        let args = a.clone();
        let mut out =
            tokio::task::spawn_blocking(move || target_shot.inspect(&args, reference.as_ref()))
                .await??;
        out.data["frame_id"] = json!(Some(&shot.id));
        out.data["capture_source"] = json!(Some(shot.source));
        out.data["frame_received_monotonic"] = json!(Some(monotonic(shot.frame.received)));
        out.data["frame_age_seconds"] = json!(Some(shot.frame.received.elapsed().as_secs_f64()));
        out.data["reference_frame_id"] = json!(ref_frame);
        out.data["cached_frame"] = false.into();
        out.data["image_order"] = json!(out.images.iter().map(|i| &i.0).collect::<Vec<_>>());
        Ok(Some(out))
    }
    pub fn reference(&self, key: &str) -> Result<&Shot> {
        self.screen()
            .context("visual reference belongs to an unavailable or resized desktop")?;
        self.reference
            .as_ref()
            .filter(|(id, _)| id == key)
            .map(|(_, s)| s)
            .context("visual reference is missing or belongs to a different capture")
    }
    fn cached(&self, frame_id: &str, region: Option<Rect>) -> Result<Shot> {
        self.screen()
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
    async fn inspect(&mut self, a: &Value, cfg: &Config) -> Result<Reply> {
        let region = a.region("region")?;
        let frame_id = a.optional("frame_id");
        let pinned = frame_id.map(|k| self.cached(k, region)).transpose()?;
        let mut shot = pinned;
        let mut ref_frame = None;
        let mut out = if a["keyboard_fields"].is_array() {
            let leds = self.link.state.lock().leds.clone();
            let (data, missing) = keyboard(a, leds)?;
            let mut out = Reply::json(data);
            if missing {
                if shot.is_none() && self.ready {
                    shot = Some(self.capture(region, cfg).await?);
                }
                if let Some(s) = &shot {
                    let s = s.clone();
                    out = tokio::task::spawn_blocking(move || -> Result<Reply> {
                        s.add_current(&mut out)?;
                        out.data["keyboard"]["visual_evidence"] = json!({"available":true,"frame_id":s.id,"instruction":"Inspect the visible indicators for unresolved fields."});
                        Ok(out)
                    })
                    .await??;
                }
            }
            out
        } else {
            let reference = a
                .optional("reference_id")
                .map(|key| self.reference(key).cloned())
                .transpose()?;
            if shot.is_none() {
                shot = Some(self.capture(region, cfg).await?);
            }
            ref_frame = reference.as_ref().map(|s| s.id.clone());
            let target_shot = shot.as_ref().unwrap().clone();
            let args = a.clone();
            tokio::task::spawn_blocking(move || target_shot.inspect(&args, reference.as_ref()))
                .await??
        };
        out.data["frame_id"] = json!(shot.as_ref().map(|s| &s.id));
        out.data["capture_source"] = json!(shot.as_ref().map(|s| s.source));
        out.data["frame_received_monotonic"] =
            json!(shot.as_ref().map(|s| monotonic(s.frame.received)));
        out.data["frame_age_seconds"] = json!(
            shot.as_ref()
                .map(|s| s.frame.received.elapsed().as_secs_f64())
        );
        out.data["reference_frame_id"] = json!(ref_frame);
        out.data["cached_frame"] = frame_id.is_some().into();
        out.data["image_order"] = json!(out.images.iter().map(|i| &i.0).collect::<Vec<_>>());
        Ok(out)
    }
    async fn click_if_matches(&mut self, a: &Value, cfg: &Config) -> Result<Reply> {
        let started = Instant::now();
        let key = a.string("reference_id")?;
        let reference = self.reference(key)?.clone();
        let region = a.region("region")?.unwrap_or(reference.bounds);
        ensure!(
            reference.bounds.contains(region),
            "comparison region is outside the reference"
        );
        let (x, y) = Input::validate_point(region, a.int("x")?, a.int("y")?)
            .context("click point must lie inside the comparison region")?;
        let bit = button(a.string("button")?)?;
        ensure!(
            self.input.idle(),
            "release held input before a conditional click"
        );
        let mut sampled = self.capture(Some(region), cfg).await?;
        self.reference(key)?;
        let mut difference = sampled.difference(&reference, 0)?;
        let positioned = difference["changed_pixels"] == 0;
        if positioned {
            ensure!(
                cfg.budget.saturating_sub(started.elapsed()) >= Duration::from_millis(230),
                "insufficient time to position the pointer and click; no input sent"
            );
            self.input.position_for_click(&self.link, x, y).await?;
            sampled = self.capture(Some(region), cfg).await.context(
                "could not verify the target after positioning the pointer; no button press sent",
            )?;
            self.reference(key)?;
            difference = sampled.difference(&reference, 0)?;
        }
        let matched = difference["changed_pixels"] == 0;
        if matched {
            ensure!(
                cfg.budget.saturating_sub(started.elapsed()) >= Duration::from_millis(80),
                "insufficient time to complete a click; no button press sent"
            );
            self.reference(key)?;
            self.input.click_once(&self.link, x, y, bit).await?;
        }
        Ok(Reply::json(json!({
            "matched":matched, "pointer_positioned":positioned, "click_sent":matched, "application_verified":false,
            "x":x, "y":y, "button":a.string("button")?, "region":region,
            "reference_id":key, "frame_id":sampled.id, "difference":difference
        })))
    }
    async fn literal(&mut self, a: &Value, cfg: &Config) -> Result<Value> {
        let text = a.string("text")?;
        let method = a.string("method")?;
        let paste = a.string("paste_key")?;
        let n = text.chars().count();
        ensure!(n <= 100_000 && !text.contains('\0'), "invalid literal text");
        ensure!(
            self.input.idle(),
            "release held keys and mouse buttons before text input"
        );
        let focus = match (&a["focus_x"], &a["focus_y"]) {
            (Value::Null, Value::Null) => None,
            (x, y) => Some(Input::validate_point(
                self.screen()?,
                x.as_i64().context("supply both focus coordinates")?,
                y.as_i64().context("supply both focus coordinates")?,
            )?),
        };
        let can_clip = self.link.state.lock().clipboard.enabled;
        let route = match method {
            "guest" => Some("guest"),
            "clipboard" if can_clip => Some("clipboard"),
            "auto" if can_clip => Some("clipboard"),
            "auto" if self.profile.is_some() => Some("guest"),
            _ => None,
        };
        if text.is_empty() {
            return Ok(
                json!({"submitted_characters":0,"typed_characters":0,"paste_sent":false,"transport":if method=="auto"{route.unwrap_or("unavailable")}else{method},"application_verified":false}),
            );
        }
        let route = route.context(
            "literal input requires UTF-8 clipboard negotiation or a bound guest profile",
        )?;
        self.screen()?;
        let keys = chord(paste)?;
        self.input.validate_chord(&keys)?;
        let mut result = json!({"submitted_characters":n,"typed_characters":n,"transport":route,"paste_sent":true,"application_verified":false,"paste_key":paste});
        let mut delivery = None;
        if route == "guest" {
            let profile = &self
                .profile
                .as_ref()
                .context("no guest profile is bound")?
                .1;
            ensure!(
                focus.is_some(),
                "guest paste requires observed focus_x and focus_y"
            );
            let prepared = self.guest.prepare(profile, text).await?;
            result
                .as_object_mut()
                .unwrap()
                .extend(prepared.as_object().unwrap().clone());
            result["guest_profile"] = self.profile.as_ref().unwrap().0.clone().into();
        } else {
            let (encoding, deferred) = self.link.set_clipboard(text).await?;
            delivery = deferred;
            result["encoding"] = encoding.into();
            result["clipboard_offered"] = true.into();
            result["clipboard_characters"] = n.into();
        }
        self.screen()?;
        if let Some((x, y)) = focus {
            self.input.click(&self.link, x, y, 1, 1).await?;
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        self.screen()?;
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
    pub async fn execute(&mut self, op: &str, a: &Value, cfg: &Config) -> Result<Reply> {
        if op != "status" {
            ensure!(self.link.state.lock().connected, "desktop is disconnected");
        }
        match op {
            "screenshot" => {
                let shot = self.capture(a.region("region")?, cfg).await?;
                let args = a.clone();
                let shot_for_encode = shot.clone();
                let mut out =
                    tokio::task::spawn_blocking(move || shot_for_encode.screenshot(&args))
                        .await??;
                if a["remember"] == true {
                    let key = id();
                    out.data["reference_id"] = key.clone().into();
                    self.reference = Some((key, shot));
                }
                Ok(out)
            }
            "inspect" => self.inspect(a, cfg).await,
            "click_if_matches" => self.click_if_matches(a, cfg).await,
            "status" => Ok(Reply::json(self.status(cfg))),
            "clipboard_get" => {
                let s = self.link.state.lock();
                Ok(Reply::json(
                    json!({"text":s.clipboard.received,"encoding":s.clipboard.encoding,"cached":true}),
                ))
            }
            "clipboard_set" => {
                let text = a.string("text")?;
                let (encoding, pending) = self.link.set_clipboard(text).await?;
                let mut receipt = json!({"encoding":encoding,"clipboard_characters":text.chars().count(),"application_verified":false});
                if encoding == "utf-8" {
                    receipt["clipboard_offered"] = true.into();
                    receipt["clipboard_data_sent"] = pending.is_none().into();
                }
                Ok(Reply::json(receipt))
            }
            "text" | "type" => Ok(Reply::json(self.literal(a, cfg).await?)),
            other => {
                let screen = if other == "wake" {
                    Rect::full(1, 1)
                } else {
                    self.screen()?
                };
                Ok(Reply::json(
                    self.input
                        .act(&self.link, other, a, screen, cfg.budget)
                        .await?,
                ))
            }
        }
    }
    pub async fn close(&mut self) -> Result<()> {
        let _ = tokio::time::timeout(Duration::from_secs(1), self.input.cleanup(&self.link)).await;
        self.link.close().await;
        self.guest.finish().await
    }
}
