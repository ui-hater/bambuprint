//! Sending a sliced project to a cloud printer through the plugin's `start_print`.

use crate::agent::{Agent, Event};
use crate::ffi::BpPrintParams;
use crate::printers::Printer;
use crate::threemf::{Plate, Project};
use anyhow::{Result, bail};
use serde_json::{Map, Value, json};
use std::ffi::CString;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Tray id the printer uses for the external spool holder.
const EXTERNAL_TRAY: i32 = 254;

/// Where one project filament is loaded on the printer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    /// Global AMS tray number: AMS unit * 4 + tray (AMS HT units use their own id, 128+).
    Ams(i32),
    External,
}

impl Slot {
    fn parse(s: &str) -> Result<Slot> {
        let s = s.trim();
        if s.eq_ignore_ascii_case("ext") || s.eq_ignore_ascii_case("external") {
            return Ok(Slot::External);
        }
        match s.parse::<i32>() {
            Ok(n) if (0..=15).contains(&n) || (128..=135).contains(&n) => Ok(Slot::Ams(n)),
            _ => bail!(
                "invalid AMS slot {s:?}: use 0-15 (AMS unit*4 + tray), 128-135 (AMS HT) or \"ext\""
            ),
        }
    }

    pub fn describe(self) -> String {
        match self {
            Slot::External => "External spool".into(),
            Slot::Ams(n) if n >= 128 => format!("AMS HT {}", n - 127),
            Slot::Ams(n) => format!("AMS {} tray {} (slot {n})", n / 4 + 1, n % 4 + 1),
        }
    }

    fn tray_id(self) -> i32 {
        match self {
            Slot::Ams(n) => n,
            Slot::External => EXTERNAL_TRAY,
        }
    }

    fn ams_and_slot(self) -> (i32, i32) {
        match self {
            Slot::Ams(n) if n >= 128 => (n, 0),
            Slot::Ams(n) => (n / 4, n % 4),
            Slot::External => (EXTERNAL_TRAY, 0),
        }
    }
}

/// Parses `--ams`: either a list in the plate's filament order (`0,2,ext`)
/// or explicit `filament:slot` pairs (`1:0,3:ext`). Returns (filament id, slot) pairs.
pub fn parse_ams_spec(spec: &str, plate: &Plate) -> Result<Vec<(u32, Slot)>> {
    let parts: Vec<&str> = spec
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.iter().any(|p| p.contains(':') || p.contains('=')) {
        return parts
            .iter()
            .map(|p| {
                let (f, s) = p.split_once([':', '=']).ok_or_else(|| {
                    anyhow::anyhow!("mix of plain and filament:slot entries in --ams")
                })?;
                let id: u32 = f
                    .trim()
                    .parse()
                    .map_err(|_| anyhow::anyhow!("bad filament number {f:?} in --ams"))?;
                if !plate.filaments.iter().any(|x| x.id == id) {
                    bail!("filament {id} is not used on plate {}", plate.index);
                }
                Ok((id, Slot::parse(s)?))
            })
            .collect();
    }
    if parts.len() != plate.filaments.len() {
        bail!(
            "plate {} uses {} filament(s) but --ams lists {} slot(s)",
            plate.index,
            plate.filaments.len(),
            parts.len()
        );
    }
    plate
        .filaments
        .iter()
        .zip(parts)
        .map(|(f, s)| Ok((f.id, Slot::parse(s)?)))
        .collect()
}

/// A tray as reported by the printer.
#[derive(Debug, Clone)]
pub struct Tray {
    pub slot: Slot,
    pub kind: String,
    pub color: String,
    /// Bambu filament id of the loaded spool (e.g. GFA00), when known.
    pub info_idx: String,
}

impl Tray {
    pub fn describe(&self) -> String {
        let color = self.color.get(..6).unwrap_or(&self.color);
        format!("{}: {} #{color}", self.slot.describe(), self.kind)
    }
}

