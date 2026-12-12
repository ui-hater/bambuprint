//! Reads what the CLI needs from a Bambu project file (.3mf / .gcode.3mf).

use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct Filament {
    /// 1-based filament slot in the project.
    pub id: u32,
    /// Bambu filament ID in the slice (e.g. GFA00), when known.
    pub info_idx: String,
    pub kind: String,
    pub color: String,
    pub used_g: String,
}

#[derive(Debug, Clone, Default)]
pub struct Plate {
    pub index: u32,
    pub has_gcode: bool,
    pub filaments: Vec<Filament>,
    pub prediction_s: Option<u64>,
    pub weight_g: Option<String>,
    pub bed_type: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Project {
    pub plates: Vec<Plate>,
    pub printer_model: Option<String>,
    pub bed_type: Option<String>,
    /// Number of filament slots defined in the project (length of the AMS mapping).
    pub filament_count: usize,
}

impl Project {
    pub fn is_sliced(&self) -> bool {
        self.plates.iter().any(|p| p.has_gcode)
    }

    pub fn plate(&self, index: u32) -> Option<&Plate> {
        self.plates.iter().find(|p| p.index == index)
    }

    pub fn sliced_plates(&self) -> Vec<u32> {
        self.plates
            .iter()
            .filter(|p| p.has_gcode)
            .map(|p| p.index)
            .collect()
    }
}

pub fn is_3mf(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("3mf"))
}

pub fn read(path: &Path) -> Result<Project> {
    let file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file)
        .with_context(|| format!("{} is not a valid 3MF file", path.display()))?;

    let names: Vec<String> = zip
        .file_names()
        .filter_map(|n| n.ok().map(|n| n.into_owned()))
        .collect();
    let mut read_entry = |name: &str| -> Option<String> {
        let mut entry = zip.by_name(name).ok()?;
        let mut s = String::new();
        entry.read_to_string(&mut s).ok()?;
        Some(s)
    };

    let mut plates: BTreeMap<u32, Plate> = BTreeMap::new();
    for name in &names {
        if let Some(n) = name
            .strip_prefix("Metadata/plate_")
            .and_then(|rest| rest.strip_suffix(".gcode"))
            .and_then(|n| n.parse::<u32>().ok())
        {
            plates
                .entry(n)
                .or_insert_with(|| Plate {
                    index: n,
                    ..Default::default()
                })
                .has_gcode = true;
        }
    }

    if let Some(xml) = read_entry("Metadata/slice_info.config") {
        for block in blocks(&xml, "plate") {
            let meta: BTreeMap<String, String> = tags(block, "metadata")
                .into_iter()
                .filter_map(|a| Some((a.get("key")?.clone(), a.get("value")?.clone())))
                .collect();
            let Some(index) = meta.get("index").and_then(|v| v.parse::<u32>().ok()) else {
                continue;
            };
            let plate = plates.entry(index).or_insert_with(|| Plate {
                index,
                ..Default::default()
            });
            plate.prediction_s = meta.get("prediction").and_then(|v| v.parse().ok());
            plate.weight_g = meta.get("weight").cloned();
            plate.filaments = tags(block, "filament")
                .into_iter()
                .filter_map(|a| {
                    Some(Filament {
                        id: a.get("id")?.parse().ok()?,
                        info_idx: a.get("tray_info_idx").cloned().unwrap_or_default(),
                        kind: a.get("type").cloned().unwrap_or_default(),
                        color: a.get("color").cloned().unwrap_or_default(),
                        used_g: a.get("used_g").cloned().unwrap_or_default(),
                    })
                })
                .collect();
        }
    }

    let indices: Vec<u32> = plates.keys().copied().collect();
    for index in indices {
        if let Some(j) = read_entry(&format!("Metadata/plate_{index}.json"))
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            && let Some(bed) = j
                .get("bed_type")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        {
            plates.get_mut(&index).unwrap().bed_type = Some(bed.to_owned());
        }
    }

    let mut project = Project {
        plates: plates.into_values().collect(),
        ..Default::default()
    };
    if let Some(settings) = read_entry("Metadata/project_settings.config")
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
    {
        project.printer_model = settings
            .get("printer_model")
            .and_then(Value::as_str)
            .map(str::to_owned);
        project.bed_type = settings
            .get("curr_bed_type")
            .and_then(Value::as_str)
            .map(bed_type_code);
        project.filament_count = ["filament_colour", "filament_type"]
            .iter()
            .filter_map(|k| settings.get(*k).and_then(Value::as_array).map(Vec::len))
            .max()
            .unwrap_or(0);
    }
    let highest_used = project
        .plates
        .iter()
        .flat_map(|p| p.filaments.iter().map(|f| f.id as usize))
        .max()
        .unwrap_or(0);
    project.filament_count = project.filament_count.max(highest_used);
    Ok(project)
}

