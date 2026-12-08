//! `bambuprint setup`: a guided, numbered-menu configuration.

use crate::agent::Agent;
use crate::config::{AmsMode, Paths, Region, Settings};
use crate::menu::{ask, choose};
use crate::presets::Presets;
use crate::printers::{self, Printer};
use crate::{auth, plugin, print, slice, studio};
use anyhow::Result;
use std::time::Duration;

pub fn run(paths: &Paths, settings: &mut Settings) -> Result<()> {
    eprintln!("bambuprint setup — answer each question with a number; Enter keeps the default.");

    // 1. Region
    let regions = ["Global (bambulab.com)", "China (bambulab.cn)"];
    let current = if settings.region == Region::China {
        1
    } else {
        0
    };
    settings.region = if choose(
        "Where is your Bambu Lab account registered?",
        &regions,
        Some(current),
    )? == 1
    {
        Region::China
    } else {
        Region::Global
    };
    settings.save(paths)?;

    // 2. Network plugin
    let plugin_ok = crate::agent::load_plugin(&paths.plugin_library())
        .is_ok_and(|v| crate::agent::compatible(&v));
    if !plugin_ok {
        eprintln!("\nThe Bambu network plugin is needed to talk to the cloud.");
        plugin::install(paths, settings, false)?;
    }

    // 3. Slicer
    choose_slicer(paths, settings)?;

    // 4. Sign in
    let agent = Agent::open(paths, settings)?;
    sign_in(&agent, settings)?;
    if !agent.is_logged_in() {
        settings.save(paths)?;
        eprintln!(
            "\nNot signed in; skipping printer questions. Run `bambuprint setup` again later."
        );
        return Ok(());
    }

    // 5. Printer
    let printer = choose_printer(&agent, settings)?;
    settings.save(paths)?;

    // 6. AMS behaviour
    let modes = [
        "Automatic: match each filament to a tray with the same material and closest colour (recommended)",
        "Ask me every time (pick trays from a numbered list)",
        "Always print from the external spool",
    ];
    let current = match settings.ams_mode {
        AmsMode::Auto => 0,
        AmsMode::Ask => 1,
        AmsMode::External => 2,
    };
    settings.ams_mode = match choose(
        "How should filaments be assigned to AMS trays when printing?",
        &modes,
        Some(current),
    )? {
        0 => AmsMode::Auto,
        1 => AmsMode::Ask,
        _ => AmsMode::External,
    };
    settings.save(paths)?;

    // 7. Slicing presets for plain models
    if settings.slicer.is_some() {
        match studio::ensure_presets(paths, settings) {
            Ok(presets) => choose_presets(&agent, &presets, printer.as_ref(), settings)?,
            Err(e) => eprintln!("\nSkipping slicing presets: {e:#}"),
        }
    }
    settings.save(paths)?;

    eprintln!("\nAll set. Saved to {}", paths.settings_file().display());
    summary(settings);
    Ok(())
}

fn choose_slicer(paths: &Paths, settings: &mut Settings) -> Result<()> {
    enum Opt {
        Keep,
        Download,
        Use(String),
        Enter,
        Skip,
    }
    let mut opts: Vec<(Opt, String)> = Vec::new();
    let managed = studio::installed_version(paths);
    let configured = settings
        .slicer
        .clone()
        .filter(|s| std::path::Path::new(s).exists());
    if let Some(c) = &configured {
        let label = match &managed {
            Some(v) if c.starts_with(&*paths.studio_dir().to_string_lossy()) => {
                format!("Keep Bambu Studio {v} (installed by bambuprint)")
            }
            _ => format!("Keep {c}"),
        };
        opts.push((Opt::Keep, label));
    }
    opts.push((
        Opt::Download,
        if managed.is_some() {
            "Download the latest Bambu Studio AppImage (update)".into()
        } else {
            "Download the Bambu Studio AppImage (recommended, ~180 MB)".into()
        },
    ));
    if configured.is_none()
        && let Some(found) = slice::Slicer::find(None)
            .ok()
            .and_then(|f| f.path().map(str::to_owned))
    {
        opts.push((
            Opt::Use(found.clone()),
            format!("Use the installed {found}"),
        ));
    }
    opts.push((
        Opt::Enter,
        "Enter the path to a bambu-studio executable or AppImage".into(),
    ));
    opts.push((
        Opt::Skip,
        "Skip (only print files that are already sliced)".into(),
    ));

    let labels: Vec<&str> = opts.iter().map(|(_, l)| l.as_str()).collect();
    let i = choose(
        "Bambu Studio is used to slice models. Which one should bambuprint use?",
        &labels,
        Some(0),
    )?;
    match &opts[i].0 {
        Opt::Keep | Opt::Skip => {}
        Opt::Download => studio::install(paths, settings)?,
        Opt::Use(p) => settings.slicer = Some(p.clone()),
        Opt::Enter => settings.slicer = Some(ask("Path to bambu-studio", None)?),
    }
    settings.save(paths)?;
    Ok(())
}

