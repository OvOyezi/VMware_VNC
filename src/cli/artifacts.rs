use crate::picture::Reply;
use anyhow::{Context, Result, ensure};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::Builder;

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

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    ensure!(
        !path.is_dir(),
        "output is not a regular file: {}",
        path.display()
    );
    let parent = path.parent().context("missing output parent")?;
    fs::create_dir_all(parent)?;
    let mut temp = Builder::new().prefix(".vnc-image-").tempfile_in(parent)?;
    temp.write_all(bytes)?;
    temp.persist(path)
        .with_context(|| format!("could not publish {}", path.display()))?;
    Ok(())
}

fn checksum(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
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
    write_atomic(&path, bytes)?;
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
        if unique {
            let staging = Builder::new()
                .prefix(".vnc-staging-")
                .tempdir_in(&root)
                .with_context(|| {
                    format!("could not stage an inspection under {}", root.display())
                })?;
            let published = root.join(format!("frame-{}", uuid::Uuid::new_v4()));
            for (name, _, bytes) in &reply.images {
                let filename = format!("{name}.png");
                let final_path = published.join(&filename);
                fs::write(staging.path().join(&filename), bytes)
                    .with_context(|| format!("could not stage {}", final_path.display()))?;
                saved[name] = final_path
                    .to_str()
                    .context("output path is not valid Unicode")?
                    .into();
                hashes[name] = checksum(bytes).into();
            }
            fs::rename(staging.path(), &published)
                .with_context(|| format!("could not publish {}", published.display()))?;
            let _ = staging.keep();
        } else {
            // Pre-check destinations before publishing any file so a bad directory target leaves
            // prior files untouched.
            for (name, _, _) in &reply.images {
                let target = root.join(format!("{name}.png"));
                ensure!(
                    !target.is_dir(),
                    "output is not a regular file: {}",
                    target.display()
                );
            }
            for (name, _, bytes) in &reply.images {
                let target = root.join(format!("{name}.png"));
                write_atomic(&target, bytes)?;
                saved[name] = target
                    .to_str()
                    .context("output path is not valid Unicode")?
                    .into();
                hashes[name] = checksum(bytes).into();
            }
        }
    }
    reply.data["saved"] = saved;
    reply.data["saved_sha256"] = hashes;
    Ok(())
}