/// Build plates: Bambu Studio's name (what slicing uses) and the code the printer expects in a task.
pub const PLATES: &[(&str, &str)] = &[
    ("Textured PEI Plate", "textured_plate"),
    ("Cool Plate", "cool_plate"),
    ("Engineering Plate", "eng_plate"),
    ("High Temp Plate", "hot_plate"),
    ("Supertack Plate", "supertack_plate"),
];

/// Resolves a plate given as Studio name, task code or short code ("textured", "cool", "eng",
/// "hot", "supertack", "pei"), case-insensitively, to Studio's name.
pub fn plate_name(input: &str) -> Option<&'static str> {
    let x = input.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    PLATES
        .iter()
        .find(|(name, code)| {
            x == name.to_ascii_lowercase().replace(' ', "_")
                || x == *code
                || Some(x.as_str()) == code.strip_suffix("_plate")
                || (x == "pei" && *code == "textured_plate")
        })
        .map(|(name, _)| *name)
}

/// Like [`plate_name`], with an error that lists the choices.
pub fn parse_plate(input: &str) -> anyhow::Result<&'static str> {
    plate_name(input).ok_or_else(|| {
        let list: Vec<String> = PLATES
            .iter()
            .map(|(n, c)| format!("{} ({n})", c.trim_end_matches("_plate")))
            .collect();
        anyhow::anyhow!("unknown plate {input:?}; use one of: {}", list.join(", "))
    })
}

/// Converts a Bambu Studio bed name into the code the printer expects in a task.
pub fn bed_type_code(name: &str) -> String {
    match PLATES.iter().find(|(n, _)| *n == name) {
        Some((_, code)) => code,
        None if name.contains('_') => name,
        None => "auto",
    }
    .to_owned()
}

/// Inner text of every `<tag>...</tag>` element.
fn blocks<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find(&open) {
        let after = &rest[start + open.len()..];
        let Some(end) = after.find(&close) else { break };
        out.push(&after[..end]);
        rest = &after[end + close.len()..];
    }
    out
}

/// Attributes of every `<tag .../>` element in `xml`.
fn tags(xml: &str, tag: &str) -> Vec<BTreeMap<String, String>> {
    let open = format!("<{tag} ");
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find(&open) {
        let after = &rest[start + open.len()..];
        let end = after.find('>').unwrap_or(after.len());
        out.push(attributes(&after[..end]));
        rest = &after[end..];
    }
    out
}

fn attributes(s: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let mut rest = s;
    while let Some(eq) = rest.find("=\"") {
        let key = rest[..eq].trim().trim_start_matches('/').to_owned();
        let after = &rest[eq + 2..];
        let Some(close) = after.find('"') else { break };
        map.insert(key, unescape(&after[..close]));
        rest = &after[close + 1..];
    }
    map
}

fn unescape(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_slice_info() {
        let xml = r##"<?xml version="1.0"?><config><plate>
            <metadata key="index" value="2"/>
            <metadata key="prediction" value="3600"/>
            <filament id="1" type="PLA" color="#FF0000" used_g="4.2" />
            <filament id="3" type="PETG" color="#00FF00" used_g="1.0" />
        </plate></config>"##;
        let plates = blocks(xml, "plate");
        assert_eq!(plates.len(), 1);
        let meta = tags(plates[0], "metadata");
        assert_eq!(meta[0]["key"], "index");
        assert_eq!(meta[0]["value"], "2");
        let fil = tags(plates[0], "filament");
        assert_eq!(fil.len(), 2);
        assert_eq!(fil[1]["type"], "PETG");
        assert_eq!(fil[0]["color"], "#FF0000");
    }

    #[test]
    fn bed_codes() {
        assert_eq!(bed_type_code("Textured PEI Plate"), "textured_plate");
        assert_eq!(bed_type_code("hot_plate"), "hot_plate");
        assert_eq!(bed_type_code("Something New"), "auto");
        assert_eq!(plate_name("textured"), Some("Textured PEI Plate"));
        assert_eq!(plate_name("PEI"), Some("Textured PEI Plate"));
        assert_eq!(plate_name("cool_plate"), Some("Cool Plate"));
        assert_eq!(plate_name("high temp plate"), Some("High Temp Plate"));
        assert_eq!(plate_name("eng"), Some("Engineering Plate"));
        assert!(plate_name("glass").is_none());
    }
}