/// Loaded trays in the printer's status report, AMS units first, then the external spool.
pub fn trays(report: &Map<String, Value>) -> Vec<Tray> {
    let num = |v: Option<&Value>| {
        v.and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse::<i32>().ok())
                .or(v.as_i64().map(|n| n as i32))
        })
    };
    let mut out = Vec::new();
    if let Some(units) = report
        .get("ams")
        .and_then(|a| a.get("ams"))
        .and_then(Value::as_array)
    {
        for unit in units {
            let ams_id = num(unit.get("id")).unwrap_or(0);
            for tray in unit
                .get("tray")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let kind = tray
                    .get("tray_type")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if kind.is_empty() {
                    continue;
                }
                let slot_id = num(tray.get("id")).unwrap_or(0);
                let slot = if ams_id >= 128 {
                    Slot::Ams(ams_id)
                } else {
                    Slot::Ams(ams_id * 4 + slot_id)
                };
                let color = tray
                    .get("tray_color")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let info_idx = tray
                    .get("tray_info_idx")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                out.push(Tray {
                    slot,
                    kind,
                    color,
                    info_idx,
                });
            }
        }
    }
    if let Some(vt) = report.get("vt_tray") {
        let kind = vt
            .get("tray_type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if !kind.is_empty() {
            let color = vt
                .get("tray_color")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            out.push(Tray {
                slot: Slot::External,
                kind,
                color,
                info_idx: vt
                    .get("tray_info_idx")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            });
        }
    }
    out
}

fn rgb(c: &str) -> Option<(i32, i32, i32)> {
    let h = c.trim_start_matches('#');
    if h.len() < 6 {
        return None;
    }
    let p = |i: usize| i32::from_str_radix(&h[i..i + 2], 16).ok();
    Some((p(0)?, p(2)?, p(4)?))
}

fn color_distance(a: &str, b: &str) -> i32 {
    match (rgb(a), rgb(b)) {
        (Some((r1, g1, b1)), Some((r2, g2, b2))) => {
            (r1 - r2).pow(2) + (g1 - g2).pow(2) + (b1 - b2).pow(2)
        }
        _ => i32::MAX / 2,
    }
}

/// Matches each filament on the plate to a loaded tray of the same material, closest colour first.
pub fn auto_map(plate: &Plate, report: &Map<String, Value>) -> Result<Vec<(u32, Slot)>> {
    let loaded = trays(report);
    let mut used: Vec<Slot> = Vec::new();
    let mut out = Vec::new();
    for f in &plate.filaments {
        let best = loaded
            .iter()
            .filter(|t| t.kind.eq_ignore_ascii_case(&f.kind) && !used.contains(&t.slot))
            .min_by_key(|t| {
                let id_matches = !f.info_idx.is_empty() && f.info_idx == t.info_idx;
                (color_distance(&f.color, &t.color), !id_matches)
            });
        match best {
            Some(t) => {
                used.push(t.slot);
                out.push((f.id, t.slot));
            }
            None => {
                let have: Vec<String> = loaded
                    .iter()
                    .map(|t| format!("{} {}", t.kind, t.color))
                    .collect();
                bail!(
                    "no loaded tray matches filament {} ({} {}). Loaded: {}.\nPick slots yourself with --ams (see `bambuprint status`).",
                    f.id,
                    f.kind,
                    f.color,
                    if have.is_empty() {
                        "nothing".into()
                    } else {
                        have.join(", ")
                    }
                );
            }
        }
    }
    Ok(out)
}

/// Asks, filament by filament, which loaded tray to use. The automatic match is the default.
pub fn ask_map(plate: &Plate, report: Option<&Map<String, Value>>) -> Result<Vec<(u32, Slot)>> {
    let loaded = report.map(trays).unwrap_or_default();
    let suggested = report
        .and_then(|r| auto_map(plate, r).ok())
        .unwrap_or_default();
    let mut choices: Vec<(Slot, String)> = loaded
        .iter()
        .filter(|t| t.slot != Slot::External)
        .map(|t| (t.slot, t.describe()))
        .collect();
    let ext = loaded.iter().find(|t| t.slot == Slot::External);
    choices.push((
        Slot::External,
        ext.map(Tray::describe)
            .unwrap_or_else(|| "External spool".into()),
    ));
    let labels: Vec<&str> = choices.iter().map(|(_, l)| l.as_str()).collect();

    let mut out = Vec::new();
    for f in &plate.filaments {
        let default = suggested
            .iter()
            .find(|(id, _)| *id == f.id)
            .and_then(|(_, s)| choices.iter().position(|(c, _)| c == s));
        let title = format!("Filament #{} ({} {}): which tray?", f.id, f.kind, f.color);
        let i = crate::menu::choose(&title, &labels, default)?;
        out.push((f.id, choices[i].0));
    }
    Ok(out)
}

