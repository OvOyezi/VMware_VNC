use crate::{
    api::{self, Spec, ToolCall, WaitForArgs},
    auth::VncAuth,
    config::{self, Config},
    guest,
    picture::Reply,
    session::{
        self, ClickIfMatchesParams, Desktop, InspectParams, ScreenshotParams, TextParams,
        TypeKeysParams, WaitParams, WaitTracker,
    },
};
use anyhow::{Context, Result, bail, ensure};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex as AsyncMutex, OnceCell};
use tokio_util::sync::CancellationToken;

struct Snapshot {
    last: Instant,
    status: Value,
    status_at: Instant,
}

struct Slot {
    desktop: AsyncMutex<Option<Desktop>>,
    cache: Mutex<Snapshot>,
    pending: AtomicUsize,
    visual: AtomicBool,
    initialized: AtomicBool,
}

struct Permit<'a> {
    service: &'a Service,
    name: &'a str,
    slot: Arc<Slot>,
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.slot.cache.lock().last = Instant::now();
        if self.slot.pending.fetch_sub(1, Ordering::SeqCst) == 1
            && !self.slot.initialized.load(Ordering::Acquire)
        {
            let mut slots = self.service.slots.lock();
            if self.slot.pending.load(Ordering::SeqCst) == 0
                && !self.slot.initialized.load(Ordering::Acquire)
                && slots
                    .get(self.name)
                    .is_some_and(|s| Arc::ptr_eq(s, &self.slot))
            {
                slots.remove(self.name);
            }
        }
    }
}

struct Visual(Arc<Slot>);
impl Drop for Visual {
    fn drop(&mut self) {
        self.0.visual.store(false, Ordering::Release);
    }
}

pub fn diagnostics_report(
    cfg: &Config,
    profiles_count: Option<usize>,
    leases: usize,
    connected: usize,
) -> Value {
    let (source, vmrun) = guest::discovery();
    let workers = tokio::runtime::Handle::try_current()
        .map(|rt| rt.metrics().num_workers())
        .unwrap_or(0);
    json!({
        "schema_version": 2,
        "application": {"name": "vmware-vnc", "version": env!("CARGO_PKG_VERSION")},
        "host": {
            "system": std::env::consts::OS,
            "platform": std::env::consts::FAMILY,
            "architecture": std::env::consts::ARCH
        },
        "runtime_versions": {
            "mcp": {"available": true, "implementation": "rmcp"},
            "rfb": {"available": true, "implementation": "rust-rfb"}
        },
        "transport": {
            "engine": "rust-rfb",
            "io_threads": workers,
            "lease_count": leases,
            "connection_count": connected
        },
        "vmrun": {
            "source": source,
            "path": vmrun,
            "exists": vmrun.as_ref().is_some_and(|p| p.is_file())
        },
        "configured_profiles": profiles_count,
        "profiles_loaded": profiles_count.is_some(),
        "profiles_configured": cfg.profiles.is_some(),
        "max_sessions": cfg.sessions,
        "max_pending_per_session": cfg.pending
    })
}

type Profiles = BTreeMap<String, config::Profile>;

pub struct Service {
    pub cfg: Config,
    pub tools: BTreeMap<String, Spec>,
    slots: Mutex<BTreeMap<String, Arc<Slot>>>,
    profiles: OnceCell<Profiles>,
    stopping: CancellationToken,
}

impl Service {
    pub fn new(cfg: Config) -> Arc<Self> {
        crate::rfb::monotonic(Instant::now());
        let profiles = cfg.profiles.is_none().then(BTreeMap::new);
        Arc::new(Self {
            cfg,
            tools: api::tools(),
            slots: Mutex::new(BTreeMap::new()),
            profiles: OnceCell::new_with(profiles),
            stopping: CancellationToken::new(),
        })
    }

    async fn profiles(&self) -> Result<&Profiles> {
        self.profiles
            .get_or_try_init(|| async {
                let path = self.cfg.profiles.clone();
                tokio::task::spawn_blocking(move || config::profiles(path.as_deref())).await?
            })
            .await
    }

