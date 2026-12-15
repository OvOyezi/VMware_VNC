use crate::config::Profile;
use anyhow::{Context, Result, ensure};
use parking_lot::Mutex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};
use tokio::process::Command;

pub fn discovery() -> (&'static str, Option<PathBuf>) {
    if let Some(p) = std::env::var_os("VNC_VMRUN_PATH") {
        return ("VNC_VMRUN_PATH", Some(p.into()));
    }
    let exe = if cfg!(windows) { "vmrun.exe" } else { "vmrun" };
    let dirs = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&dirs) {
        let p = dir.join(exe);
        if p.is_file() {
            return ("PATH", Some(p));
        }
    }
    for name in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(dir) = std::env::var_os(name) {
            let p = PathBuf::from(dir)
                .join("VMware")
                .join("VMware Workstation")
                .join(exe);
            if p.is_file() {
                return (name, Some(p));
            }
        }
    }
    ("unavailable", None)
}

#[cfg(windows)]
fn win_credential(target: &str) -> Result<(String, String)> {
    use std::{ptr, slice};
    use windows_sys::Win32::Security::Credentials::{
        CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW,
    };
    ensure!(!target.contains('\0'), "invalid credential target");
    let target: Vec<u16> = target.encode_utf16().chain([0]).collect();
    let mut raw: *mut CREDENTIALW = ptr::null_mut();
    ensure!(
        unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut raw) } != 0,
        "could not read the configured Windows credential"
    );
    struct Owner(*mut CREDENTIALW);
    impl Drop for Owner {
        fn drop(&mut self) {
            unsafe {
                CredFree(self.0.cast());
            }
        }
    }
    let _owner = Owner(raw);
    let value = unsafe { &*raw };
    ensure!(
        !value.UserName.is_null()
            && !value.CredentialBlob.is_null()
            && value.CredentialBlobSize % 2 == 0,
        "invalid Windows credential"
    );
    let mut n = 0;
    while n < 32768 && unsafe { *value.UserName.add(n) } != 0 {
        n += 1;
    }
    ensure!(n < 32768, "invalid credential user name");
    let username = String::from_utf16(unsafe { slice::from_raw_parts(value.UserName, n) })?;
    let blob =
        unsafe { slice::from_raw_parts(value.CredentialBlob, value.CredentialBlobSize as usize) };
    let len = blob
        .chunks_exact(2)
        .rposition(|s| s != [0, 0])
        .map_or(0, |i| (i + 1) * 2);
    let units: Vec<u16> = blob[..len]
        .chunks_exact(2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .collect();
    let pass = String::from_utf16(&units).context("invalid credential text")?;
    ensure!(
        !username.is_empty() && !pass.contains('\0'),
        "invalid credential fields"
    );
    Ok((username, pass))
}

#[cfg(not(windows))]
fn win_credential(_: &str) -> Result<(String, String)> {
    anyhow::bail!("Windows credentials require a Windows host")
}

fn env_value(name: Option<&str>) -> Result<String> {
    name.and_then(|k| std::env::var(k).ok())
        .context("a configured credential is unavailable")
}

struct Guest {
    binary: PathBuf,
    vmx: String,
    account: String,
    password: String,
    vm_password: Option<String>,
}

impl Guest {
    fn new(p: &Profile) -> Result<Self> {
        ensure!(
            Path::new(&p.vmx).is_file(),
            "profile VMX file not found: {}",
            p.vmx
        );
        let (account, password) = if let Some(key) = &p.windows_credential_target {
            win_credential(key)?
        } else {
            (
                env_value(p.username_env.as_deref())?,
                env_value(p.password_env.as_deref())?,
            )
        };
        ensure!(!account.is_empty(), "guest user name is empty");
        let vm_password = p
            .vm_password_env
            .as_ref()
            .map(|v| env_value(Some(v)))
            .transpose()?;
        Ok(Self {
            binary: p
                .vmrun
                .as_ref()
                .map(PathBuf::from)
                .or_else(|| discovery().1)
                .filter(|p| p.is_file())
                .context("official vmrun executable was not found")?,
            vmx: if cfg!(windows) {
                p.vmx.replace('/', "\\")
            } else {
                p.vmx.clone()
            },
            account,
            password,
            vm_password,
        })
    }
}

trait Vmrun: Send + Sync {
    fn call(&self, op: &str, args: &[&str]) -> impl Future<Output = Result<()>> + Send;
}

