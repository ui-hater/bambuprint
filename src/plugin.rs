//! Downloads and installs the Bambu network plugin.

use crate::agent::{self, STUDIO_VERSION};
use crate::config::{Paths, Region, Settings};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::fs;
use std::io::Read;
use std::path::Path;

/// Files the plugin package must provide. The rest (camera streaming libraries) are optional.
const REQUIRED: &[&str] = &["libbambu_networking.so"];

#[derive(Deserialize)]
struct ResourceResponse {
    message: String,
    #[serde(default)]
    resources: Vec<Resource>,
}

#[derive(Deserialize)]
struct Resource {
    version: String,
    url: String,
}

pub fn http_client(settings: &Settings) -> Result<reqwest::blocking::Client> {
    let mut headers = reqwest::header::HeaderMap::new();
    for (k, v) in agent::client_headers(&settings.device_id) {
        headers.insert(k, v.parse()?);
    }
    Ok(reqwest::blocking::Client::builder()
        .default_headers(headers)
        .user_agent("BambuStudio")
        .timeout(std::time::Duration::from_secs(300))
        .build()?)
}

/// Asks Bambu's update service which plugin build matches `version` (e.g. 02.09.02.00).
fn find_package(
    client: &reqwest::blocking::Client,
    region: Region,
    version: &str,
) -> Result<Resource> {
    let url = format!(
        "{}/v1/iot-service/api/slicer/resource?slicer/plugins/cloud={version}",
        region.api_base()
    );
    let resp: ResourceResponse = client
        .get(&url)
        .send()
        .context("cannot reach Bambu's update service")?
        .error_for_status()?
        .json()
        .context("unexpected response from Bambu's update service")?;
    if resp.message != "success" {
        bail!("Bambu's update service answered: {}", resp.message);
    }
    resp.resources
        .into_iter()
        .find(|r| !r.url.is_empty())
        .with_context(|| format!("no network plugin is published for version {version}"))
}

pub fn install(paths: &Paths, settings: &Settings, force: bool) -> Result<()> {
    let wanted = format!("{}00", &agent::abi_version()[..9]);
    let client = http_client(settings)?;
    let package = find_package(&client, settings.region, &wanted)?;
    if !agent::compatible(&package.version) {
        bail!(
            "Bambu now publishes plugin {} for this release line, which does not match the ABI this build uses ({})",
            package.version,
            agent::abi_version()
        );
    }

    let marker = paths.plugin_dir.join("version.txt");
    if !force
        && fs::read_to_string(&marker).is_ok_and(|v| v.trim() == package.version)
        && paths.plugin_library().exists()
    {
        crate::outln!(
            "Network plugin {} is already installed in {}",
            package.version,
            paths.plugin_dir.display()
        );
        return Ok(());
    }

    eprintln!("Downloading network plugin {} ...", package.version);
    let mut bytes = Vec::new();
    client
        .get(&package.url)
        .send()
        .context("plugin download failed")?
        .error_for_status()?
        .read_to_end(&mut bytes)?;

    extract(&bytes, &paths.plugin_dir)?;
    fs::write(&marker, format!("{}\n", package.version))?;
    crate::outln!(
        "Installed network plugin {} to {}",
        package.version,
        paths.plugin_dir.display()
    );
    Ok(())
}

/// Unpacks the shared libraries from the package into `dest`, replacing what is there.
fn extract(zip_bytes: &[u8], dest: &Path) -> Result<()> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip_bytes))
        .context("plugin package is not a zip")?;
    let staging = dest.with_extension("new");
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging)?;

    let mut found = Vec::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        // Only take plain shared-library names; ignore any directory structure.
        let Some(name) = entry
            .enclosed_name()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        else {
            continue;
        };
        if !name.ends_with(".so") || name.starts_with('.') {
            continue;
        }
        let out = staging.join(&name);
        let mut data = Vec::new();
        entry.read_to_end(&mut data)?;
        fs::write(&out, &data)?;
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&out, fs::Permissions::from_mode(0o755))?;
        found.push(name);
    }
    for req in REQUIRED {
        if !found.iter().any(|f| f == req) {
            let _ = fs::remove_dir_all(&staging);
            bail!("plugin package does not contain {req}");
        }
    }

    let _ = fs::remove_dir_all(dest);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(&staging, dest)?;
    Ok(())
}

pub fn status(paths: &Paths) -> Result<()> {
    let lib = paths.plugin_library();
    crate::outln!("plugin dir:   {}", paths.plugin_dir.display());
    crate::outln!("needs ABI:    {}", agent::abi_version());
    crate::outln!("presents as:  Bambu Studio {STUDIO_VERSION}");
    if !lib.exists() {
        crate::outln!("installed:    no (run `bambuprint plugin install`)");
        return Ok(());
    }
    let version = agent::load_plugin(&lib)?;
    let ok = if agent::compatible(&version) {
        "compatible"
    } else {
        "INCOMPATIBLE"
    };
    crate::outln!("installed:    {version} ({ok})");
    Ok(())
}
