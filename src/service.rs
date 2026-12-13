use crate::{
    api::{self, Fields, Spec},
    auth::VncAuth,
    config::{self, Config, Endpoint},
    guest,
    picture::{Reply, Shot},
    session::{self, Desktop},
};
use anyhow::{Context, Result, bail, ensure};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{Mutex as AsyncMutex, OnceCell};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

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
    generation: AtomicU64,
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
            && self.slot.generation.load(Ordering::Acquire) == 0
        {
            let mut slots = self.service.slots.lock();
            if self.slot.pending.load(Ordering::SeqCst) == 0
                && self.slot.generation.load(Ordering::Acquire) == 0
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
type Profiles = BTreeMap<String, config::Profile>;
pub struct Service {
    pub cfg: Config,
    pub tools: BTreeMap<String, Spec>,
    slots: Mutex<BTreeMap<String, Arc<Slot>>>,
    profiles: OnceCell<Profiles>,
    stopping: CancellationToken,
    shutdown_failure: Mutex<Option<String>>,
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
            shutdown_failure: Mutex::default(),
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
                    if let Err(error) = Self::close_slot(&slot).await {
                        service.report_cleanup_failure(&error);
                    }
                }
            }
        });
    }
    async fn close_slot(slot: &Slot) -> Result<()> {
        if let Some(mut s) = slot.desktop.lock().await.take() {
            s.close().await?;
        }
        Ok(())
    }
    pub(crate) fn stop_requests(&self) {
        self.stopping.cancel();
    }
    fn report_cleanup_failure(&self, error: &anyhow::Error) {
        let detail = format!("Session cleanup failed: {error:#}");
        eprintln!("{detail}");
        if self.stopping.is_cancelled() {
            self.shutdown_failure.lock().get_or_insert(detail);
        }
    }
    pub async fn shutdown(&self) -> Result<()> {
        self.stop_requests();
        let slots = std::mem::take(&mut *self.slots.lock());
        for result in
            futures_util::future::join_all(slots.values().map(|slot| Self::close_slot(slot))).await
        {
            if let Err(error) = result {
                self.report_cleanup_failure(&error);
            }
        }
        if let Some(detail) = self.shutdown_failure.lock().take() {
            bail!("{detail}");
        }
        Ok(())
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
                    generation: AtomicU64::new(0),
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
        let mut status = desktop.status(&self.cfg);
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
        let list: Vec<_> = sessions.into_iter().map(|(name, slot)| {
            let (status, last, status_at) = {
                let cache = slot.cache.lock();
                (cache.status.clone(), cache.last, cache.status_at)
            };
            let n = slot.pending.load(Ordering::SeqCst);
            let mut entry = json!({
                "session_id": name, "outstanding_calls": n, "pending_work_operations": n,
                "visual_wait_active": slot.visual.load(Ordering::Acquire), "closing": false,
                "idle_seconds": last.elapsed().as_secs_f64(), "status_age_seconds": status_at.elapsed().as_secs_f64()
            });
            entry["last_known_status"] = status;
            entry
        }).collect();
        json!({"session_count":list.len(),"sessions":list,"max_sessions":self.cfg.sessions,"max_pending_per_session":self.cfg.pending,"idle_timeout_seconds":self.cfg.idle.as_secs_f64(),"status_note":"Status is cached. Use vnc_status to query a desktop."})
    }
    pub fn diagnostics(&self) -> Value {
        let (source, vmrun) = guest::discovery();
        let count = self.profiles.get().map(Profiles::len);
        let slots = self.slots.lock();
        let connected = slots
            .values()
            .filter(|s| s.cache.lock().status["connected"] == true)
            .count();
        let leases = slots.len();
        drop(slots);
        let workers = tokio::runtime::Handle::try_current()
            .map(|rt| rt.metrics().num_workers())
            .unwrap_or(0);
        json!({"schema_version":2,"application":{"name":"vmware-vnc","version":env!("CARGO_PKG_VERSION")},
            "host":{"system":std::env::consts::OS,"platform":std::env::consts::FAMILY,"architecture":std::env::consts::ARCH},
            "runtime_versions":{"mcp":{"available":true,"implementation":"rmcp"},"rfb":{"available":true,"implementation":"rust-rfb"}},
            "transport":{"engine":"rust-rfb","io_threads":workers,"lease_count":leases,"connection_count":connected},
            "vmrun":{"source":source,"path":vmrun,"exists":vmrun.as_ref().is_some_and(|p|p.is_file())},
            "configured_profiles":count,"profiles_loaded":count.is_some(),"profiles_configured":self.cfg.profiles.is_some(),
            "max_sessions":self.cfg.sessions,"max_pending_per_session":self.cfg.pending})
    }
    async fn target(&self, a: &Value) -> Result<(Endpoint, Option<(String, config::Profile)>)> {
        let host = a.string("host")?.trim();
        let port = u16::try_from(a.int("port")?)?;
        let url = a.string("url")?.trim();
        let name = a.string("profile")?;
        let profile = if name.is_empty() {
            None
        } else {
            ensure!(
                url.is_empty(),
                "URL cannot be combined with a guest profile"
            );
            let p = self
                .profiles()
                .await?
                .get(name)
                .cloned()
                .context("unknown guest profile")?;
            ensure!(
                (host.is_empty() || host.eq_ignore_ascii_case(&p.host))
                    && (port == 0 || port == p.port),
                "profile is bound to a different endpoint"
            );
            Some((name.to_owned(), p))
        };
        let endpoint = if let Some((_, p)) = &profile {
            Endpoint::parse(&p.host, p.port, "")?
        } else if !url.is_empty() {
            Endpoint::parse(host, port, url)?
        } else if !host.is_empty() || port != 0 {
            Endpoint::parse(
                if host.is_empty() {
                    &self.cfg.host
                } else {
                    host
                },
                if port == 0 { self.cfg.port } else { port },
                "",
            )?
        } else {
            Endpoint::parse(&self.cfg.host, self.cfg.port, &self.cfg.url)?
        };
        let profile = if profile.is_some() || endpoint.kind != "tcp" || self.cfg.profiles.is_none()
        {
            profile
        } else {
            let all = self.profiles().await?;
            let mut matched = all.iter().filter(|(_, p)| {
                p.host.eq_ignore_ascii_case(&endpoint.host) && p.port == endpoint.port
            });
            match (matched.next(), matched.next()) {
                (Some((k, p)), None) => Some((k.clone(), p.clone())),
                _ => None,
            }
        };
        Ok((endpoint, profile))
    }
    pub async fn call(
        &self,
        name: &str,
        mut raw: Value,
        cancel: CancellationToken,
    ) -> Result<Reply> {
        let auth = if let Some(Value::String(value)) = raw.get_mut("password") {
            VncAuth::from_password(Zeroizing::new(std::mem::take(value)))
        } else {
            VncAuth::Empty
        };
        self.call_with_auth(name, raw, cancel, auth).await
    }
    pub(crate) async fn call_with_auth(
        &self,
        name: &str,
        raw: Value,
        cancel: CancellationToken,
        auth: VncAuth,
    ) -> Result<Reply> {
        let cancel = cancel.child_token();
        let request = self.dispatch(name, raw, cancel.clone(), auth);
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
    async fn dispatch(
        &self,
        name: &str,
        raw: Value,
        cancel: CancellationToken,
        auth: VncAuth,
    ) -> Result<Reply> {
        ensure!(
            !cancel.is_cancelled(),
            "operation cancelled before dispatch"
        );
        let spec = self.tools.get(name).context("unknown tool")?;
        let a = spec.parse(raw)?;
        let op = name.strip_prefix("vnc_").unwrap();
        match op {
            "diagnostics" => return Ok(Reply::json(self.diagnostics())),
            "profiles" => {
                return Ok(Reply::json(
                    json!({"profiles":self.profiles().await?.iter().map(|(n,p)|guest::public(n,p)).collect::<Vec<_>>()}),
                ));
            }
            "sessions" => return Ok(Reply::json(self.inventory())),
            _ => {}
        }
        let name = a.string("session_id")?;
        ensure!(config::valid_name(name), "invalid session ID");
        let connection = a.optional("connection_id");
        if name != "default" && !matches!(op, "connect" | "status") {
            ensure!(
                connection.is_some(),
                "named sessions require a connection_id"
            );
        }
        if op == "status" && name == "default" && !self.slots.lock().contains_key(name) {
            let mut data = session::offline(&self.cfg);
            data["session_id"] = name.into();
            return Ok(Reply::json(data));
        }
        let target = if op == "connect" {
            let (endpoint, profile) = self.target(&a).await?;
            let auth = if auth.is_empty() {
                VncAuth::from_password(Zeroizing::new(
                    std::env::var(&self.cfg.password_env).unwrap_or_default(),
                ))
            } else {
                auth
            };
            Some((endpoint, auth, profile))
        } else {
            None
        };
        let permit = self.reserve(name, op == "connect")?;
        let slot = &permit.slot;
        if op == "wait_for" {
            return self.visual_wait(slot, name, &a, cancel).await;
        }
        let mut guard = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("queued operation cancelled"),
            g = tokio::time::timeout(self.cfg.budget, slot.desktop.lock()) => g.context("session queue timed out before dispatch")?,
        };
        ensure!(self.current(name, slot), "session was replaced");
        if let Some((endpoint, auth, profile)) = target {
            slot.generation.fetch_add(1, Ordering::AcqRel);
            if let Some(mut existing) = guard.take() {
                if let Err(error) = existing.close().await {
                    self.report_cleanup_failure(&error);
                    self.forget(name, slot);
                    return Err(error.context("cleanup failed before reconnect"));
                }
            }
            let established = tokio::select! {biased; _=cancel.cancelled()=>Err(anyhow::anyhow!("connection cancelled")),res=Desktop::connect(&self.cfg,endpoint,auth,profile)=>res};
            match established {
                Ok(d) => {
                    let mut value = d.status(&self.cfg);
                    self.cache(slot, &d);
                    value["session_id"] = name.into();
                    *guard = Some(d);
                    return Ok(Reply::json(value));
                }
                Err(e) => {
                    self.forget(name, slot);
                    return Err(e);
                }
            }
        }
        let d = guard.as_mut().context("session is disconnected")?;
        if let Some(id) = connection {
            ensure!(d.id == id, "stale connection_id");
        }
        if op == "disconnect" {
            slot.generation.fetch_add(1, Ordering::AcqRel);
            let cleanup = d.close().await;
            if let Err(error) = &cleanup {
                self.report_cleanup_failure(error);
            }
            guard.take();
            self.forget(name, slot);
            cleanup?;
            let mut info = session::offline(&self.cfg);
            info["session_id"] = name.into();
            return Ok(Reply::json(info));
        }
        if op == "wait" {
            let delay = config::seconds(a.number("seconds")?, 0., 60.)?;
            let id = d.id.clone();
            let generation = slot.generation.load(Ordering::Acquire);
            let state = d.link.state.clone();
            drop(guard);
            tokio::select! {biased; _=cancel.cancelled()=>bail!("wait cancelled"),_=tokio::time::sleep(delay)=>{}}
            ensure!(
                self.current(name, slot)
                    && slot.generation.load(Ordering::Acquire) == generation
                    && state.lock().connected,
                "desktop changed during wait"
            );
            return Ok(Reply::json(
                json!({"waited_seconds":delay.as_secs_f64(),"session_id":name,"connection_id":id}),
            ));
        }
        let limit = self.cfg.budget;
        let action = tokio::select! {biased; _=cancel.cancelled()=>None,out=tokio::time::timeout(limit,d.execute(op,&a,&self.cfg))=>out.ok()};
        match action {
            None => {
                slot.generation.fetch_add(1, Ordering::AcqRel);
                let cleanup = d.close().await;
                if let Err(error) = &cleanup {
                    self.report_cleanup_failure(error);
                }
                guard.take();
                self.forget(name, slot);
                cleanup.context("operation interrupted and cleanup failed; inspect the desktop before sending new input")?;
                bail!(
                    "operation timed out or was cancelled; inspect the desktop before sending new input"
                );
            }
            Some(result) => {
                self.cache(slot, d);
                let mut reply = result?;
                reply.data["session_id"] = name.into();
                if op != "status" {
                    reply.data["connection_id"] = d.id.clone().into();
                }
                Ok(reply)
            }
        }
    }
    pub async fn reference_file(
        &self,
        name: &str,
        path: &std::path::Path,
        region: Option<crate::frame::Rect>,
    ) -> Result<String> {
        let permit = self.reserve(name, false)?;
        let mut guard = permit.slot.desktop.lock().await;
        let d = guard.as_mut().context("desktop is disconnected")?;
        let b = d.link.state.lock().desktop;
        let r = region.unwrap_or(b);
        ensure!(b.contains(r), "invalid reference bounds");
        let key = session::id();
        d.reference = Some((key.clone(), Shot::external(path, b, r)?));
        Ok(key)
    }
    pub(crate) async fn remember_initial(
        &self,
        name: &str,
        region: Option<crate::frame::Rect>,
    ) -> Result<Option<String>> {
        let permit = self.reserve(name, false)?;
        let mut guard = permit.slot.desktop.lock().await;
        let d = guard.as_mut().context("desktop is disconnected")?;
        let Some(shot) = d.initial_shot(region)? else {
            return Ok(None);
        };
        let key = session::id();
        d.reference = Some((key.clone(), shot));
        Ok(Some(key))
    }
    pub(crate) async fn call_initial_read(&self, tool: &str, raw: Value) -> Result<Option<Reply>> {
        let spec = self.tools.get(tool).context("unknown tool")?;
        let a = spec.parse(raw)?;
        let name = a.string("session_id")?;
        let permit = self.reserve(name, false)?;
        let mut guard = permit.slot.desktop.lock().await;
        let d = guard.as_mut().context("desktop is disconnected")?;
        let op = tool.strip_prefix("vnc_").unwrap();
        let reply = match op {
            "screenshot" => {
                let Some(shot) = d.initial_shot(a.region("region")?)? else {
                    return Ok(None);
                };
                let args = a.clone();
                let shot_for_encode = shot.clone();
                let mut out =
                    tokio::task::spawn_blocking(move || shot_for_encode.screenshot(&args))
                        .await??;
                if a["remember"] == true {
                    let key = session::id();
                    out.data["reference_id"] = key.clone().into();
                    d.reference = Some((key, shot));
                }
                out
            }
            "inspect" => match d.inspect_initial(&a).await? {
                Some(out) => out,
                None => return Ok(None),
            },
            _ => return Ok(None),
        };
        let mut reply = reply;
        reply.data["session_id"] = name.into();
        reply.data["connection_id"] = d.id.clone().into();
        Ok(Some(reply))
    }
    async fn visual_wait(
        &self,
        slot: &Arc<Slot>,
        name: &str,
        a: &Value,
        cancel: CancellationToken,
    ) -> Result<Reply> {
        ensure!(
            slot.visual
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok(),
            "a visual wait is already active"
        );
        let _visual = Visual(slot.clone());
        let kind = a.string("condition")?;
        let duration = config::seconds(a.number("timeout")?, 0., 60.)?;
        let interval = config::seconds(a.number("interval")?, 0.1, 5.)?;
        let stable = config::seconds(a.number("stable_for")?, 0.1, 10.)?;
        let ratio = a.number("max_changed_ratio")?;
        let threshold = a.int("pixel_threshold")?;
        ensure!(
            (0.0..=1.).contains(&ratio) && (0..=255).contains(&threshold),
            "invalid visual comparison tolerance"
        );
        ensure!(
            kind != "stable" || stable <= duration,
            "stable interval exceeds the wait budget"
        );
        let key = a.optional("reference_id");
        ensure!(
            (kind == "stable") == key.is_none(),
            "changed/matches require a reference; stable has its own reference"
        );
        let start = Instant::now();
        let mut stable_start = start;
        let mut anchor = None;
        let mut connection = a.optional("connection_id").map(str::to_owned);
        let mut samples = 0;
        let mut comparisons = 0;
        let mut total_bytes = 0;
        let mut capture_seconds = 0.;
        let mut difference = Value::Null;
        let mut stable_elapsed = Duration::ZERO;
        let mut last = None;
        let mut matched = false;
        loop {
            if samples > 0 && start.elapsed() >= duration {
                break;
            }
            let remaining = if duration.is_zero() {
                self.cfg.budget
            } else {
                duration.saturating_sub(start.elapsed())
            };
            let mut g = tokio::select! {biased; _=cancel.cancelled()=>bail!("visual wait cancelled"),g=tokio::time::timeout(remaining,slot.desktop.lock())=>match g{Ok(g)=>g,Err(_)=>break}};
            let d = g.as_mut().context("session disconnected during wait")?;
            ensure!(self.current(name, slot), "session changed during wait");
            if let Some(id) = &connection {
                ensure!(*id == d.id, "stale connection_id");
            } else {
                connection = Some(d.id.clone());
            }
            if let Some(k) = key {
                anchor = Some(d.reference(k)?.clone());
            }
            let region = a
                .region("region")?
                .or_else(|| anchor.as_ref().map(|s: &Shot| s.bounds));
            let remaining = if duration.is_zero() {
                self.cfg.budget
            } else {
                duration.saturating_sub(start.elapsed())
            };
            let sampled = tokio::select! {biased; _=cancel.cancelled()=>bail!("visual wait cancelled"),r=tokio::time::timeout(remaining,d.capture(region,&self.cfg))=>match r{Ok(frame)=>frame?,Err(_)=>break}};
            let generation = slot.generation.load(Ordering::Acquire);
            let state = d.link.state.clone();
            self.cache(slot, d);
            drop(g);
            samples += 1;
            total_bytes += sampled.received_bytes;
            capture_seconds += sampled.duration.as_secs_f64();
            if let Some(origin) = &anchor {
                let s_clone = sampled.clone();
                let o_clone = origin.clone();
                difference =
                    tokio::task::spawn_blocking(move || s_clone.difference(&o_clone, threshold))
                        .await??;
                comparisons += 1;
                let within = difference["changed_ratio"].as_f64().unwrap() <= ratio;
                matched = match kind {
                    "matches" => within,
                    "changed" => !within,
                    _ => {
                        if !within {
                            anchor = Some(sampled.clone());
                            stable_start = Instant::now();
                        }
                        stable_elapsed = stable_start.elapsed();
                        within && stable_elapsed >= stable
                    }
                };
            } else {
                anchor = Some(sampled.clone());
                stable_start = Instant::now();
            }
            last = Some((sampled, generation, state));
            if matched || start.elapsed() >= duration {
                break;
            }
            tokio::select! {biased; _=cancel.cancelled()=>bail!("visual wait cancelled"),_=tokio::time::sleep(interval.min(duration.saturating_sub(start.elapsed())))=>{}}
        }
        let (last, generation, state) =
            last.context("visual wait expired before the first sample")?;
        ensure!(
            self.current(name, slot)
                && slot.generation.load(Ordering::Acquire) == generation
                && state.lock().connected,
            "desktop changed during visual wait"
        );
        let last_received = last.frame.received;
        let args = a.clone();
        let mut out = tokio::task::spawn_blocking(move || last.screenshot(&args)).await??;
        let extras = json!({"condition":kind,"matched":matched,"timed_out":!matched,"samples":samples,"comparisons":comparisons,"elapsed_seconds":start.elapsed().as_secs_f64(),"timeout_seconds":duration.as_secs_f64(),"stable_for_seconds":stable.as_secs_f64(),"observed_stable_seconds":stable_elapsed.as_secs_f64(),"pixel_threshold":threshold,"max_changed_ratio":ratio,"difference":difference,"application_verified":false,"reference_id":key,"sampled_transport_bytes":total_bytes,"sampled_capture_seconds":capture_seconds,"last_sample_age_seconds":last_received.elapsed().as_secs_f64(),"session_id":name,"connection_id":connection});
        out.data
            .as_object_mut()
            .unwrap()
            .extend(extras.as_object().unwrap().clone());
        if kind != "stable" {
            out.data["stable_for_seconds"] = Value::Null;
            out.data["observed_stable_seconds"] = Value::Null;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shutdown_reports_a_cleanup_failure_even_after_the_session_was_removed() {
        let service = Service::new(Config::read().unwrap());
        let permit = service.reserve("closing", true).unwrap();
        service.stop_requests();
        service.report_cleanup_failure(&anyhow::anyhow!(
            "guest staging cleanup incomplete: test-dir"
        ));
        service.forget("closing", &permit.slot);
        drop(permit);
        let error = service.shutdown().await.unwrap_err();
        assert!(error.to_string().contains("test-dir"));
    }
}
