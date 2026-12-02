use crate::picture::Reply;
use anyhow::{Context, Result, ensure};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};
use tempfile::{Builder, NamedTempFile};

pub(super) fn format<'a>(
    explicit: Option<&'a str>,
    output: Option<&str>,
) -> Result<Option<&'a str>> {
    let inferred = output.and_then(|output| {
        let ext = Path::new(output).extension()?.to_str()?;
        if ext.eq_ignore_ascii_case("png") {
            Some("png")
        } else if ext.eq_ignore_ascii_case("jpeg") || ext.eq_ignore_ascii_case("jpg") {
            Some("jpeg")
        } else {
            None
        }
    });
    ensure!(
        !matches!((explicit, inferred), (Some(requested), Some(suffix)) if requested != suffix),
        "--format conflicts with the file extension of --output"
    );
    Ok(explicit.or(inferred))
}

struct Staged {
    temp: NamedTempFile,
    destination: PathBuf,
}
impl Staged {
    fn new(path: &Path, bytes: &[u8]) -> Result<Self> {
        let mut destination = path.to_path_buf();
        let metadata = match fs::symlink_metadata(path) {
            Ok(_) => {
                destination = fs::canonicalize(path)?;
                let file = fs::metadata(&destination)?;
                ensure!(file.is_file(), "output is not a regular file");
                let _ = fs::OpenOptions::new().write(true).open(&destination)?;
                Some(file)
            }
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let parent = destination.parent().context("missing output parent")?;
        fs::create_dir_all(parent)?;
        let mut builder = Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o666));
        }
        let mut temp = builder.prefix(".vnc-image-").tempfile_in(parent)?;
        temp.write_all(bytes)?;
        if let Some(file) = metadata {
            temp.as_file().set_permissions(file.permissions())?;
        }
        Ok(Self { temp, destination })
    }
    fn publish(self) -> Result<()> {
        self.temp
            .persist(&self.destination)
            .with_context(|| format!("could not publish {}", self.destination.display()))?;
        Ok(())
    }
}

fn stage(path: &Path, bytes: &[u8]) -> Result<Staged> {
    Staged::new(path, bytes).with_context(|| format!("could not save {}", path.display()))
}

fn checksum(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(windows)]
fn directory_writer(root: &Path) -> Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x04000000;
    Ok(fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(root.join(".vmware-vnc-inspect.lock"))?)
}
#[cfg(not(windows))]
fn directory_writer(root: &Path) -> Result<fs::File> {
    let dir = fs::File::open(root)?;
    dir.try_lock()?;
    Ok(dir)
}

struct Previous {
    path: PathBuf,
    backup: Option<tempfile::TempDir>,
}
impl Previous {
    fn capture(file: &Staged) -> Result<Self> {
        let path = &file.destination;
        let backup = if path.try_exists()? {
            let folder = Builder::new()
                .prefix(".vnc-previous-")
                .tempdir_in(path.parent().unwrap())?;
            let copy = folder.path().join("original");
            if fs::hard_link(path, &copy).is_err() {
                fs::copy(path, copy)?;
            }
            Some(folder)
        } else {
            None
        };
        Ok(Self {
            path: path.clone(),
            backup,
        })
    }
    fn restore(self) -> Result<()> {
        if let Some(backup) = self.backup {
            if let Err(e) = fs::rename(backup.path().join("original"), &self.path) {
                anyhow::bail!(
                    "could not restore {}: {e}; previous image at {}",
                    self.path.display(),
                    backup.keep().join("original").display()
                );
            }
        } else {
            fs::remove_file(&self.path)?;
        }
        Ok(())
    }
}

fn publish_flat(pending: Vec<Staged>) -> Result<()> {
    if pending.len() == 1 {
        return pending.into_iter().next().unwrap().publish();
    }
    let originals = pending
        .iter()
        .map(|file| {
            Previous::capture(file)
                .with_context(|| format!("could not preserve {}", file.destination.display()))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut published = Vec::new();
    for (file, original) in pending.into_iter().zip(originals) {
        if let Err(error) = file.publish() {
            let failures: Vec<_> = published
                .into_iter()
                .rev()
                .filter_map(|old: Previous| old.restore().err())
                .map(|e| e.to_string())
                .collect();
            if !failures.is_empty() {
                return Err(error.context(format!(
                    "could not restore all prior outputs: {}",
                    failures.join(", ")
                )));
            }
            return Err(error);
        }
        published.push(original);
    }
    Ok(())
}

pub(super) fn save_image(reply: &mut Reply, op: &str, output: Option<&str>) -> Result<()> {
    let (_, meta, bytes) = reply.images.first().context("no image returned")?;
    let filename = if op == "wait-for" {
        "wait-result"
    } else {
        "screenshot"
    };
    let extension = if meta["format"] == "jpeg" {
        "jpg"
    } else {
        "png"
    };
    let path = std::path::absolute(
        output
            .map(PathBuf::from)
            .unwrap_or_else(|| format!("{filename}.{extension}").into()),
    )?;
    let saved = path.to_str().context("output path is not valid Unicode")?;
    stage(&path, bytes)?.publish()?;
    reply.data["saved"] = saved.into();
    reply.data["saved_sha256"] = checksum(bytes).into();
    Ok(())
}

pub(super) fn save_inspection(reply: &mut Reply, root: &Path, unique: bool) -> Result<()> {
    let mut saved = json!({});
    let mut hashes = json!({});
    if !reply.images.is_empty() {
        let root = std::path::absolute(root)?;
        fs::create_dir_all(&root)
            .with_context(|| format!("could not create {}", root.display()))?;
        let _writer = if unique {
            None
        } else {
            Some(directory_writer(&root).with_context(|| format!(
                "could not lock {} for inspection output; use --unique for concurrent inspections",
                root.display()
            ))?)
        };
        let staging = if unique {
            Some(
                Builder::new()
                    .prefix(".vnc-staging-")
                    .tempdir_in(&root)
                    .with_context(|| {
                        format!("could not stage an inspection under {}", root.display())
                    })?,
            )
        } else {
            None
        };
        let published = if unique {
            root.join(format!("frame-{}", uuid::Uuid::new_v4()))
        } else {
            root
        };
        let mut pending = Vec::new();
        for (name, _, bytes) in &reply.images {
            let filename = format!("{name}.png");
            let final_path = published.join(&filename);
            if let Some(staging) = &staging {
                fs::write(staging.path().join(&filename), bytes)
                    .with_context(|| format!("could not stage {}", final_path.display()))?;
            } else {
                let next = stage(&final_path, bytes)?;
                ensure!(
                    !pending
                        .iter()
                        .any(|p: &Staged| p.destination == next.destination),
                    "multiple inspection files resolve to {}",
                    next.destination.display()
                );
                pending.push(next);
            }
            saved[name] = final_path
                .to_str()
                .context("output path is not valid Unicode")?
                .into();
            hashes[name] = checksum(bytes).into();
        }
        if let Some(staging) = staging {
            fs::rename(staging.path(), &published)
                .with_context(|| format!("could not publish {}", published.display()))?;
            let _ = staging.keep();
        } else {
            publish_flat(pending)?;
        }
    }
    reply.data["saved"] = saved;
    reply.data["saved_sha256"] = hashes;
    Ok(())
}