pub struct Mapping {
    pub ams_mapping: String,
    pub ams_mapping2: String,
    pub ams_mapping_info: String,
    pub use_ams: bool,
}

/// Serializes a filament→slot mapping the way Bambu Studio sends it.
pub fn build_mapping(
    project: &Project,
    plate: &Plate,
    pairs: &[(u32, Slot)],
    report: Option<&Map<String, Value>>,
) -> Mapping {
    let loaded = report.map(trays).unwrap_or_default();
    let count = project
        .filament_count
        .max(pairs.iter().map(|(id, _)| *id as usize).max().unwrap_or(0));
    let mut v0 = Vec::new();
    let mut v1 = Vec::new();
    let mut info = Vec::new();
    for idx in 0..count {
        let id = idx as u32 + 1;
        match pairs.iter().find(|(f, _)| *f == id) {
            Some((_, slot)) => {
                let fil = plate.filaments.iter().find(|f| f.id == id);
                let target = loaded
                    .iter()
                    .find(|t| t.slot == *slot)
                    .map(|t| t.color.clone())
                    .unwrap_or_default();
                let (ams, s) = slot.ams_and_slot();
                v0.push(if *slot == Slot::External {
                    -1
                } else {
                    slot.tray_id()
                });
                v1.push(json!({ "ams_id": ams, "slot_id": s }));
                info.push(json!({
                    "ams": slot.tray_id(),
                    "sourceColor": fil.map(|f| color8(&f.color)).unwrap_or_default(),
                    "targetColor": target,
                    "filamentId": "",
                    "filamentType": fil.map(|f| f.kind.clone()).unwrap_or_default(),
                    "nozzleId": 0,
                }));
            }
            None => {
                v0.push(-1);
                v1.push(json!({ "ams_id": 255, "slot_id": 255 }));
                info.push(
                    json!({ "ams": -1, "targetColor": "", "filamentId": "", "filamentType": "" }),
                );
            }
        }
    }
    Mapping {
        ams_mapping: Value::from(v0).to_string(),
        ams_mapping2: Value::from(v1).to_string(),
        ams_mapping_info: Value::from(info).to_string(),
        use_ams: pairs.iter().any(|(_, s)| *s != Slot::External),
    }
}

/// "#RRGGBB" -> "RRGGBBFF", the form the printer uses.
fn color8(c: &str) -> String {
    let h = c.trim_start_matches('#').to_uppercase();
    if h.len() == 6 { format!("{h}FF") } else { h }
}

pub struct PrintRequest<'a> {
    pub file: &'a Path,
    pub printer: &'a Printer,
    pub plate: u32,
    pub task_name: String,
    pub bed_type: String,
    pub mapping: Option<Mapping>,
    pub use_ams_without_mapping: bool,
    pub bed_leveling: bool,
    pub flow_cali: bool,
    pub vibration_cali: bool,
    pub layer_inspect: bool,
    pub timelapse: bool,
}

fn stage_name(stage: i32) -> &'static str {
    match stage {
        0 => "Creating print task",
        1 => "Uploading",
        2 => "Waiting for the cloud",
        3 => "Sending to printer",
        4 => "Recording task",
        5 => "Waiting for the printer",
        6 => "Sent",
        _ => "Error",
    }
}

pub fn describe_error(code: i32) -> &'static str {
    match code {
        -17 => "timed out",
        -18 => "cancelled",
        -26 => "the printer rejected the job signature",
        -3010 => "could not create the project in the cloud",
        -3020 | -3030 | -3100 => "uploading the file to Bambu's storage failed",
        -3040 | -3050 | -3060 => "the cloud did not confirm the upload",
        -3070 => "the file does not exist",
        -3080 => "could not get upload permission (is the login still valid?)",
        -3090 => "the file is larger than 1 GB",
        -3110 => "could not update the project in the cloud",
        -3120 => "the cloud refused to create the print task",
        -3130 => "the printer did not acknowledge the job",
        -3140 => "the printer's encryption state is not ready yet; try again",
        -1000 => "the plugin does not provide start_print",
        -1001 => "the plugin threw an exception",
        _ => "the cloud print failed",
    }
}