    pub fn start_reaper(service: &Arc<Self>) {
        if service.cfg.idle.is_zero() {
            return;
        }
        let weak = Arc::downgrade(service);
        let interval = service.cfg.idle.min(Duration::from_secs(5));
        tokio::spawn(async move {
            let mut delay = interval;
            loop {
                tokio::time::sleep(delay).await;
                let Some(service) = weak.upgrade() else { break };
                delay = interval;
                let expired = {
                    let mut registry = service.slots.lock();
                    let keys: Vec<_> = registry
                        .iter()
                        .filter(|(_, slot)| {
                            if slot.pending.load(Ordering::SeqCst) != 0 {
                                return false;
                            }
                            let left = service
                                .cfg
                                .idle
                                .saturating_sub(slot.cache.lock().last.elapsed());
                            if left.is_zero() {
                                return true;
                            }
                            delay = delay.min(left);
                            false
                        })
                        .map(|(k, _)| k.clone())
                        .collect();
                    keys.into_iter()
                        .filter_map(|k| registry.remove(&k))
                        .collect::<Vec<_>>()
                };
                for slot in expired {
                    Self::close_slot(&slot).await;
                }
            }
        });
    }

    async fn close_slot(slot: &Slot) {
        if let Some(mut s) = slot.desktop.lock().await.take() {
            s.close().await;
        }
    }

    pub(crate) fn stop_requests(&self) {
        self.stopping.cancel();
    }

    pub async fn shutdown(&self) {
        self.stop_requests();
        let slots = std::mem::take(&mut *self.slots.lock());
        futures_util::future::join_all(slots.values().map(|slot| Self::close_slot(slot))).await;
    }

    fn reserve<'a>(&'a self, name: &'a str, create: bool) -> Result<Permit<'a>> {
        let mut registry = self.slots.lock();
        if !registry.contains_key(name) {
            ensure!(create, "unknown session {name}");
            ensure!(
                registry.len() < self.cfg.sessions,
                "session capacity reached"
            );
            let now = Instant::now();
            registry.insert(
                name.into(),
                Arc::new(Slot {
                    desktop: AsyncMutex::new(None),
                    cache: Mutex::new(Snapshot {
                        last: now,
                        status_at: now,
                        status: session::offline(&self.cfg),
                    }),
                    pending: AtomicUsize::new(0),
                    visual: AtomicBool::new(false),
                    initialized: AtomicBool::new(false),
                }),
            );
        }
        let slot = registry[name].clone();
        let count = slot.pending.load(Ordering::SeqCst);
        ensure!(count < self.cfg.pending, "session operation queue is full");
        slot.pending.fetch_add(1, Ordering::SeqCst);
        Ok(Permit {
            service: self,
            name,
            slot,
        })
    }

    fn current(&self, name: &str, slot: &Arc<Slot>) -> bool {
        self.slots
            .lock()
            .get(name)
            .is_some_and(|s| Arc::ptr_eq(s, slot))
    }

    fn forget(&self, name: &str, slot: &Arc<Slot>) {
        let mut slots = self.slots.lock();
        if slots.get(name).is_some_and(|s| Arc::ptr_eq(s, slot)) {
            slots.remove(name);
        }
    }

    fn cache(&self, slot: &Slot, desktop: &Desktop) {
        let mut status = desktop.cached_status(&self.cfg);
        let mut cache = slot.cache.lock();
        std::mem::swap(&mut cache.status, &mut status);
        cache.status_at = Instant::now();
    }

    fn inventory(&self) -> Value {
        let sessions: Vec<_> = self
            .slots
            .lock()
            .iter()
            .map(|(name, slot)| (name.clone(), slot.clone()))
            .collect();
        let list: Vec<_> = sessions
            .into_iter()
            .map(|(name, slot)| {
                let (status, last, status_at) = {
                    let cache = slot.cache.lock();
                    (cache.status.clone(), cache.last, cache.status_at)
                };
                let n = slot.pending.load(Ordering::SeqCst);
                json!({
                    "session_id": name,
                    "outstanding_calls": n,
                    "visual_wait_active": slot.visual.load(Ordering::Acquire),
                    "idle_seconds": last.elapsed().as_secs_f64(),
                    "status_age_seconds": status_at.elapsed().as_secs_f64(),
                    "last_known_status": status
                })
            })
            .collect();
        json!({
            "session_count": list.len(),
            "sessions": list,
            "max_sessions": self.cfg.sessions,
            "max_pending_per_session": self.cfg.pending,
            "idle_timeout_seconds": self.cfg.idle.as_secs_f64()
        })
    }

    pub fn diagnostics(&self) -> Value {
        let count = self.profiles.get().map(Profiles::len);
        let slots = self.slots.lock();
        let connected = slots
            .values()
            .filter(|s| s.cache.lock().status["connected"] == true)
            .count();
        let leases = slots.len();
        drop(slots);
        diagnostics_report(&self.cfg, count, leases, connected)
    }