impl Vmrun for Guest {
    async fn call(&self, op: &str, args: &[&str]) -> Result<()> {
        use std::process::Stdio;
        let mut cmd = Command::new(&self.binary);
        cmd.kill_on_drop(true).args(["-T", "ws"]);
        if let Some(key) = &self.vm_password {
            cmd.args(["-vp", key]);
        }
        cmd.args(["-gu", &self.account, "-gp", &self.password, op, &self.vmx])
            .args(args);
        let child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let result = tokio::time::timeout(Duration::from_secs(25), child.wait_with_output())
            .await
            .context("guest operation timed out")??;
        if !result.status.success() {
            let raw = if result.stderr.is_empty() {
                &result.stdout
            } else {
                &result.stderr
            };
            let mut detail = String::from_utf8_lossy(raw).into_owned();
            for secret in std::iter::once(&self.password).chain(&self.vm_password) {
                if !secret.is_empty() {
                    detail = detail.replace(secret.as_str(), "[redacted]");
                }
            }
            anyhow::bail!(
                "vmrun {op} failed ({}): {}",
                result.status,
                detail.trim().chars().take(320).collect::<String>()
            );
        }
        Ok(())
    }
}

enum GuestAction<'a> {
    Clipboard(&'a str),
    Unicode(&'a str),
    ImeQuery,
    ImeSet(&'a str),
}

#[derive(Default)]
pub struct Helper {
    deployed: Option<(String, String)>,
}

impl Helper {
    pub async fn prepare(&mut self, profile: &Profile, text: &str) -> Result<Value> {
        let guest = Guest::new(profile)?;
        let (bin, tag) = helper_binary(&profile.guest_os)?;
        self.run(&guest, &bin, &tag, profile, GuestAction::Clipboard(text))
            .await
    }

    pub async fn inject_unicode(&mut self, profile: &Profile, text: &str) -> Result<Value> {
        ensure!(
            profile.guest_os == "windows",
            "guest Unicode injection requires a Windows guest profile"
        );
        let guest = Guest::new(profile)?;
        let (bin, tag) = helper_binary(&profile.guest_os)?;
        self.run(&guest, &bin, &tag, profile, GuestAction::Unicode(text))
            .await
    }

    pub async fn query_ime(&mut self, profile: &Profile) -> Result<Value> {
        ensure!(
            profile.guest_os == "windows",
            "guest IME inspection requires a Windows guest profile"
        );
        let guest = Guest::new(profile)?;
        let (bin, tag) = helper_binary(&profile.guest_os)?;
        self.run(&guest, &bin, &tag, profile, GuestAction::ImeQuery)
            .await
    }

    pub async fn set_ime(&mut self, profile: &Profile, mode: &str) -> Result<Value> {
        ensure!(
            profile.guest_os == "windows",
            "guest IME control requires a Windows guest profile"
        );
        ensure!(
            matches!(mode, "alphanumeric" | "native"),
            "unsupported IME mode"
        );
        let guest = Guest::new(profile)?;
        let (bin, tag) = helper_binary(&profile.guest_os)?;
        self.run(&guest, &bin, &tag, profile, GuestAction::ImeSet(mode))
            .await
    }

    async fn run(
        &mut self,
        guest: &impl Vmrun,
        bin: &Path,
        tag: &str,
        p: &Profile,
        action: GuestAction<'_>,
    ) -> Result<Value> {
        let windows = p.guest_os == "windows";
        let temp = if windows {
            p.guest_temp_dir.replace('/', "\\")
        } else {
            p.guest_temp_dir.clone()
        };
        let sep = if windows { '\\' } else { '/' };
        let parent = temp.trim_end_matches(['/', '\\']);
        let remote_bin = if windows {
            format!("{parent}{sep}vmware-vnc-helper-{tag}.exe")
        } else {
            format!("{parent}{sep}vmware-vnc-helper-{tag}")
        };

        let cache_key = (p.vmx.clone(), remote_bin.clone());
        if self.deployed.as_ref() != Some(&cache_key) {
            let exists = guest
                .call("fileExistsInGuest", &[&remote_bin])
                .await
                .is_ok();
            if !exists {
                guest
                    .call("copyFileFromHostToGuest", &[path_string(bin)?, &remote_bin])
                    .await?;
                if !windows {
                    guest
                        .call("runProgramInGuest", &["/bin/chmod", "700", &remote_bin])
                        .await?;
                }
            }
            self.deployed = Some(cache_key);
        }

        let private = tempfile::tempdir()?;
        let local_req = private.path().join("request.json");
        let local_rep = private.path().join("reply.json");
        let token = uuid::Uuid::new_v4().simple().to_string();
        let request = match action {
            GuestAction::Clipboard(text) => {
                ensure!(!text.contains('\0'), "literal text cannot contain NUL");
                let lf = text.replace("\r\n", "\n").replace('\r', "\n");
                let normalized = if windows {
                    lf.replace('\n', "\r\n")
                } else {
                    lf
                };
                json!({
                    "action": "clipboard",
                    "text": normalized,
                    "token": token,
                    "clipboard_backend": p.clipboard_backend,
                    "display": p.display,
                    "xauthority": p.xauthority,
                    "wayland_display": p.wayland_display
                })
            }
            GuestAction::Unicode(text) => {
                ensure!(!text.contains('\0'), "literal text cannot contain NUL");
                let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
                json!({
                    "action": "unicode",
                    "text": normalized,
                    "token": token
                })
            }
            GuestAction::ImeQuery => json!({"action": "ime_query", "token": token}),
            GuestAction::ImeSet(mode) => {
                json!({"action": "ime_set", "mode": mode, "token": token})
            }
        };
        std::fs::write(&local_req, serde_json::to_vec(&request)?)?;

        let remote_req = format!("{parent}{sep}vnc-req-{token}.json");
        let remote_rep = format!("{parent}{sep}vnc-rep-{token}.json");

        let mut request_removed = false;
        let outcome = async {
            guest
                .call(
                    "copyFileFromHostToGuest",
                    &[path_string(&local_req)?, &remote_req],
                )
                .await?;
            let mut args = Vec::with_capacity(4);
            if windows {
                args.push("-interactive");
            }
            args.extend([remote_bin.as_str(), &remote_req, &remote_rep]);
            if let Err(err) = guest.call("runProgramInGuest", &args).await {
                // Invalidate cached deployment in case the helper was removed in the guest.
                self.deployed = None;
                return Err(err);
            }
            guest
                .call(
                    "copyFileFromGuestToHost",
                    &[&remote_rep, path_string(&local_rep)?],
                )
                .await?;
            ensure!(
                std::fs::metadata(&local_rep)?.len() < 1_048_576,
                "guest result exceeds size limit"
            );
            let report: Value = serde_json::from_slice(&std::fs::read(&local_rep)?)?;
            request_removed = report["request_removed"] == true;
            ensure!(
                report["token"] == token && report["verified"] == true,
                "{}",
                report["error"]
                    .as_str()
                    .unwrap_or("guest helper did not verify the operation")
            );
            match action {
                GuestAction::Clipboard(_) => {
                    let mut receipt = json!({
                        "clipboard_verified": true,
                        "guest_os": p.guest_os
                    });
                    if !windows {
                        receipt["clipboard_backend"] = report["backend"].clone();
                    }
                    Ok(receipt)
                }
                GuestAction::Unicode(_) => {
                    ensure!(
                        report["blocked"] != true,
                        "SendInput was blocked by the guest desktop (possible UIPI elevation mismatch); use method=guest for clipboard paste"
                    );
                    Ok(json!({
                        "unicode_verified": true,
                        "events_sent": report["events_sent"],
                        "guest_os": p.guest_os
                    }))
                }
                GuestAction::ImeQuery | GuestAction::ImeSet(_) => {
                    let mut receipt = report;
                    if let Some(obj) = receipt.as_object_mut() {
                        obj.remove("token");
                        obj.remove("verified");
                        obj.remove("request_removed");
                        obj.insert("guest_os".into(), p.guest_os.clone().into());
                    }
                    Ok(receipt)
                }
            }
        }
        .await;

        if !request_removed {
            let _ = guest.call("deleteFileInGuest", &[&remote_req]).await;
        }
        let _ = guest.call("deleteFileInGuest", &[&remote_rep]).await;
        outcome
    }
}

fn helper_binary(os: &str) -> Result<(PathBuf, String)> {
    let bin = std::env::current_exe()?;
    let directory = bin.parent().context("missing executable directory")?;
    let name = if os == "windows" {
        "vmware-vnc-guest.exe"
    } else {
        "vmware-vnc-guest-linux-x86_64"
    };
    let path = [directory.join("helpers").join(name), directory.join(name)]
        .into_iter()
        .find(|p| p.is_file())
        .context("guest helper is missing from this installation")?;
    static TAGS: OnceLock<Mutex<BTreeMap<PathBuf, String>>> = OnceLock::new();
    let cache = TAGS.get_or_init(|| Mutex::new(BTreeMap::new()));
    if let Some(tag) = cache.lock().get(&path).cloned() {
        return Ok((path, tag));
    }
    let bytes = std::fs::read(&path)?;
    let full = format!("{:x}", Sha256::digest(&bytes));
    let tag = full[..12].to_owned();
    cache.lock().insert(path.clone(), tag.clone());
    Ok((path, tag))
}

pub fn public(name: &str, p: &Profile) -> Value {
    json!({
        "profile": name,
        "host": p.host,
        "port": p.port,
        "guest_os": p.guest_os,
        "text_transport": "official_vmrun",
        "credentials": if p.windows_credential_target.is_some() {
            "windows_credential_manager"
        } else {
            "environment_variables"
        }
    })
}

fn path_string(path: &Path) -> Result<&str> {
    path.to_str().context("local path requires Unicode")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex as StdMutex};

    struct ReplyGuest {
        helper_exists: StdMutex<bool>,
        reply: StdMutex<Option<Value>>,
        request: StdMutex<Option<Value>>,
        calls: StdMutex<Vec<String>>,
    }

    impl Vmrun for Arc<ReplyGuest> {
        async fn call(&self, op: &str, args: &[&str]) -> Result<()> {
            self.calls.lock().unwrap().push(op.to_owned());
            match op {
                "fileExistsInGuest" => {
                    if !*self.helper_exists.lock().unwrap() {
                        anyhow::bail!("missing");
                    }
                }
                "copyFileFromHostToGuest" if args[1].ends_with(".json") => {
                    let req: Value = serde_json::from_slice(&std::fs::read(args[0])?)?;
                    *self.request.lock().unwrap() = Some(req);
                }
                "copyFileFromHostToGuest" => {
                    *self.helper_exists.lock().unwrap() = true;
                }
                "copyFileFromGuestToHost" => {
                    let req = self.request.lock().unwrap().clone().unwrap();
                    let mut reply = self.reply.lock().unwrap().clone().unwrap();
                    reply["token"] = req["token"].clone();
                    std::fs::write(args[1], serde_json::to_vec(&reply)?)?;
                }
                _ => {}
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn helper_deploys_once_per_session_and_surfaces_uipi_and_ime_state() {
        let profile: Profile = toml::from_str(
            "host='127.0.0.1'\nport=5900\nvmx='fixture.vmx'\nguest_os='windows'\nguest_temp_dir='C:/fixture'\nusername_env='U'\npassword_env='P'",
        )
        .unwrap();
        let guest = Arc::new(ReplyGuest {
            helper_exists: StdMutex::new(false),
            reply: StdMutex::new(Some(json!({
                "verified": true,
                "blocked": true,
                "events_sent": 0
            }))),
            request: StdMutex::new(None),
            calls: StdMutex::new(Vec::new()),
        });
        let mut helper = Helper::default();
        let err = helper
            .run(
                &guest,
                Path::new("helper.exe"),
                "abc123",
                &profile,
                GuestAction::Unicode("abc"),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("UIPI"));

        *guest.reply.lock().unwrap() = Some(json!({
            "verified": true,
            "backend": "windows-ime",
            "ime_mode": "alphanumeric",
            "character_width": "half",
            "applied": true
        }));
        let report = helper
            .run(
                &guest,
                Path::new("helper.exe"),
                "abc123",
                &profile,
                GuestAction::ImeSet("alphanumeric"),
            )
            .await
            .unwrap();
        assert_eq!(report["ime_mode"], "alphanumeric");
        assert_eq!(report["applied"], true);

        let calls = guest.calls.lock().unwrap();
        // First call uploaded helper + request; second call only uploaded request (no fileExistsInGuest or helper copy).
        assert_eq!(
            calls
                .iter()
                .filter(|c| c.as_str() == "fileExistsInGuest")
                .count(),
            1
        );
        assert_eq!(
            calls
                .iter()
                .filter(|c| c.as_str() == "copyFileFromHostToGuest")
                .count(),
            3
        );
    }
}
