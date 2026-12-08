//! Printers bound to the cloud account, and their live status.

use crate::agent::{Agent, Event};
use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Deserialize)]
pub struct Printer {
    pub dev_id: String,
    #[serde(default, alias = "dev_name")]
    pub name: String,
    #[serde(default, alias = "dev_online")]
    pub online: bool,
    #[serde(default)]
    pub print_status: String,
    #[serde(default)]
    pub dev_model_name: String,
    #[serde(default)]
    pub dev_product_name: String,
}

#[derive(Deserialize)]
struct BindList {
    #[serde(default)]
    devices: Vec<Printer>,
}

pub fn list(agent: &Agent) -> Result<Vec<Printer>> {
    let body = agent.user_print_info()?;
    let parsed: BindList = serde_json::from_str(&body)
        .map_err(|e| anyhow::anyhow!("unexpected printer list from the cloud: {e}\n{body}"))?;
    Ok(parsed.devices)
}

/// Finds a printer by serial, exact name, or unique case-insensitive name prefix.
pub fn resolve(printers: &[Printer], query: Option<&str>) -> Result<Printer> {
    if printers.is_empty() {
        bail!("no printers are bound to this account");
    }
    let Some(q) = query else {
        if printers.len() == 1 {
            return Ok(printers[0].clone());
        }
        bail!(
            "this account has {} printers; choose one with --printer (or `bambuprint config set default-printer NAME`):\n{}",
            printers.len(),
            names(printers)
        );
    };
    if let Some(p) = printers
        .iter()
        .find(|p| p.dev_id.eq_ignore_ascii_case(q) || p.name == q)
    {
        return Ok(p.clone());
    }
    let ql = q.to_lowercase();
    let matches: Vec<&Printer> = printers
        .iter()
        .filter(|p| p.name.to_lowercase().starts_with(&ql))
        .collect();
    match matches.as_slice() {
        [one] => Ok((*one).clone()),
        [] => bail!(
            "no printer matches {q:?}. Known printers:\n{}",
            names(printers)
        ),
        _ => bail!(
            "{q:?} matches several printers; be more specific:\n{}",
            names(&matches.into_iter().cloned().collect::<Vec<_>>())
        ),
    }
}

fn names(printers: &[Printer]) -> String {
    printers
        .iter()
        .map(|p| format!("  {}  ({})", p.name, p.dev_id))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Deep-merges `src` into `dst`, the way the printer's partial MQTT reports are meant to be applied.
fn merge(dst: &mut Map<String, Value>, src: &Map<String, Value>) {
    for (k, v) in src {
        match (dst.get_mut(k), v) {
            (Some(Value::Object(d)), Value::Object(s)) => merge(d, s),
            _ => {
                dst.insert(k.clone(), v.clone());
            }
        }
    }
}

/// Subscribes to the printer and returns its `print` report after a full refresh.
pub fn fetch_status(agent: &Agent, dev_id: &str, timeout: Duration) -> Result<Map<String, Value>> {
    agent.select_printer(dev_id);
    let pushall =
        r#"{"pushing":{"sequence_id":"0","command":"pushall","version":1,"push_target":1}}"#;
    let deadline = Instant::now() + timeout;
    let mut last_push = Instant::now() - Duration::from_secs(10);
    let mut report = Map::new();

    while Instant::now() < deadline {
        // Ask again every few seconds until the subscription is live and the printer answers.
        if last_push.elapsed() > Duration::from_secs(3) {
            agent.send_message(dev_id, pushall);
            last_push = Instant::now();
        }
        let Some(ev) = agent.poll(Duration::from_millis(250)) else {
            continue;
        };
        match ev {
            Event::Message { dev_id: from, json } if from == dev_id || from.ends_with(dev_id) => {
                let Ok(Value::Object(msg)) = serde_json::from_str::<Value>(&json) else {
                    continue;
                };
                if let Some(Value::Object(print)) = msg.get("print") {
                    merge(&mut report, print);
                    if report.contains_key("gcode_state")
                        && print.get("command").and_then(Value::as_str) == Some("push_status")
                    {
                        return Ok(report);
                    }
                }
            }
            Event::SubscribeFailure { topic } => {
                bail!("subscribing to the printer failed ({topic})")
            }
            _ => {}
        }
    }
    if report.contains_key("gcode_state") {
        return Ok(report);
    }
    bail!(
        "the printer did not report its status within {}s (is it online?)",
        timeout.as_secs()
    )
}

pub fn print_status(p: &Printer, report: &Map<String, Value>) {
    let s = |k: &str| report.get(k).map(display).unwrap_or_default();
    let state = s("gcode_state");
    crate::outln!("{} ({})", p.name, p.dev_id);
    crate::outln!(
        "  state:      {}",
        if state.is_empty() {
            "unknown".into()
        } else {
            state.clone()
        }
    );
    let job = s("subtask_name");
    if !job.is_empty() {
        crate::outln!("  job:        {job}");
    }
    if matches!(state.as_str(), "RUNNING" | "PAUSE" | "PREPARE" | "SLICING") {
        crate::outln!("  progress:   {}%", s("mc_percent"));
        crate::outln!(
            "  layer:      {} / {}",
            s("layer_num"),
            s("total_layer_num")
        );
        if let Some(m) = report.get("mc_remaining_time").and_then(Value::as_u64) {
            crate::outln!("  remaining:  {}h {:02}m", m / 60, m % 60);
        }
    }
    crate::outln!(
        "  nozzle:     {}°C (target {}°C)",
        s("nozzle_temper"),
        s("nozzle_target_temper")
    );
    crate::outln!(
        "  bed:        {}°C (target {}°C)",
        s("bed_temper"),
        s("bed_target_temper")
    );
    if let Some(trays) = ams_trays(report) {
        crate::outln!("  AMS:");
        for line in trays {
            crate::outln!("    {line}");
        }
    }
    if let Some(e) = report
        .get("print_error")
        .and_then(Value::as_i64)
        .filter(|e| *e != 0)
    {
        crate::outln!("  error:      0x{e:08X}");
    }
}

fn display(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => {
            if let Some(f) = n.as_f64().filter(|f| f.fract() != 0.0) {
                format!("{f:.1}")
            } else {
                n.to_string()
            }
        }
        other => other.to_string(),
    }
}

