//! Bambu Studio's bundled system presets, flattened for its command line.
//!
//! The presets shipped in `resources/profiles/BBL` inherit from each other
//! (`inherits`) and pull in G-code templates (`include`). The GUI resolves that
//! chain itself, but the CLI does not: it only fully understands flattened
//! presets in `machine_full/`, `process_full/` and `filament_full/`, which Bambu
//! generates server-side and does not ship. Fed raw presets, the CLI silently
//! falls back to generic defaults (wrong bed size, placeholder start G-code), so
//! we generate the flattened folders ourselves, merging exactly as Studio does:
//! parent first, then each included template, then the preset's own keys.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

const VENDOR: &str = "BBL";
const INDEX: &str = "bambuprint-index.json";
/// Bump when the flattening logic changes, so existing folders are regenerated.
const FORMAT: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Machine,
    Process,
    Filament,
}

impl Kind {
    fn full_dir(self) -> &'static str {
        match self {
            Kind::Machine => "machine_full",
            Kind::Process => "process_full",
            Kind::Filament => "filament_full",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Model {
    pub name: String,
    pub model_id: String,
    pub nozzles: Vec<String>,
    /// Studio's name for the plate the printer ships with ("Textured PEI Plate").
    #[serde(default)]
    pub default_bed_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachinePreset {
    pub name: String,
    pub printer_model: String,
    pub nozzle: String,
    pub default_process: String,
    pub default_filaments: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessPreset {
    pub name: String,
    pub compatible_printers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilamentPreset {
    pub name: String,
    pub compatible_printers: Vec<String>,
    pub filament_type: String,
    pub filament_id: String,
    pub vendor: String,
}

/// What `generate` wrote, read back by the setup menus and the slicer.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Index {
    pub format: u32,
    pub source_version: String,
    pub models: Vec<Model>,
    pub machines: Vec<MachinePreset>,
    pub processes: Vec<ProcessPreset>,
    pub filaments: Vec<FilamentPreset>,
}

/// Where the flattened presets live: `<dir>/{machine,process,filament}_full/<name>.json`.
#[derive(Debug, Clone)]
pub struct Presets {
    pub dir: PathBuf,
    pub index: Index,
}

impl Presets {
    pub fn load(dir: &Path) -> Result<Presets> {
        let text = fs::read_to_string(dir.join(INDEX)).with_context(|| {
            format!(
                "no preset index in {} (run `bambuprint setup`)",
                dir.display()
            )
        })?;
        Ok(Presets {
            dir: dir.to_owned(),
            index: serde_json::from_str(&text)?,
        })
    }

    fn path(&self, kind: Kind, name: &str) -> Result<PathBuf> {
        let p = self.dir.join(kind.full_dir()).join(format!("{name}.json"));
        if !p.exists() {
            bail!(
                "unknown {} preset {name:?}",
                format!("{kind:?}").to_lowercase()
            );
        }
        Ok(p)
    }

    pub fn machine_path(&self, name: &str) -> Result<PathBuf> {
        self.path(Kind::Machine, name)
    }
    pub fn process_path(&self, name: &str) -> Result<PathBuf> {
        self.path(Kind::Process, name)
    }
    pub fn filament_path(&self, name: &str) -> Result<PathBuf> {
        self.path(Kind::Filament, name)
    }

    pub fn model_for_id(&self, model_id: &str) -> Option<&Model> {
        self.index
            .models
            .iter()
            .find(|m| m.model_id.eq_ignore_ascii_case(model_id))
    }

    /// The plate a machine preset's printer model ships with, if the profile says.
    pub fn default_plate(&self, machine: &str) -> Option<&str> {
        let m = self.index.machines.iter().find(|m| m.name == machine)?;
        self.index
            .models
            .iter()
            .find(|x| x.name == m.printer_model)
            .map(|x| x.default_bed_type.as_str())
            .filter(|b| !b.is_empty())
    }

    pub fn machine(&self, model: &str, nozzle: &str) -> Option<&MachinePreset> {
        self.index
            .machines
            .iter()
            .find(|m| m.printer_model == model && m.nozzle == nozzle)
    }

    pub fn processes_for(&self, machine: &str) -> Vec<&ProcessPreset> {
        self.index
            .processes
            .iter()
            .filter(|p| p.compatible_printers.iter().any(|c| c == machine))
            .collect()
    }

    pub fn filaments_for(&self, machine: &str) -> Vec<&FilamentPreset> {
        self.index
            .filaments
            .iter()
            .filter(|f| f.compatible_printers.iter().any(|c| c == machine))
            .collect()
    }

    /// The filament preset for a loaded AMS tray (its `tray_info_idx` is the preset's filament_id).
    pub fn filament_for_tray(&self, machine: &str, filament_id: &str) -> Option<&FilamentPreset> {
        self.filaments_for(machine)
            .into_iter()
            .find(|f| f.filament_id == filament_id)
    }
}

/// Is the generated folder present and produced from this Studio version by this code?
pub fn up_to_date(dir: &Path, source_version: &str) -> bool {
    Presets::load(dir)
        .is_ok_and(|p| p.index.format == FORMAT && p.index.source_version == source_version)
}

/// Flattens every instantiable BBL preset under `resources` into `out`.
pub fn generate(resources: &Path, out: &Path) -> Result<Presets> {
    let root = resources.join("profiles").join(VENDOR);
    let bundle: Value = read_json(&resources.join("profiles").join(format!("{VENDOR}.json")))?;
    let source_version = bundle
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();

    let mut files: HashMap<(Kind, String), PathBuf> = HashMap::new();
    let mut model_files = Vec::new();
    for (list, kind) in [
        ("machine_model_list", None),
        ("machine_list", Some(Kind::Machine)),
        ("process_list", Some(Kind::Process)),
        ("filament_list", Some(Kind::Filament)),
    ] {
        for e in bundle
            .get(list)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let (Some(name), Some(sub)) = (
                e.get("name").and_then(Value::as_str),
                e.get("sub_path").and_then(Value::as_str),
            ) else {
                continue;
            };
            match kind {
                Some(k) => {
                    files.insert((k, name.to_owned()), root.join(sub));
                }
                None => model_files.push(root.join(sub)),
            }
        }
    }
    if files.is_empty() {
        bail!("no presets found in {}", root.display());
    }

    let mut flattener = Flattener {
        files: &files,
        raw: HashMap::new(),
        done: HashMap::new(),
    };
    let mut index = Index {
        format: FORMAT,
        source_version,
        ..Default::default()
    };

    let staging = out.with_extension("tmp");
    let _ = fs::remove_dir_all(&staging);
    for kind in [Kind::Machine, Kind::Process, Kind::Filament] {
        fs::create_dir_all(staging.join(kind.full_dir()))?;
    }

    // Printer models: the CLI looks up machine_full/<printer_model>.json for the model id.
    for path in &model_files {
        let m: Map<String, Value> = read_json(path)?;
        let name = str_of(&m, "name");
        write_preset(&staging, Kind::Machine, &name, &m)?;
        index.models.push(Model {
            model_id: str_of(&m, "model_id"),
            default_bed_type: str_of(&m, "default_bed_type"),
            nozzles: str_of(&m, "nozzle_diameter")
                .split(';')
                .map(str::to_owned)
                .filter(|s| !s.is_empty())
                .collect(),
            name,
        });
    }

    let mut names: Vec<(Kind, String)> = files.keys().cloned().collect();
    names.sort_by(|a, b| a.1.cmp(&b.1));
    for (kind, name) in names {
        let raw = flattener.raw(kind, &name)?;
        if raw.get("instantiation").and_then(Value::as_str) != Some("true") {
            continue;
        }
        let mut flat = flattener.flatten(kind, &name, 0)?;
        flat.insert("from".into(), Value::from("system"));
        flat.insert("inherits".into(), Value::from(""));
        write_preset(&staging, kind, &name, &flat)?;
        match kind {
            Kind::Machine => index.machines.push(MachinePreset {
                printer_model: str_of(&flat, "printer_model"),
                nozzle: str_of(&flat, "printer_variant"),
                default_process: str_of(&flat, "default_print_profile"),
                default_filaments: strings_of(&flat, "default_filament_profile"),
                name,
            }),
            Kind::Process => index.processes.push(ProcessPreset {
                compatible_printers: strings_of(&flat, "compatible_printers"),
                name,
            }),
            Kind::Filament => index.filaments.push(FilamentPreset {
                compatible_printers: strings_of(&flat, "compatible_printers"),
                filament_type: strings_of(&flat, "filament_type")
                    .into_iter()
                    .next()
                    .unwrap_or_default(),
                filament_id: str_of(&flat, "filament_id"),
                vendor: strings_of(&flat, "filament_vendor")
                    .into_iter()
                    .next()
                    .unwrap_or_default(),
                name,
            }),
        }
    }

    fs::write(staging.join(INDEX), serde_json::to_string(&index)?)?;
    for kind in [Kind::Machine, Kind::Process, Kind::Filament] {
        let _ = fs::remove_dir_all(out.join(kind.full_dir()));
    }
    fs::create_dir_all(out)?;
    for kind in [Kind::Machine, Kind::Process, Kind::Filament] {
        fs::rename(staging.join(kind.full_dir()), out.join(kind.full_dir()))?;
    }
    fs::rename(staging.join(INDEX), out.join(INDEX))?;
    let _ = fs::remove_dir_all(&staging);
    Ok(Presets {
        dir: out.to_owned(),
        index,
    })
}

struct Flattener<'a> {
    files: &'a HashMap<(Kind, String), PathBuf>,
    raw: HashMap<(Kind, String), Map<String, Value>>,
    done: HashMap<(Kind, String), Map<String, Value>>,
}

impl Flattener<'_> {
    fn raw(&mut self, kind: Kind, name: &str) -> Result<Map<String, Value>> {
        let key = (kind, name.to_owned());
        if let Some(m) = self.raw.get(&key) {
            return Ok(m.clone());
        }
        let path = self
            .files
            .get(&key)
            .with_context(|| format!("preset {name:?} is referenced but missing"))?;
        let m: Map<String, Value> = read_json(path)?;
        self.raw.insert(key, m.clone());
        Ok(m)
    }

    fn flatten(&mut self, kind: Kind, name: &str, depth: u32) -> Result<Map<String, Value>> {
        if depth > 32 {
            bail!("preset inheritance loop at {name:?}");
        }
        let key = (kind, name.to_owned());
        if let Some(m) = self.done.get(&key) {
            return Ok(m.clone());
        }
        let own = self.raw(kind, name)?;
        let mut out = match own
            .get("inherits")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            Some(parent) => self.flatten(kind, parent, depth + 1)?,
            None => Map::new(),
        };
        for inc in strings_of(&own, "include") {
            if let Ok(tpl) = self.flatten(kind, &inc, depth + 1) {
                for (k, v) in tpl {
                    if !is_meta(&k) {
                        out.insert(k, v);
                    }
                }
            }
        }
        for (k, v) in own {
            if !matches!(k.as_str(), "inherits" | "include" | "instantiation") {
                out.insert(k, v);
            }
        }
        self.done.insert(key, out.clone());
        Ok(out)
    }
}