    pub async fn call(&self, name: &str, raw: Value, cancel: CancellationToken) -> Result<Reply> {
        let cancel = cancel.child_token();
        let request = self.dispatch(name, raw, cancel.clone());
        tokio::pin!(request);
        tokio::select! {
            biased;
            _ = self.stopping.cancelled() => {
                cancel.cancel();
                request.await
            }
            result = &mut request => result,
        }
    }

    async fn dispatch(&self, name: &str, raw: Value, cancel: CancellationToken) -> Result<Reply> {
        ensure!(
            !cancel.is_cancelled(),
            "operation cancelled before dispatch"
        );
        let call = api::parse_tool(name, raw)?;
        match call {
            ToolCall::Diagnostics => return Ok(Reply::json(self.diagnostics())),
            ToolCall::Profiles => {
                let profiles = self.profiles().await?;
                return Ok(Reply::json(json!({
                    "profiles": profiles.iter().map(|(n, p)| guest::public(n, p)).collect::<Vec<_>>()
                })));
            }
            ToolCall::Sessions => return Ok(Reply::json(self.inventory())),
            ToolCall::Connect(args) => {
                let all_profiles = if self.cfg.profiles.is_some() {
                    self.profiles().await?
                } else {
                    static EMPTY: Profiles = BTreeMap::new();
                    &EMPTY
                };
                let (endpoint, profile) = config::resolve_target(
                    &self.cfg,
                    all_profiles,
                    &args.host,
                    args.port,
                    &args.url,
                    &args.profile,
                )?;
                let auth = if args.password.is_empty() {
                    VncAuth::from_password(
                        &std::env::var(&self.cfg.password_env).unwrap_or_default(),
                    )
                } else {
                    VncAuth::from_password(&args.password)
                };
                let permit = self.reserve(&args.session_id, true)?;
                let slot = &permit.slot;
                let mut guard = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => bail!("queued operation cancelled"),
                    g = tokio::time::timeout(self.cfg.budget, slot.desktop.lock()) => {
                        g.context("session queue timed out before dispatch")?
                    }
                };
                ensure!(self.current(&args.session_id, slot), "session was replaced");
                if let Some(mut existing) = guard.take() {
                    existing.close().await;
                }
                let established = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => Err(anyhow::anyhow!("connection cancelled")),
                    res = Desktop::connect(&self.cfg, endpoint, auth, profile, true) => res,
                };
                match established {
                    Ok(d) => {
                        slot.initialized.store(true, Ordering::Release);
                        let mut value = d.cached_status(&self.cfg);
                        self.cache(slot, &d);
                        value["session_id"] = args.session_id.as_str().into();
                        *guard = Some(d);
                        return Ok(Reply::json(value));
                    }
                    Err(e) => {
                        self.forget(&args.session_id, slot);
                        return Err(e);
                    }
                }
            }
            ToolCall::Status(args) => {
                if !self.slots.lock().contains_key(&args.session_id) {
                    let mut data = session::offline(&self.cfg);
                    data["session_id"] = args.session_id.as_str().into();
                    return Ok(Reply::json(data));
                }
                let permit = self.reserve(&args.session_id, false)?;
                let slot = &permit.slot;
                let mut guard = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => bail!("queued operation cancelled"),
                    g = tokio::time::timeout(self.cfg.budget, slot.desktop.lock()) => {
                        g.context("session queue timed out before dispatch")?
                    }
                };
                ensure!(self.current(&args.session_id, slot), "session was replaced");
                let Some(d) = guard.as_mut() else {
                    let mut data = session::offline(&self.cfg);
                    data["session_id"] = args.session_id.as_str().into();
                    return Ok(Reply::json(data));
                };
                let outcome = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => bail!("status cancelled"),
                    res = tokio::time::timeout(
                        self.cfg.budget,
                        d.status(&self.cfg, args.keyboard_fields.as_deref()),
                    ) => res.context("status timed out")??,
                };
                self.cache(slot, d);
                let mut data = outcome;
                data["session_id"] = args.session_id.as_str().into();
                return Ok(Reply::json(data));
            }
            ToolCall::WaitFor(args) => {
                let permit = self.reserve(&args.session_id, false)?;
                return self.visual_wait(&permit.slot, &args, cancel).await;
            }
            other => {
                let (session_id, connection_id) = session_target(&other);
                let session_id = session_id.to_owned();
                let connection_id = connection_id.to_owned();
                let read_only = matches!(
                    other,
                    ToolCall::Screenshot(_) | ToolCall::Inspect(_) | ToolCall::ClipboardGet(_)
                );
                let permit = self.reserve(&session_id, false)?;
                let slot = &permit.slot;
                let mut guard = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => bail!("queued operation cancelled"),
                    g = tokio::time::timeout(self.cfg.budget, slot.desktop.lock()) => {
                        g.context("session queue timed out before dispatch")?
                    }
                };
                ensure!(self.current(&session_id, slot), "session was replaced");
                let d = guard.as_mut().context("session is disconnected")?;
                ensure!(d.id == connection_id, "stale connection_id");
                if matches!(other, ToolCall::Disconnect(_)) {
                    d.close().await;
                    guard.take();
                    self.forget(&session_id, slot);
                    let mut info = session::offline(&self.cfg);
                    info["session_id"] = session_id.as_str().into();
                    return Ok(Reply::json(info));
                }
                let action = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => None,
                    out = tokio::time::timeout(self.cfg.budget, execute_call(d, other, &self.cfg)) => out.ok(),
                };
                match action {
                    None => {
                        if !read_only {
                            d.cleanup_input().await;
                        }
                        if !d.link.state.lock().connected {
                            d.close().await;
                            guard.take();
                            self.forget(&session_id, slot);
                        } else {
                            self.cache(slot, d);
                        }
                        bail!("operation timed out or was cancelled");
                    }
                    Some(result) => {
                        self.cache(slot, d);
                        let mut reply = result?;
                        reply.data["session_id"] = session_id.as_str().into();
                        reply.data["connection_id"] = d.id.clone().into();
                        return Ok(reply);
                    }
                }
            }
        }
    }

    async fn visual_wait(
        &self,
        slot: &Arc<Slot>,
        args: &WaitForArgs,
        cancel: CancellationToken,
    ) -> Result<Reply> {
        ensure!(
            slot.visual
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok(),
            "a visual wait is already active"
        );
        let _visual = Visual(slot.clone());
        let mut tracker = WaitTracker::new(&WaitParams {
            condition: args.condition,
            reference_id: args.reference_id.clone(),
            region: args.region,
            timeout_secs: args.timeout,
            interval_secs: args.interval,
            stable_secs: args.stable_for,
            pixel_threshold: args.pixel_threshold,
            max_changed_ratio: args.max_changed_ratio,
            image_format: args.image_format,
            quality: args.quality,
        })?;
        let mut last_state: Option<crate::rfb::State> = None;

        while !tracker.expired() {
            let remaining = tracker.remaining(self.cfg.budget);
            let mut g = tokio::select! {
                biased;
                _ = cancel.cancelled() => bail!("visual wait cancelled"),
                g = tokio::time::timeout(remaining, slot.desktop.lock()) => match g {
                    Ok(g) => g,
                    Err(_) => break,
                },
            };
            let d = g.as_mut().context("session disconnected during wait")?;
            ensure!(
                self.current(&args.session_id, slot),
                "session changed during wait"
            );
            ensure!(d.id == args.connection_id, "stale connection_id");
            if let Some(k) = args.reference_id.as_deref() {
                tracker.anchor = Some(d.reference(k)?.clone());
            }
            let region = args
                .region
                .or_else(|| tracker.anchor.as_ref().map(|s| s.bounds));
            let remaining = tracker.remaining(self.cfg.budget);
            let sampled = tokio::select! {
                biased;
                _ = cancel.cancelled() => bail!("visual wait cancelled"),
                r = tokio::time::timeout(remaining, d.capture(region, &self.cfg)) => match r {
                    Ok(frame) => frame?,
                    Err(_) => break,
                },
            };
            last_state = Some(d.link.state.clone());
            self.cache(slot, d);
            drop(g);

            if tracker.record(sampled).await? {
                break;
            }
            let sleep_for = tracker.next_sleep();
            tokio::select! {
                biased;
                _ = cancel.cancelled() => bail!("visual wait cancelled"),
                _ = tokio::time::sleep(sleep_for) => {}
            }
        }

        let state = last_state.context("visual wait expired before the first sample")?;
        ensure!(
            self.current(&args.session_id, slot) && state.lock().connected,
            "desktop changed during visual wait"
        );
        let mut out = tracker.finish().await?;
        out.data["session_id"] = args.session_id.as_str().into();
        out.data["connection_id"] = args.connection_id.as_str().into();
        Ok(out)
    }
}

