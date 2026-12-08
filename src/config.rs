//! On-disk locations and persistent settings.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Paths {
    /// Holds `config.json`.
    pub config_dir: PathBuf,
    /// Where the network plugin's `.so` files are installed.
    pub plugin_dir: PathBuf,
    /// Working directory handed to the plugin: its session file, logs and cert live here.
    pub agent_dir: PathBuf,
    pub data_dir: PathBuf,
}

impl Paths {
    pub fn resolve(plugin_dir_override: Option<PathBuf>) -> Result<Self> {
        let config_dir = dirs::config_dir()
            .context("cannot determine the config directory")?
            .join("bambuprint");
        let data_dir = dirs::data_dir()
            .context("cannot determine the data directory")?
            .join("bambuprint");
        Ok(Paths {
            config_dir,
            plugin_dir: plugin_dir_override.unwrap_or_else(|| data_dir.join("plugins")),
            agent_dir: data_dir.join("agent"),
            data_dir,
        })
    }

    pub fn settings_file(&self) -> PathBuf {
        self.config_dir.join("config.json")
    }

    pub fn plugin_library(&self) -> PathBuf {
        self.plugin_dir.join("libbambu_networking.so")
    }

    /// bambuprint's own unpacked Bambu Studio.
    pub fn studio_dir(&self) -> PathBuf {
        self.data_dir.join("bambu-studio")
    }

    /// Flattened presets for a Bambu Studio that bambuprint does not manage.
    pub fn presets_dir(&self) -> PathBuf {
        self.data_dir.join("presets")
    }
}

/// How `print` assigns the plate's filaments to AMS trays when `--ams` is not given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AmsMode {
    /// Match each filament to a loaded tray of the same material, closest colour.
    #[default]
    Auto,
    /// Show a numbered menu of trays for each filament.
    Ask,
    /// Feed everything from the external spool.
    External,
}

/// Bambu runs separate clouds for mainland China and everywhere else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, clap::ValueEnum)]
pub enum Region {
    /// Global cloud (api.bambulab.com)
    #[default]
    #[serde(rename = "global")]
    Global,
    /// China cloud (api.bambulab.cn)
    #[serde(rename = "china")]
    China,
}

impl Region {
    /// The country code the plugin understands.
    pub fn country_code(self) -> &'static str {
        match self {
            Region::Global => "US",
            Region::China => "CN",
        }
    }

    pub fn api_base(self) -> &'static str {
        match self {
            Region::Global => "https://api.bambulab.com",
            Region::China => "https://api.bambulab.cn",
        }
    }

    /// Web host used for the two-factor sign-in step.
    pub fn web_base(self) -> &'static str {
        match self {
            Region::Global => "https://bambulab.com",
            Region::China => "https://bambulab.cn",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Settings {
    #[serde(default)]
    pub region: Region,
    /// Stable per-install id sent as X-BBL-Device-ID, like Bambu Studio's slicer_uuid.
    #[serde(default)]
    pub device_id: String,
    /// Path to the Bambu Studio executable used for slicing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slicer: Option<String>,
    /// Printer used when `--printer` is not given (name or serial).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_printer: Option<String>,
    /// Browser command for signing in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser: Option<String>,
    /// Default presets for slicing plain models (names of Bambu system presets).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub filament_presets: Vec<String>,
    /// Build plate plain models are sliced for (Studio's name, e.g. "Textured PEI Plate").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plate_type: Option<String>,
    #[serde(default)]
    pub ams_mode: AmsMode,
}

impl Settings {
    pub fn browser(&self) -> &str {
        self.browser
            .as_deref()
            .filter(|b| !b.is_empty())
            .unwrap_or("firefox")
    }
}

impl Settings {
    pub fn load(paths: &Paths) -> Result<Self> {
        let file = paths.settings_file();
        let mut settings: Settings = match fs::read_to_string(&file) {
            Ok(text) => serde_json::from_str(&text)
                .with_context(|| format!("invalid settings file {}", file.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", file.display())),
        };
        if settings.device_id.is_empty() {
            settings.device_id = uuid::Uuid::new_v4().to_string();
            settings.save(paths)?;
        }
        Ok(settings)
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        write_private(
            &paths.settings_file(),
            serde_json::to_string_pretty(self)?.as_bytes(),
        )
    }
}

/// Writes a file readable only by the current user, creating parent directories.
pub fn write_private(path: &Path, contents: &[u8]) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("cannot write {}", path.display()))?;
    f.set_permissions(fs::Permissions::from_mode(0o600))?;
    std::io::Write::write_all(&mut f, contents)?;
    Ok(())
}