fn sign_in(agent: &Agent, settings: &Settings) -> Result<()> {
    if agent.is_logged_in() {
        let who = format!("{} ({})", agent.user_nickname(), agent.user_name());
        let opts = [
            format!("Keep using {who}"),
            "Sign in with a different account".into(),
        ];
        if choose(&format!("You are signed in as {who}."), &opts, Some(0))? == 0 {
            return Ok(());
        }
        agent.logout();
    }
    let browser = settings.browser();
    let opts = [
        format!("In {browser} — works with Google, Apple and email accounts (recommended)"),
        "Email and password here in the terminal".into(),
        "Skip for now".into(),
    ];
    loop {
        let result = match choose("How do you want to sign in to Bambu Lab?", &opts, Some(0))? {
            0 => auth::browser_login(agent, settings, browser),
            1 => {
                let email = ask("Email", None)?;
                let password = rpassword::prompt_password("Password: ")?;
                auth::password_login(settings, &email, &password)
                    .and_then(|t| auth::activate(agent, settings, &t))
            }
            _ => return Ok(()),
        };
        match result {
            Ok(()) => {
                eprintln!(
                    "Signed in as {} ({}).",
                    agent.user_nickname(),
                    agent.user_name()
                );
                return Ok(());
            }
            Err(e) => eprintln!("Sign-in failed: {e:#}"),
        }
    }
}

fn choose_printer(agent: &Agent, settings: &mut Settings) -> Result<Option<Printer>> {
    let list = match printers::list(agent) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("\nCould not list your printers: {e:#}");
            return Ok(None);
        }
    };
    if list.is_empty() {
        eprintln!(
            "\nNo printers are bound to this account. Bind one in Bambu Handy or Bambu Studio, then rerun setup."
        );
        return Ok(None);
    }
    let labels: Vec<String> = list
        .iter()
        .map(|p| {
            let model = if p.dev_product_name.is_empty() {
                &p.dev_model_name
            } else {
                &p.dev_product_name
            };
            format!(
                "{} — {model}, {} ({})",
                p.name,
                if p.online { "online" } else { "offline" },
                p.dev_id
            )
        })
        .collect();
    let current = settings
        .default_printer
        .as_deref()
        .and_then(|d| list.iter().position(|p| p.name == d || p.dev_id == d))
        .or(Some(0));
    let i = choose(
        "Which printer should bambuprint print to by default?",
        &labels,
        current,
    )?;
    settings.default_printer = Some(list[i].dev_id.clone());
    Ok(Some(list[i].clone()))
}