/// "slot 0 (AMS 1 #1): PLA FFFFFFFF" lines; the slot number is what `--ams` takes.
fn ams_trays(report: &Map<String, Value>) -> Option<Vec<String>> {
    let units = report.get("ams")?.get("ams")?.as_array()?;
    let mut out = Vec::new();
    for unit in units {
        let ams_id: u64 = unit
            .get("id")
            .and_then(|v| v.as_str().and_then(|s| s.parse().ok()).or(v.as_u64()))
            .unwrap_or(0);
        for tray in unit
            .get("tray")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let slot: u64 = tray
                .get("id")
                .and_then(|v| v.as_str().and_then(|s| s.parse().ok()).or(v.as_u64()))
                .unwrap_or(0);
            let kind = tray.get("tray_type").and_then(Value::as_str).unwrap_or("");
            let color = tray.get("tray_color").and_then(Value::as_str).unwrap_or("");
            let desc = if kind.is_empty() {
                "empty".to_owned()
            } else {
                format!("{kind} #{color}")
            };
            out.push(format!(
                "slot {:>2} (AMS {} tray {}): {desc}",
                ams_id * 4 + slot,
                ams_id + 1,
                slot + 1
            ));
        }
    }
    if let Some(vt) = report.get("vt_tray") {
        let kind = vt.get("tray_type").and_then(Value::as_str).unwrap_or("");
        if !kind.is_empty() {
            let color = vt.get("tray_color").and_then(Value::as_str).unwrap_or("");
            out.push(format!("ext     (external spool): {kind} #{color}"));
        }
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(id: &str, name: &str) -> Printer {
        Printer {
            dev_id: id.into(),
            name: name.into(),
            online: true,
            print_status: String::new(),
            dev_model_name: String::new(),
            dev_product_name: String::new(),
        }
    }

    #[test]
    fn resolves_printers() {
        let list = vec![
            p("01P00A000000001", "Garage X1C"),
            p("01S00A000000002", "Office P1S"),
        ];
        assert_eq!(
            resolve(&list, Some("01s00a000000002")).unwrap().name,
            "Office P1S"
        );
        assert_eq!(
            resolve(&list, Some("garage")).unwrap().dev_id,
            "01P00A000000001"
        );
        assert!(resolve(&list, None).is_err());
        assert!(resolve(&list, Some("nope")).is_err());
        assert_eq!(resolve(&list[..1], None).unwrap().name, "Garage X1C");
    }

    #[test]
    fn merges_reports() {
        let mut a = serde_json::json!({"ams": {"ams": [1]}, "x": 1})
            .as_object()
            .unwrap()
            .clone();
        let b = serde_json::json!({"ams": {"tray_now": "3"}, "x": 2})
            .as_object()
            .unwrap()
            .clone();
        merge(&mut a, &b);
        assert_eq!(a["x"], 2);
        assert_eq!(a["ams"]["tray_now"], "3");
        assert_eq!(a["ams"]["ams"][0], 1);
    }
}