fn session_target(call: &ToolCall) -> (&str, &str) {
    match call {
        ToolCall::Disconnect(a) | ToolCall::ClipboardGet(a) => (&a.session_id, &a.connection_id),
        ToolCall::Screenshot(a) => (&a.session_id, &a.connection_id),
        ToolCall::Inspect(a) => (&a.session_id, &a.connection_id),
        ToolCall::Move(a) => (&a.session_id, &a.connection_id),
        ToolCall::Click(a) => (&a.session_id, &a.connection_id),
        ToolCall::ClickIfMatches(a) => (&a.session_id, &a.connection_id),
        ToolCall::Drag(a) => (&a.session_id, &a.connection_id),
        ToolCall::Scroll(a) => (&a.session_id, &a.connection_id),
        ToolCall::Keypress(a) | ToolCall::KeyDown(a) | ToolCall::KeyUp(a) => {
            (&a.session_id, &a.connection_id)
        }
        ToolCall::MouseDown(a) | ToolCall::MouseUp(a) => (&a.session_id, &a.connection_id),
        ToolCall::TypeKeys(a) => (&a.session_id, &a.connection_id),
        ToolCall::Text(a) => (&a.session_id, &a.connection_id),
        ToolCall::ClipboardSet(a) => (&a.session_id, &a.connection_id),
        ToolCall::Connect(_)
        | ToolCall::Sessions
        | ToolCall::Profiles
        | ToolCall::Diagnostics
        | ToolCall::Status(_)
        | ToolCall::WaitFor(_) => unreachable!(),
    }
}