fn choose_presets(
    agent: &Agent,
    presets: &Presets,
    printer: Option<&Printer>,
    settings: &mut Settings,
) -> Result<()> {
    eprintln!("\nNext: the settings used when you slice plain models (STL, STEP, OBJ).");
    eprintln!("Projects (.3mf) keep the settings saved inside them.");

    // Printer model: from the cloud's model code when we know the printer.
    let known = printer.and_then(|p| presets.model_for_id(&p.dev_model_name));
    let model = match known {
        Some(m) => {
            eprintln!("Printer model: {}", m.name);
            m.clone()
        }
        None => {
            let names: Vec<&str> = presets
                .index
                .models
                .iter()
                .map(|m| m.name.as_str())
                .collect();
            let current = settings
                .machine_preset
                .as_deref()
                .and_then(|mp| names.iter().position(|n| mp.starts_with(&format!("{n} "))));
            let i = choose("Which printer model do you have?", &names, current)?;
            presets.index.models[i].clone()
        }
    };

    let mut nozzles = model.nozzles.clone();
    nozzles.sort();
    nozzles.retain(|n| presets.machine(&model.name, n).is_some());
    let current_nozzle = settings
        .machine_preset
        .as_deref()
        .and_then(|mp| {
            nozzles
                .iter()
                .position(|n| mp == format!("{} {n} nozzle", model.name))
        })
        .or_else(|| nozzles.iter().position(|n| n == "0.4"));
    let labels: Vec<String> = nozzles.iter().map(|n| format!("{n} mm")).collect();
    let nozzle = &nozzles[choose("Which nozzle is installed?", &labels, current_nozzle)?];
    let machine = presets
        .machine(&model.name, nozzle)
        .expect("filtered above")
        .clone();
    settings.machine_preset = Some(machine.name.clone());

    // Build plate: it sets the bed temperature, so it is chosen at slicing time.
    let plates = crate::threemf::PLATES;
    let current = settings
        .plate_type
        .as_deref()
        .or(presets.default_plate(&machine.name))
        .and_then(|p| plates.iter().position(|(n, _)| *n == p))
        .or(Some(0));
    let labels: Vec<&str> = plates.iter().map(|(n, _)| *n).collect();
    let i = choose("Which build plate is on the printer?", &labels, current)?;
    settings.plate_type = Some(plates[i].0.to_owned());

    // Process (layer height / quality)
    let mut processes: Vec<&str> = presets
        .processes_for(&machine.name)
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    processes.sort();
    let current = settings
        .process_preset
        .as_deref()
        .and_then(|p| processes.iter().position(|n| *n == p))
        .or_else(|| processes.iter().position(|n| *n == machine.default_process));
    if !processes.is_empty() {
        let labels: Vec<String> = processes.iter().map(|p| short(p)).collect();
        let i = choose("Default print quality (layer height):", &labels, current)?;
        settings.process_preset = Some(processes[i].to_owned());
    }

    // Filament
    let filaments = presets.filaments_for(&machine.name);
    let mut options: Vec<(String, String)> = Vec::new(); // (preset name, label)
    if let Some(p) = printer.filter(|p| p.online) {
        eprintln!("\nReading what is loaded in {} ...", p.name);
        let loaded = agent
            .ensure_server_connected(Duration::from_secs(20))
            .and_then(|_| printers::fetch_status(agent, &p.dev_id, Duration::from_secs(20)));
        match loaded {
            Ok(report) => {
                for t in print::trays(&report) {
                    if let Some(f) = presets.filament_for_tray(&machine.name, &t.info_idx) {
                        options.push((
                            f.name.clone(),
                            format!("{} — loaded in {}", short(&f.name), t.slot.describe()),
                        ));
                    }
                }
            }
            Err(e) => eprintln!("(could not read the AMS: {e:#})"),
        }
    }
    options.push((String::new(), "Pick a filament from the list".into()));
    let labels: Vec<&str> = options.iter().map(|(_, l)| l.as_str()).collect();
    let i = choose(
        "Which filament should plain models be sliced for?",
        &labels,
        Some(0),
    )?;
    let chosen = if options[i].0.is_empty() {
        let mut types: Vec<&str> = filaments
            .iter()
            .map(|f| f.filament_type.as_str())
            .filter(|t| !t.is_empty())
            .collect();
        types.sort();
        types.dedup();
        let t = choose("Material:", &types, types.iter().position(|t| *t == "PLA"))?;
        let mut of_type: Vec<&str> = filaments
            .iter()
            .filter(|f| f.filament_type == types[t])
            .map(|f| f.name.as_str())
            .collect();
        // One entry per filament: when several variants share a name, prefer the one made
        // for this exact printer and nozzle (e.g. "... @BBL P1S 0.4 nozzle").
        let specific = |n: &str| {
            n.ends_with(&format!("{} nozzle", nozzle))
                && n.contains(model.name.trim_start_matches("Bambu Lab "))
        };
        of_type.sort_by_key(|n| {
            (
                !n.starts_with("Bambu"),
                short(n),
                !specific(n),
                n.to_string(),
            )
        });
        of_type.dedup_by_key(|n| short(n));
        let labels: Vec<String> = of_type.iter().map(|n| short(n)).collect();
        let default = of_type
            .iter()
            .position(|n| n.starts_with(&format!("Bambu {} Basic", types[t])))
            .or(Some(0));
        of_type[choose("Filament:", &labels, default)?].to_owned()
    } else {
        options[i].0.clone()
    };
    settings.filament_presets = vec![chosen];
    Ok(())
}

/// "Bambu PLA Basic @BBL X1C" -> "Bambu PLA Basic".
fn short(name: &str) -> String {
    name.split(" @").next().unwrap_or(name).to_owned()
}

fn summary(s: &Settings) {
    let or_none = |o: &Option<String>| o.clone().unwrap_or_else(|| "(none)".into());
    eprintln!("  region:    {:?}", s.region);
    eprintln!("  slicer:    {}", or_none(&s.slicer));
    eprintln!("  printer:   {}", or_none(&s.default_printer));
    eprintln!("  AMS:       {:?}", s.ams_mode);
    eprintln!("  machine:   {}", or_none(&s.machine_preset));
    eprintln!("  plate:     {}", or_none(&s.plate_type));
    eprintln!("  quality:   {}", or_none(&s.process_preset));
    eprintln!(
        "  filament:  {}",
        if s.filament_presets.is_empty() {
            "(none)".into()
        } else {
            s.filament_presets.join(", ")
        }
    );
    eprintln!("\nTry: bambuprint print model.stl --dry-run");
}