/// Keys that describe a template preset itself rather than settings it provides.
fn is_meta(k: &str) -> bool {
    matches!(
        k,
        "name" | "inherits" | "include" | "instantiation" | "from" | "type" | "setting_id"
    )
}

fn write_preset(dir: &Path, kind: Kind, name: &str, data: &Map<String, Value>) -> Result<()> {
    // Names may contain '/', which Studio's CLI also treats as a path separator.
    let path = dir.join(kind.full_dir()).join(format!("{name}.json"));
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&path, serde_json::to_string_pretty(data)?)
        .with_context(|| format!("cannot write {}", path.display()))
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let text =
        fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("invalid JSON in {}", path.display()))
}

fn str_of(m: &Map<String, Value>, k: &str) -> String {
    match m.get(k) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a.first().and_then(Value::as_str).unwrap_or("").to_owned(),
        _ => String::new(),
    }
}

fn strings_of(m: &Map<String, Value>, k: &str) -> Vec<String> {
    match m.get(k) {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        Some(Value::String(s)) if !s.is_empty() => vec![s.clone()],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn flattens_like_studio() {
        let dir = std::env::temp_dir().join(format!("bp-presets-{}", std::process::id()));
        let res = dir.join("resources");
        let bbl = res.join("profiles/BBL");
        fs::create_dir_all(bbl.join("machine")).unwrap();
        let w = |p: &str, v: Value| fs::write(bbl.join(p), v.to_string()).unwrap();
        w(
            "machine/base.json",
            json!({"name": "base", "instantiation": "false", "bed": "200", "start": "generic", "speed": "1"}),
        );
        w(
            "machine/tpl.json",
            json!({"name": "tpl", "instantiation": "false", "start": "REAL START"}),
        );
        w(
            "machine/P 0.4.json",
            json!({"name": "P 0.4", "inherits": "base", "include": ["tpl"], "instantiation": "true", "bed": "256", "printer_model": "P", "printer_variant": "0.4"}),
        );
        w(
            "machine/P.json",
            json!({"name": "P", "model_id": "C99", "nozzle_diameter": "0.4;0.2"}),
        );
        fs::write(
            res.join("profiles/BBL.json"),
            json!({"version": "1.2.3", "machine_model_list": [{"name": "P", "sub_path": "machine/P.json"}],
                   "machine_list": [{"name": "base", "sub_path": "machine/base.json"}, {"name": "tpl", "sub_path": "machine/tpl.json"},
                                    {"name": "P 0.4", "sub_path": "machine/P 0.4.json"}],
                   "process_list": [], "filament_list": []})
            .to_string(),
        )
        .unwrap();

        let out = dir.join("out");
        let p = generate(&res, &out).unwrap();
        let flat: Map<String, Value> = read_json(&p.machine_path("P 0.4").unwrap()).unwrap();
        assert_eq!(flat["bed"], "256");
        assert_eq!(flat["start"], "REAL START");
        assert_eq!(flat["speed"], "1");
        assert_eq!(flat["from"], "system");
        assert!(!flat.contains_key("include"));
        assert!(out.join("machine_full/P.json").exists());
        assert!(!out.join("machine_full/base.json").exists());
        assert_eq!(p.model_for_id("c99").unwrap().nozzles, vec!["0.4", "0.2"]);
        assert_eq!(p.machine("P", "0.4").unwrap().name, "P 0.4");
        assert!(up_to_date(&out, "1.2.3"));
        fs::remove_dir_all(&dir).unwrap();
    }
}