async fn execute_call(d: &mut Desktop, call: ToolCall, cfg: &Config) -> Result<Reply> {
    match call {
        ToolCall::Screenshot(a) => {
            let params = ScreenshotParams {
                image_format: a.image_format,
                quality: a.quality,
                region: a.region,
                remember: a.remember,
            };
            d.screenshot(&params, cfg, false).await
        }
        ToolCall::Inspect(a) => {
            let params = InspectParams {
                region: a.region,
                reference_id: a.reference_id,
                points: a.points.unwrap_or_default(),
                detail_region: a.detail_region,
                zoom: a.zoom,
                pixel_threshold: a.pixel_threshold,
                frame_id: a.frame_id,
            };
            d.inspect(&params, cfg, false).await
        }
        ToolCall::ClickIfMatches(a) => {
            let params = ClickIfMatchesParams {
                x: a.x,
                y: a.y,
                button: a.button,
                reference_id: a.reference_id,
                region: a.region,
                pixel_threshold: a.pixel_threshold,
                verify_after_move: a.verify_after_move,
            };
            d.click_if_matches(&params, cfg).await
        }
        ToolCall::Move(a) => Ok(Reply::json(d.move_to(a.x, a.y).await?)),
        ToolCall::Click(a) => Ok(Reply::json(
            d.click(a.x, a.y, a.button, a.count, cfg).await?,
        )),
        ToolCall::Drag(a) => Ok(Reply::json(
            d.drag(a.x1, a.y1, a.x2, a.y2, a.button, cfg).await?,
        )),
        ToolCall::Scroll(a) => Ok(Reply::json(
            d.scroll(a.x, a.y, a.direction, a.amount, cfg).await?,
        )),
        ToolCall::Keypress(a) => Ok(Reply::json(d.keypress(&a.key).await?)),
        ToolCall::KeyDown(a) => Ok(Reply::json(d.key_down(&a.key).await?)),
        ToolCall::KeyUp(a) => Ok(Reply::json(d.key_up(&a.key).await?)),
        ToolCall::MouseDown(a) => Ok(Reply::json(d.mouse_button(a.x, a.y, a.button, true).await?)),
        ToolCall::MouseUp(a) => Ok(Reply::json(
            d.mouse_button(a.x, a.y, a.button, false).await?,
        )),
        ToolCall::TypeKeys(a) => {
            let params = TypeKeysParams {
                text: a.text,
                delay_ms: a.delay_ms,
                entry_mode: a.entry_mode,
                expect_caps_lock: a.expect_caps_lock,
                ime_mode: a.ime_mode,
            };
            Ok(Reply::json(d.type_keys(&params, cfg).await?))
        }
        ToolCall::Text(a) => {
            let params = TextParams {
                text: a.text,
                method: a.method,
                paste_key: a.paste_key,
                focus: a.focus_x.zip(a.focus_y),
            };
            Ok(Reply::json(d.text(&params, cfg).await?))
        }
        ToolCall::ClipboardGet(_) => Ok(Reply::json(d.clipboard_get()?)),
        ToolCall::ClipboardSet(a) => Ok(Reply::json(d.clipboard_set(&a.text).await?)),
        _ => unreachable!(),
    }
}
