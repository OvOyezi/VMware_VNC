use crate::config::Profile;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{process::Command, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

pub fn locate() -> Option<PathBuf> {
    discovery().1
}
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
fn win_credential(target: &str) -> Result<(String, Zeroizing<String>)> {
    use std::{ptr, slice};
    use windows_sys::Win32::Security::Credentials::{
        CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW,
    };
    use zeroize::Zeroize;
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
                let cred = &*self.0;
                if !cred.CredentialBlob.is_null() {
                    slice::from_raw_parts_mut(
                        cred.CredentialBlob,
                        cred.CredentialBlobSize as usize,
                    )
                    .zeroize();
                }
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
    let units = blob[..len]
        .chunks_exact(2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]));
    let mut pass = Zeroizing::new(String::with_capacity(units.len() * 3));
    for unit in char::decode_utf16(units) {
        let c = unit.map_err(|_| anyhow::anyhow!("invalid credential text"))?;
        ensure!(c != '\0', "invalid credential fields");
        pass.push(c);
    }
    ensure!(!username.is_empty(), "invalid credential fields");
    Ok((username, pass))
}
#[cfg(not(windows))]
fn win_credential(_: &str) -> Result<(String, Zeroizing<String>)> {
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
    password: Zeroizing<String>,
    vm_password: Option<Zeroizing<String>>,
}
impl Guest {
    fn new(p: &Profile) -> Result<Self> {
        let (account, password) = if let Some(key) = &p.windows_credential_target {
            win_credential(key)?
        } else {
            (
                env_value(p.username_env.as_deref())?,
                Zeroizing::new(env_value(p.password_env.as_deref())?),
            )
        };
        ensure!(!account.is_empty(), "guest user name is empty");
        let vm_password = p
            .vm_password_env
            .as_ref()
            .map(|v| env_value(Some(v)).map(Zeroizing::new))
            .transpose()?;
        Ok(Self {
            binary: p
                .vmrun
                .as_ref()
                .map(PathBuf::from)
                .or_else(locate)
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
trait Vmrun: Send + Sync + 'static {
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
        drop(cmd);
        let result = tokio::time::timeout(Duration::from_secs(25), child.wait_with_output())
            .await
            .context("guest operation timed out")??;
        let stdout = Zeroizing::new(result.stdout);
        let stderr = Zeroizing::new(result.stderr);
        if !result.status.success() {
            let mut detail = Zeroizing::new(
                String::from_utf8_lossy(if stderr.is_empty() { &stdout } else { &stderr })
                    .into_owned(),
            );
            for secret in std::iter::once(&self.password).chain(&self.vm_password) {
                if !secret.is_empty() {
                    detail = Zeroizing::new(detail.replace(secret.as_str(), "[redacted]"));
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
#[derive(Default)]
pub struct Preparation {
    worker: Option<JoinHandle<Result<Prepared>>>,
}

struct Prepared {
    operation: Result<Value>,
    cleanup: Result<()>,
}

enum GuestAction {
    Clipboard(String),
    Unicode(String),
    ImeQuery,
    ImeSet(String),
}

impl Preparation {
    pub async fn prepare(&mut self, profile: &Profile, text: &str) -> Result<Value> {
        self.start(
            Guest::new(profile)?,
            helper(&profile.guest_os)?,
            profile.clone(),
            GuestAction::Clipboard(text.to_owned()),
        )
        .await
    }

    pub async fn inject_unicode(&mut self, profile: &Profile, text: &str) -> Result<Value> {
        ensure!(
            profile.guest_os == "windows",
            "guest Unicode injection requires a Windows guest profile"
        );
        self.start(
            Guest::new(profile)?,
            helper(&profile.guest_os)?,
            profile.clone(),
            GuestAction::Unicode(text.to_owned()),
        )
        .await
    }

    pub async fn query_ime(&mut self, profile: &Profile) -> Result<Value> {
        ensure!(
            profile.guest_os == "windows",
            "guest IME inspection requires a Windows guest profile"
        );
        self.start(
            Guest::new(profile)?,
            helper(&profile.guest_os)?,
            profile.clone(),
            GuestAction::ImeQuery,
        )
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
        self.start(
            Guest::new(profile)?,
            helper(&profile.guest_os)?,
            profile.clone(),
            GuestAction::ImeSet(mode.to_owned()),
        )
        .await
    }

    async fn start(
        &mut self,
        guest: impl Vmrun,
        bin: PathBuf,
        profile: Profile,
        action: GuestAction,
    ) -> Result<Value> {
        ensure!(
            self.worker.is_none(),
            "guest preparation is already in progress"
        );
        let cancel = CancellationToken::new();
        let guard = cancel.clone().drop_guard();
        let task = self.worker.insert(tokio::spawn(async move {
            stage(guest, &bin, &profile, action, cancel).await
        }));
        let done = task.await;
        self.worker.take();
        drop(guard);
        let Prepared { operation, cleanup } = done.context("guest preparation stopped")??;
        match (operation, cleanup) {
            (Err(error), Err(cleanup)) => Err(error.context(format!("{cleanup:#}"))),
            (operation, Ok(())) => operation,
            (_, Err(cleanup)) => Err(cleanup),
        }
    }

    pub async fn finish(&mut self) -> Result<()> {
        if let Some(task) = &mut self.worker {
            let done = task.await;
            self.worker.take();
            if let Ok(prepared) = done.context("guest preparation stopped")? {
                prepared.cleanup?;
            }
        }
        Ok(())
    }
}
fn helper(os: &str) -> Result<PathBuf> {
    let bin = std::env::current_exe()?;
    let directory = bin.parent().context("missing executable directory")?;
    let name = if os == "windows" {
        "vmware-vnc-guest.exe"
    } else {
        "vmware-vnc-guest-linux-x86_64"
    };
    [directory.join("helpers").join(name), directory.join(name)]
        .into_iter()
        .find(|p| p.is_file())
        .context("guest helper is missing from this installation")
}
pub fn public(name: &str, p: &Profile) -> Value {
    json!({"profile":name,"host":p.host,"port":p.port,"guest_os":p.guest_os,"text_transport":"official_vmrun","credentials":if p.windows_credential_target.is_some(){"windows_credential_manager"}else{"environment_variables"}})
}
async fn stage(
    guest: impl Vmrun,
    bin: &Path,
    p: &Profile,
    action: GuestAction,
    cancel: CancellationToken,
) -> Result<Prepared> {
    use sha2::{Digest, Sha256};
    let private = tempfile::tempdir()?;
    let input = private.path().join("request.json");
    let result = private.path().join("reply.json");
    let token = uuid::Uuid::new_v4().simple().to_string();
    let (request, expected_hash) = match &action {
        GuestAction::Clipboard(text) => {
            ensure!(!text.contains('\0'), "literal text cannot contain NUL");
            let lf = text.replace("\r\n", "\n").replace('\r', "\n");
            let normalized = if p.guest_os == "windows" {
                lf.replace('\n', "\r\n")
            } else {
                lf
            };
            let hash = format!("{:x}", Sha256::digest(normalized.as_bytes()));
            let req = json!({
                "action": "clipboard",
                "text": normalized,
                "token": token,
                "clipboard_backend": p.clipboard_backend,
                "display": p.display,
                "xauthority": p.xauthority,
                "wayland_display": p.wayland_display
            });
            (req, Some(hash))
        }
        GuestAction::Unicode(text) => {
            ensure!(!text.contains('\0'), "literal text cannot contain NUL");
            let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
            let hash = format!("{:x}", Sha256::digest(normalized.as_bytes()));
            let req = json!({
                "action": "unicode",
                "text": normalized,
                "token": token
            });
            (req, Some(hash))
        }
        GuestAction::ImeQuery => (json!({"action": "ime_query", "token": token}), None),
        GuestAction::ImeSet(mode) => (
            json!({"action": "ime_set", "mode": mode, "token": token}),
            None,
        ),
    };
    std::fs::write(&input, serde_json::to_vec(&request)?)?;
    let windows = p.guest_os == "windows";
    let temp = if windows {
        p.guest_temp_dir.replace('/', "\\")
    } else {
        p.guest_temp_dir.clone()
    };
    let separator = if windows { '\\' } else { '/' };
    let parent = temp.trim_end_matches(['/', '\\']);
    let directory = format!("{parent}{separator}vnc-{token}");
    let binary = format!(
        "{directory}{separator}{}",
        if windows { "helper.exe" } else { "helper.bin" }
    );
    let remote_input = format!("{directory}{separator}request.json");
    let remote_result = format!("{directory}{separator}reply.json");
    let check = || -> Result<()> {
        ensure!(!cancel.is_cancelled(), "guest preparation cancelled");
        Ok(())
    };
    check()?;
    let created = if windows {
        guest.call("createDirectoryInGuest", &[&directory]).await
    } else {
        guest
            .call(
                "runProgramInGuest",
                &["/bin/mkdir", "-m", "700", "--", &directory],
            )
            .await
    };
    if let Err(error) = created {
        return Ok(Prepared {
            operation: Err(error),
            cleanup: Err(anyhow::anyhow!(
                "guest staging directory creation was unconfirmed ({directory}); no helper or text was uploaded"
            )),
        });
    }
    let operation = async {
        for (src, dest) in [(bin, binary.as_str()), (input.as_path(), &remote_input)] {
            check()?;
            guest
                .call("copyFileFromHostToGuest", &[path_string(src)?, dest])
                .await?;
        }
        if !windows {
            check()?;
            guest
                .call("runProgramInGuest", &["/bin/chmod", "700", &binary])
                .await?;
        }
        let mut args = Vec::new();
        if windows {
            args.push("-interactive");
        }
        args.extend([binary.as_str(), &remote_input, &remote_result]);
        check()?;
        guest.call("runProgramInGuest", &args).await?;
        check()?;
        guest
            .call(
                "copyFileFromGuestToHost",
                &[&remote_result, path_string(&result)?],
            )
            .await?;
        ensure!(
            std::fs::metadata(&result)?.len() < 1_048_576,
            "guest result exceeds size limit"
        );
        let report: Value = serde_json::from_slice(&std::fs::read(&result)?)?;
        ensure!(
            report["token"] == token && report["verified"] == true,
            "{}",
            report["error"]
                .as_str()
                .unwrap_or("guest helper did not verify the operation")
        );
        match (&action, expected_hash) {
            (GuestAction::Clipboard(_), Some(expected)) => {
                ensure!(
                    report["sha256"] == expected,
                    "guest readback digest differs from the request"
                );
                let mut receipt = json!({
                    "clipboard_verified": true,
                    "clipboard_sha256": expected,
                    "guest_os": p.guest_os,
                    "temporary_files_removed": true
                });
                if !windows {
                    receipt["clipboard_backend"] = report["backend"].clone();
                }
                Ok(receipt)
            }
            (GuestAction::Unicode(_), Some(expected)) => {
                ensure!(
                    report["blocked"] != true,
                    "SendInput was blocked by the guest desktop (possible UIPI elevation mismatch); use method=guest for clipboard paste"
                );
                ensure!(
                    report["sha256"] == expected,
                    "guest Unicode digest differs from the request"
                );
                Ok(json!({
                    "unicode_verified": true,
                    "unicode_sha256": expected,
                    "events_sent": report["events_sent"],
                    "guest_os": p.guest_os,
                    "temporary_files_removed": true
                }))
            }
            (GuestAction::ImeQuery | GuestAction::ImeSet(_), None) => {
                let mut receipt = report;
                if let Some(obj) = receipt.as_object_mut() {
                    obj.remove("token");
                    obj.remove("verified");
                    obj.insert("guest_os".into(), p.guest_os.clone().into());
                    obj.insert("temporary_files_removed".into(), true.into());
                }
                Ok(receipt)
            }
            _ => unreachable!(),
        }
    }
    .await;
    let mut cleanup = guest.call("deleteDirectoryInGuest", &[&directory]).await;
    if cleanup.is_err() {
        cleanup = guest.call("deleteDirectoryInGuest", &[&directory]).await;
    }
    let cleanup = cleanup.with_context(|| format!("guest staging cleanup incomplete: {directory}"));
    Ok(Prepared { operation, cleanup })
}
fn path_string(path: &Path) -> Result<&str> {
    path.to_str().context("local path requires Unicode")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::sync::Notify;

    struct Controlled {
        block: &'static str,
        entered: Notify,
        resume: Notify,
        fail_cleanup: bool,
        calls: Mutex<Vec<String>>,
    }
    impl Vmrun for Arc<Controlled> {
        async fn call(&self, op: &str, args: &[&str]) -> Result<()> {
            let step = match op {
                "copyFileFromHostToGuest" if args[1].ends_with("request.json") => "copy request",
                "copyFileFromHostToGuest" => "copy helper",
                other => other,
            };
            self.calls.lock().unwrap().push(step.into());
            if step == self.block {
                self.entered.notify_one();
                self.resume.notified().await;
            }
            if step == "runProgramInGuest" {
                anyhow::bail!("helper failed");
            }
            if step == "createDirectoryInGuest" && self.block == step {
                anyhow::bail!("creation was not acknowledged");
            }
            if step == "deleteDirectoryInGuest" && self.fail_cleanup {
                anyhow::bail!("delete failed");
            }
            Ok(())
        }
    }
    async fn exercise(block: &'static str, fail_cleanup: bool) -> (Vec<String>, Result<()>) {
        let guest = Arc::new(Controlled {
            block,
            fail_cleanup,
            entered: Notify::new(),
            resume: Notify::new(),
            calls: Mutex::new(Vec::new()),
        });
        let profile = toml::from_str(
            "host='127.0.0.1'\nport=5900\nvmx='fixture.vmx'\nguest_os='windows'\nguest_temp_dir='C:/fixture'",
        ).unwrap();
        let mut preparation = Preparation::default();
        let operation = preparation.start(
            guest.clone(),
            "helper".into(),
            profile,
            GuestAction::Clipboard("sample".into()),
        );
        let mut operation = Box::pin(operation);
        tokio::select! {
            _ = guest.entered.notified() => {}
            _ = &mut operation => panic!("worker did not stop at the requested stage"),
        }
        drop(operation);
        guest.resume.notify_one();
        let cleanup = preparation.finish().await;
        let calls = guest.calls.lock().unwrap().clone();
        (calls, cleanup)
    }

    #[tokio::test]
    async fn unconfirmed_directory_creation_never_copies_or_deletes() {
        let (calls, cleanup) = exercise("createDirectoryInGuest", false).await;
        assert_eq!(calls, ["createDirectoryInGuest"]);
        assert!(
            cleanup
                .unwrap_err()
                .to_string()
                .contains("no helper or text was uploaded")
        );
    }

    #[tokio::test]
    async fn cancel_during_copy_joins_the_copy_and_only_removes_the_staging_directory() {
        let (calls, cleanup) = exercise("copy request", false).await;
        cleanup.unwrap();
        assert_eq!(
            calls,
            [
                "createDirectoryInGuest",
                "copy helper",
                "copy request",
                "deleteDirectoryInGuest"
            ]
        );
    }

    #[tokio::test]
    async fn cancel_during_cleanup_joins_the_original_cleanup() {
        let (calls, cleanup) = exercise("deleteDirectoryInGuest", false).await;
        cleanup.unwrap();
        assert_eq!(calls.last().unwrap(), "deleteDirectoryInGuest");
        assert!(!calls.iter().any(|c| c == "copyFileFromGuestToHost"));
    }

    #[tokio::test]
    async fn cancelling_does_not_hide_a_persistent_cleanup_failure() {
        let (calls, cleanup) = exercise("copy request", true).await;
        assert!(
            cleanup
                .unwrap_err()
                .to_string()
                .contains("cleanup incomplete")
        );
        assert_eq!(
            calls
                .iter()
                .filter(|c| *c == "deleteDirectoryInGuest")
                .count(),
            2
        );
    }

    struct ReplyGuest {
        reply: Mutex<Option<Value>>,
        request: Mutex<Option<Value>>,
    }
    impl Vmrun for Arc<ReplyGuest> {
        async fn call(&self, op: &str, args: &[&str]) -> Result<()> {
            match op {
                "copyFileFromHostToGuest" if args[1].ends_with("request.json") => {
                    let req: Value = serde_json::from_slice(&std::fs::read(args[0])?)?;
                    *self.request.lock().unwrap() = Some(req);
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
    async fn unicode_uipi_block_surfaces_explicit_error_and_ime_reports_state() {
        let profile: Profile = toml::from_str(
            "host='127.0.0.1'\nport=5900\nvmx='fixture.vmx'\nguest_os='windows'\nguest_temp_dir='C:/fixture'\nusername_env='U'\npassword_env='P'",
        )
        .unwrap();
        let blocked_guest = Arc::new(ReplyGuest {
            reply: Mutex::new(Some(json!({
                "verified": true,
                "blocked": true,
                "events_sent": 0,
                "sha256": "unused"
            }))),
            request: Mutex::new(None),
        });
        let mut prep = Preparation::default();
        let err = prep
            .start(
                blocked_guest,
                "helper".into(),
                profile.clone(),
                GuestAction::Unicode("abc".into()),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("UIPI"));

        let ime_guest = Arc::new(ReplyGuest {
            reply: Mutex::new(Some(json!({
                "verified": true,
                "backend": "windows-ime",
                "ime_mode": "alphanumeric",
                "character_width": "half",
                "applied": true
            }))),
            request: Mutex::new(None),
        });
        let report = prep
            .start(
                ime_guest,
                "helper".into(),
                profile,
                GuestAction::ImeSet("alphanumeric".into()),
            )
            .await
            .unwrap();
        assert_eq!(report["ime_mode"], "alphanumeric");
        assert_eq!(report["applied"], true);
        assert_eq!(report["temporary_files_removed"], true);
    }
}