pub fn send(agent: &Agent, req: &PrintRequest) -> Result<()> {
    let c = |s: &str| CString::new(s.replace('\0', "")).unwrap();
    let file = c(&std::path::absolute(req.file)?.to_string_lossy());
    let dev_id = c(&req.printer.dev_id);
    let task = c(&req.task_name);
    let preset = c(&format!("{}_plate_{}", req.task_name, req.plate));
    let empty = c("");
    let (m0, m1, mi, use_ams) = match &req.mapping {
        Some(m) => (
            c(&m.ams_mapping),
            c(&m.ams_mapping2),
            c(&m.ams_mapping_info),
            m.use_ams,
        ),
        None => (
            empty.clone(),
            empty.clone(),
            empty.clone(),
            req.use_ams_without_mapping,
        ),
    };
    let nozzles = c("[]");
    let conn = c("cloud");
    let print_type = c("from_normal");
    let dev_name = c(&req.printer.name);
    let bed = c(&req.bed_type);

    let params = BpPrintParams {
        dev_id: dev_id.as_ptr(),
        task_name: task.as_ptr(),
        project_name: task.as_ptr(),
        preset_name: preset.as_ptr(),
        // A sliced .gcode.3mf carries its own config, so it serves as both files (as in Bambu Studio's
        // "print an exported file" path).
        filename: file.as_ptr(),
        config_filename: file.as_ptr(),
        plate_index: req.plate as i32,
        ams_mapping: m0.as_ptr(),
        ams_mapping2: m1.as_ptr(),
        ams_mapping_info: mi.as_ptr(),
        nozzles_info: nozzles.as_ptr(),
        connection_type: conn.as_ptr(),
        print_type: print_type.as_ptr(),
        dev_name: dev_name.as_ptr(),
        task_bed_type: bed.as_ptr(),
        task_bed_leveling: req.bed_leveling,
        task_flow_cali: req.flow_cali,
        task_vibration_cali: req.vibration_cali,
        task_layer_inspect: req.layer_inspect,
        task_record_timelapse: req.timelapse,
        task_use_ams: use_ams,
        auto_bed_leveling: if req.bed_leveling { 1 } else { 0 },
        auto_flow_cali: if req.flow_cali { 1 } else { 0 },
        auto_offset_cali: 0,
    };

    let interrupted = Arc::new(AtomicBool::new(false));
    {
        let flag = interrupted.clone();
        let _ = ctrlc::set_handler(move || flag.store(true, Ordering::SeqCst));
    }

    struct SendParams(BpPrintParams);
    // The pointers inside refer to CStrings that outlive the scoped thread below.
    unsafe impl Send for SendParams {}
    let boxed = SendParams(params);

    let result = std::thread::scope(|scope| {
        let worker = scope.spawn(move || {
            // Bind the whole wrapper so the closure captures it (not just its non-Send field).
            let p = boxed;
            agent.start_print(&p.0)
        });
        let mut last_line = String::new();
        let mut last_error: Option<(i32, String)> = None;
        let mut cancel_sent = false;
        while !worker.is_finished() {
            if interrupted.load(Ordering::SeqCst) && !cancel_sent {
                eprintln!("\nCancelling ...");
                agent.request_cancel(true);
                cancel_sent = true;
            }
            match agent.poll(Duration::from_millis(200)) {
                Some(Event::PrintStatus { stage, code, info }) => {
                    if !(0..=100).contains(&code) || stage == 7 {
                        last_error = Some((code, info));
                        continue;
                    }
                    let line = if stage == 1 && code > 0 {
                        format!("{} {code}%", stage_name(stage))
                    } else {
                        stage_name(stage).to_owned()
                    };
                    if line != last_line {
                        eprintln!("  {line}");
                        last_line = line;
                    }
                }
                Some(Event::PrintWait { job_info, .. }) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&job_info)
                        && let Some(id) = v.get("job_id")
                    {
                        eprintln!("  Job id {id}");
                    }
                }
                _ => {}
            }
        }
        (worker.join().unwrap_or(-1001), last_error)
    });

    match result {
        (0, _) => Ok(()),
        (code, detail) => {
            let mut msg = format!("print failed: {} (code {code})", describe_error(code));
            if let Some((c, info)) = detail.filter(|(_, i)| !i.trim().is_empty()) {
                msg.push_str(&format!("\n  plugin reported code {c}: {}", info.trim()));
            }
            bail!(msg)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::threemf::Filament;

    fn plate() -> Plate {
        Plate {
            index: 1,
            has_gcode: true,
            filaments: vec![
                Filament {
                    id: 1,
                    info_idx: "GFA00".into(),
                    kind: "PLA".into(),
                    color: "#FFFFFF".into(),
                    used_g: "1".into(),
                },
                Filament {
                    id: 3,
                    info_idx: String::new(),
                    kind: "PETG".into(),
                    color: "#FF0000".into(),
                    used_g: "1".into(),
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn parses_specs() {
        let p = plate();
        assert_eq!(
            parse_ams_spec("2,ext", &p).unwrap(),
            vec![(1, Slot::Ams(2)), (3, Slot::External)]
        );
        assert_eq!(
            parse_ams_spec("3:5, 1:0", &p).unwrap(),
            vec![(3, Slot::Ams(5)), (1, Slot::Ams(0))]
        );
        assert!(parse_ams_spec("1", &p).is_err());
        assert!(parse_ams_spec("2:1", &p).is_err());
        assert!(parse_ams_spec("1,99", &p).is_err());
    }

    #[test]
    fn auto_maps_by_type_and_colour() {
        let report = json!({
            "ams": {"ams": [{"id": "0", "tray": [
                {"id": "0", "tray_type": "PLA", "tray_color": "000000FF", "tray_info_idx": "GFA00"},
                {"id": "1", "tray_type": "PLA", "tray_color": "FEFEFEFF"},
                {"id": "2", "tray_type": "PETG", "tray_color": "EE1111FF"},
                {"id": "3"}
            ]}]}
        });
        let pairs = auto_map(&plate(), report.as_object().unwrap()).unwrap();
        assert_eq!(pairs, vec![(1, Slot::Ams(1)), (3, Slot::Ams(2))]);
    }

    #[test]
    fn auto_map_breaks_colour_ties_by_filament_id() {
        let mut p = plate();
        p.filaments.truncate(1);
        let report = json!({
            "ams": {"ams": [{"id": "0", "tray": [
                {"id": "0", "tray_type": "PLA", "tray_color": "FFFFFFFF", "tray_info_idx": "GFA18"},
                {"id": "1", "tray_type": "PLA", "tray_color": "FFFFFFFF", "tray_info_idx": "GFA00"},
                {"id": "2", "tray_type": "PLA", "tray_color": "FFFFFFFF"}
            ]}]}
        });
        let report = report.as_object().unwrap();
        assert_eq!(auto_map(&p, report).unwrap(), vec![(1, Slot::Ams(1))]);

        // Missing IDs must not give an unlabelled tray priority.
        p.filaments[0].info_idx.clear();
        assert_eq!(auto_map(&p, report).unwrap(), vec![(1, Slot::Ams(0))]);
    }

    #[test]
    fn builds_studio_style_mapping() {
        let project = Project {
            filament_count: 4,
            ..Default::default()
        };
        let m = build_mapping(
            &project,
            &plate(),
            &[(1, Slot::Ams(5)), (3, Slot::External)],
            None,
        );
        assert_eq!(m.ams_mapping, "[5,-1,-1,-1]");
        let v1: Value = serde_json::from_str(&m.ams_mapping2).unwrap();
        assert_eq!(v1[0], json!({"ams_id": 1, "slot_id": 1}));
        assert_eq!(v1[1], json!({"ams_id": 255, "slot_id": 255}));
        assert_eq!(v1[2], json!({"ams_id": 254, "slot_id": 0}));
        assert!(m.use_ams);
    }
}
