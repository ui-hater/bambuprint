//! A Bambu Studio install managed by bambuprint, used only for slicing.

use crate::config::{Paths, Settings};
use crate::presets::{self, Presets};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

const RELEASES: &str = "https://api.github.com/repos/bambulab/BambuStudio/releases/latest";

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    browser_download_url: String,
}

/// Picks the AppImage built on the newest Ubuntu (newer glibc suits current distros).
fn pick_asset(assets: &[Asset]) -> Option<&Asset> {
    let images: Vec<&Asset> = assets
        .iter()
        .filter(|a| a.name.ends_with(".AppImage"))
        .collect();
    let rank = |a: &Asset| {
        let n = a.name.to_lowercase();
        if n.contains("24.04") || n.contains("ubu24") {
            3
        } else if n.contains("22.04") || n.contains("ubu22") {
            2
        } else if n.contains("fedora") {
            0
        } else {
            1
        }
    };
    images.into_iter().max_by_key(|a| rank(a))
}

/// Downloads the latest Bambu Studio AppImage, unpacks it, prepares presets and
/// remembers it as the slicer.
pub fn install(paths: &Paths, settings: &mut Settings) -> Result<()> {
    let client = reqwest::blocking::Client::builder()
        .user_agent("bambuprint")
        .timeout(std::time::Duration::from_secs(1800))
        .build()?;
    let release: Release = client
        .get(RELEASES)
        .header("Accept", "application/vnd.github+json")
        .send()
        .context("cannot reach GitHub")?
        .error_for_status()
        .context("GitHub refused the release lookup")?
        .json()?;
    let asset = pick_asset(&release.assets)
        .with_context(|| format!("release {} has no Linux AppImage", release.tag_name))?;

    let dest = paths.studio_dir();
    if fs::read_to_string(dest.join("bambuprint-version"))
        .is_ok_and(|v| v.trim() == release.tag_name)
        && dest.join("AppRun").exists()
    {
        crate::outln!(
            "Bambu Studio {} is already installed in {}",
            release.tag_name,
            dest.display()
        );
    } else {
        let parent = dest.parent().context("bad install path")?.to_path_buf();
        fs::create_dir_all(&parent)?;
        let image = parent.join("BambuStudio.AppImage.part");
        eprintln!(
            "Downloading {} ({} MB) ...",
            asset.name,
            asset.size / 1_048_576
        );
        download(&client, &asset.browser_download_url, &image, asset.size)?;
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&image, fs::Permissions::from_mode(0o755))?;
        }

        // Unpack once, so each slice doesn't pay the AppImage mount/extract cost (and needs no FUSE).
        eprintln!("Unpacking ...");
        let staging = parent.join("studio-unpack");
        let _ = fs::remove_dir_all(&staging);
        fs::create_dir_all(&staging)?;
        let out = Command::new(&image)
            .arg("--appimage-extract")
            .current_dir(&staging)
            .output()
            .context("cannot run the AppImage to unpack it")?;
        let root = staging.join("squashfs-root");
        if !out.status.success() || !root.join("AppRun").exists() {
            let _ = fs::remove_dir_all(&staging);
            bail!(
                "unpacking the AppImage failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let _ = fs::remove_dir_all(&dest);
        fs::rename(&root, &dest)?;
        let _ = fs::remove_dir_all(&staging);
        let _ = fs::remove_file(&image);
        fs::write(
            dest.join("bambuprint-version"),
            format!("{}\n", release.tag_name),
        )?;
        crate::outln!(
            "Installed Bambu Studio {} to {}",
            release.tag_name,
            dest.display()
        );
    }

    settings.slicer = Some(dest.join("AppRun").to_string_lossy().into_owned());
    settings.save(paths)?;
    ensure_presets(paths, settings)?;
    Ok(())
}

fn download(client: &reqwest::blocking::Client, url: &str, to: &Path, expected: u64) -> Result<()> {
    let mut resp = client
        .get(url)
        .send()
        .context("download failed")?
        .error_for_status()?;
    let total = resp.content_length().unwrap_or(expected).max(1);
    let mut file =
        fs::File::create(to).with_context(|| format!("cannot write {}", to.display()))?;
    let mut buf = vec![0u8; 1 << 16];
    let mut done = 0u64;
    let mut shown = 0;
    loop {
        let n = resp.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        done += n as u64;
        let pct = (done * 100 / total) as u32;
        if pct >= shown + 10 {
            shown = pct - pct % 10;
            eprint!("\r  {shown}%");
            std::io::stderr().flush()?;
        }
    }
    eprintln!("\r  100%");
    if expected > 0 && done != expected {
        bail!("download was incomplete ({done} of {expected} bytes)");
    }
    Ok(())
}

/// The `resources` folder that belongs to a Bambu Studio executable path.
pub fn resources_dir(slicer: &str) -> Option<PathBuf> {
    let exe = fs::canonicalize(slicer).ok()?;
    let dir = exe.parent()?;
    [
        dir.join("resources"),
        dir.join("../resources"),
        dir.join("../share/BambuStudio"),
        dir.join("../share/bambu-studio"),
    ]
    .into_iter()
    .find(|p| p.join("profiles").join("BBL.json").exists())
}

/// Returns flattened presets for the configured slicer, generating them when missing or stale.
///
/// For bambuprint's own install they go inside Studio's resources folder, where its CLI
/// also looks them up (for the printer model id and when re-slicing projects).
/// For other installs they go in bambuprint's data folder.
pub fn ensure_presets(paths: &Paths, settings: &Settings) -> Result<Presets> {
    let slicer = settings
        .slicer
        .as_deref()
        .context("no slicer configured; run `bambuprint setup`")?;
    let resources = resources_dir(slicer)
        .with_context(|| format!("cannot find Bambu Studio's resources next to {slicer}"))?;
    let bundle_version = bundle_version(&resources);
    let managed = fs::canonicalize(&resources).ok()
        == fs::canonicalize(paths.studio_dir().join("resources")).ok();
    let out = if managed {
        resources.join("profiles").join("BBL")
    } else {
        paths.presets_dir()
    };
    if presets::up_to_date(&out, &bundle_version) {
        return Presets::load(&out);
    }
    eprintln!("Preparing printer presets for the slicer ...");
    presets::generate(&resources, &out)
}

fn bundle_version(resources: &Path) -> String {
    fs::read_to_string(resources.join("profiles").join("BBL.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("version").and_then(|v| v.as_str()).map(str::to_owned))
        .unwrap_or_default()
}

pub fn installed_version(paths: &Paths) -> Option<String> {
    fs::read_to_string(paths.studio_dir().join("bambuprint-version"))
        .ok()
        .map(|s| s.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(name: &str) -> Asset {
        Asset {
            name: name.into(),
            size: 1,
            browser_download_url: String::new(),
        }
    }

    #[test]
    fn prefers_newest_ubuntu_appimage() {
        let assets = vec![
            a("Bambu_Studio_linux_fedora-v1.AppImage"),
            a("BambuStudio_ubuntu22.04-v1.AppImage"),
            a("BambuStudio_ubuntu24.04-v1.AppImage"),
            a("Bambu_Studio_win-v1.exe"),
        ];
        assert_eq!(
            pick_asset(&assets).unwrap().name,
            "BambuStudio_ubuntu24.04-v1.AppImage"
        );
        assert!(pick_asset(&[a("x.exe")]).is_none());
    }
}
