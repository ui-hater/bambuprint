#[macro_use]
mod out;
mod agent;
mod auth;
mod config;
mod ffi;
mod menu;
mod plugin;
mod presets;
mod print;
mod printers;
mod setup;
mod slice;
mod studio;
mod threemf;

use agent::Agent;
use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use config::{AmsMode, Paths, Region, Settings};
use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

/// Slice models and print them on Bambu Lab printers through Bambu Cloud.
#[derive(Parser)]
#[command(version, about, propagate_version = true)]
struct Cli {
    /// Directory holding libbambu_networking.so (default: ~/.local/share/bambuprint/plugins)
    #[arg(long, global = true, env = "BAMBUPRINT_PLUGIN_DIR", value_name = "DIR")]
    plugin_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Guided setup: region, sign-in, slicer, printer, AMS and slicing presets (numbered menus)
    Setup,
    /// Install or inspect the Bambu network plugin
    #[command(subcommand)]
    Plugin(PluginCmd),
    /// Install or inspect the Bambu Studio used for slicing
    #[command(subcommand)]
    Slicer(SlicerCmd),
    /// Sign in to Bambu Cloud (opens Firefox by default; Google/Apple accounts work)
    Login(LoginArgs),
    /// Sign out and forget the saved session
    Logout,
    /// Show the signed-in account
    Whoami,
    /// List printers bound to your account
    Printers {
        /// Print the cloud's raw JSON
        #[arg(long)]
        json: bool,
    },
    /// Show a printer's live state, temperatures and AMS trays
    Status {
        /// Printer name, name prefix or serial (default: the configured default printer)
        printer: Option<String>,
        /// Print the raw status report as JSON
        #[arg(long)]
        json: bool,
        /// Seconds to wait for the printer to answer
        #[arg(long, default_value_t = 30)]
        timeout: u64,
    },
    /// Slice models or a project into a printable .gcode.3mf with Bambu Studio
    Slice {
        /// Models (.stl, .step, .obj) or a project (.3mf)
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
        /// Output file (default: <first input>.gcode.3mf)
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Plate to slice (0 = all plates)
        #[arg(long, default_value_t = 0)]
        plate: u32,
        #[command(flatten)]
        slicing: SliceArgs,
    },
    /// Print a file on a cloud printer, slicing it first if needed
    Print(PrintArgs),
    /// View or change saved settings (`config -i` to change them from numbered menus)
    Config(ConfigArgs),
}

#[derive(Subcommand)]
enum PluginCmd {
    /// Download the network plugin from Bambu's update service
    Install {
        /// Reinstall even if the right version is present
        #[arg(long)]
        force: bool,
    },
    /// Show where the plugin is and whether it is compatible
    Status,
}

#[derive(Subcommand)]
enum SlicerCmd {
    /// Download the latest Bambu Studio AppImage and use it for slicing
    Install,
    /// Show which Bambu Studio is used and where its presets are
    Status,
}

#[derive(Args)]
struct LoginArgs {
    /// Sign in with email and password in the terminal instead of the browser
    #[arg(long)]
    password: bool,
    /// Account email (implies --password; prompted if omitted)
    #[arg(long, short)]
    email: Option<String>,
    /// Browser command for the sign-in page (default: firefox, or `config set browser`)
    #[arg(long, value_name = "CMD")]
    browser: Option<String>,
    /// Read the password from stdin instead of prompting
    #[arg(long, conflicts_with = "token")]
    password_stdin: bool,
    /// Use an existing access token instead of a password
    #[arg(long, env = "BAMBU_TOKEN", hide_env_values = true)]
    token: Option<String>,
    /// Refresh token to go with --token
    #[arg(long, requires = "token", hide_env_values = true)]
    refresh_token: Option<String>,
    /// Which Bambu cloud the account lives in (saved for later commands)
    #[arg(long, value_enum)]
    region: Option<Region>,
}

/// Options passed to Bambu Studio when a file has to be sliced.
#[derive(Args, Clone, Default)]
struct SliceArgs {
    /// Printer preset: a Bambu preset name ("Bambu Lab P1S 0.4 nozzle") or a JSON file
    /// (default for plain models: the one chosen in `setup`)
    #[arg(long, value_name = "PRESET")]
    machine: Option<String>,
    /// Process preset name ("0.20mm Standard @BBL X1C") or JSON file
    #[arg(long, value_name = "PRESET")]
    process: Option<String>,
    /// Filament preset name ("Bambu PLA Basic @BBL X1C") or JSON file; repeat per filament
    #[arg(long = "filament", value_name = "PRESET")]
    filaments: Vec<String>,
    /// Build plate to slice for: textured (PEI), cool, eng, hot, supertack
    /// (default for plain models: the one chosen in `setup`)
    #[arg(long, alias = "bed-type", value_name = "PLATE", value_parser = threemf::parse_plate)]
    plate_type: Option<&'static str>,
    /// Auto-arrange objects on the plate
    #[arg(long)]
    arrange: bool,
    /// Auto-orient objects
    #[arg(long)]
    orient: bool,
    /// Path to the Bambu Studio executable (overrides `config set slicer`)
    #[arg(long, env = "BAMBU_STUDIO", value_name = "PATH")]
    slicer: Option<String>,
    /// Extra arguments passed straight to Bambu Studio
    #[arg(long = "slicer-arg", value_name = "ARG", allow_hyphen_values = true)]
    slicer_args: Vec<String>,
}

#[derive(Args)]
struct PrintArgs {
    /// A sliced .gcode.3mf, or models / a project to slice first
    #[arg(required = true)]
    inputs: Vec<PathBuf>,
    /// Printer name, name prefix or serial (default: the configured default printer)
    #[arg(short, long, env = "BAMBUPRINT_PRINTER")]
    printer: Option<String>,
    /// Plate to print (required when the file has several sliced plates)
    #[arg(long)]
    plate: Option<u32>,
    /// Map filaments to AMS slots: "0,2,ext" in the plate's filament order, or "1:0,3:ext".
    /// Slots are AMS unit*4 + tray (0-15) or "ext". Default: match by material and colour.
    #[arg(long, value_name = "SPEC", conflicts_with = "no_ams")]
    ams: Option<String>,
    /// Feed every filament from the external spool
    #[arg(long)]
    no_ams: bool,
    /// Skip automatic bed levelling
    #[arg(long)]
    no_bed_leveling: bool,
    /// Run flow dynamics calibration
    #[arg(long)]
    flow_cali: bool,
    /// Run vibration compensation calibration
    #[arg(long)]
    vibration_cali: bool,
    /// Inspect the first layer (X1 series)
    #[arg(long)]
    layer_inspect: bool,
    /// Record a timelapse
    #[arg(long)]
    timelapse: bool,
    /// Task name shown in Bambu Handy / the printer (default: file name)
    #[arg(long)]
    name: Option<String>,
    /// Send even if the printer looks offline or busy
    #[arg(long)]
    force: bool,
    /// Show what would be sent without printing
    #[arg(long)]
    dry_run: bool,
    /// Where to write the sliced file when slicing is needed (default: next to the input)
    #[arg(short, long)]
    output: Option<PathBuf>,
    #[command(flatten)]
    slicing: SliceArgs,
}

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
struct ConfigArgs {
    /// Pick a setting from a numbered menu and change it (same as `config set` with no key)
    #[arg(short, long)]
    interactive: bool,
    #[command(subcommand)]
    cmd: Option<ConfigCmd>,
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// Print the saved settings and file locations (the default)
    Show,
    /// Set a value: region (global|china), slicer, default-printer, browser,
    /// ams-mode (auto|ask|external), machine, process, filament (comma-separated),
    /// plate (textured|cool|eng|hot|supertack).
    ///
    /// Leave out the value to choose it from a numbered list or a prompt;
    /// leave out the key too to pick the setting from a menu.
    Set {
        key: Option<String>,
        value: Option<String>,
        /// Ask for the value even if KEY is given (needs no VALUE)
        #[arg(short, long, conflicts_with = "value")]
        interactive: bool,
    },
    /// Clear a value
    Unset { key: String },
}

fn main() {
    // Before anything spawns threads (set_var and dup2 are not thread-safe).
    agent::configure_ca_bundle();
    out::init();

    let code = match run(Cli::parse()) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e:#}");
            1
        }
    };
    // The plugin's exit-time static destructors corrupt the heap (glibc aborts with
    // "corrupted double-linked list", or the process deadlocks in malloc), even in a
    // plain C++ host and even after a clean destroy_agent. All agents have been
    // destroyed by now and our output is unbuffered, so skip exit handlers entirely.
    let _ = std::io::Write::flush(&mut std::io::stdout());
    let _ = std::io::Write::flush(&mut std::io::stderr());
    unsafe { libc::_exit(code) }
}

fn run(cli: Cli) -> Result<()> {
    let paths = Paths::resolve(cli.plugin_dir.clone())?;
    let mut settings = Settings::load(&paths)?;

    match cli.command {
        Command::Setup => setup::run(&paths, &mut settings),
        Command::Slicer(SlicerCmd::Install) => studio::install(&paths, &mut settings),
        Command::Slicer(SlicerCmd::Status) => slicer_status(&paths, &settings),
        Command::Plugin(PluginCmd::Install { force }) => plugin::install(&paths, &settings, force),
        Command::Plugin(PluginCmd::Status) => plugin::status(&paths),
        Command::Login(args) => login(&paths, &mut settings, args),
        Command::Logout => logout(&paths, &settings),
        Command::Whoami => {
            let agent = logged_in_agent(&paths, &settings)?;
            crate::outln!("{} ({})", agent.user_nickname(), agent.user_name());
            crate::outln!("user id: {}", agent.user_id());
            crate::outln!("region:  {:?} ({})", settings.region, agent.host());
            Ok(())
        }
        Command::Printers { json } => {
            let agent = logged_in_agent(&paths, &settings)?;
            if json {
                crate::outln!("{}", agent.user_print_info()?);
                return Ok(());
            }
            let list = printers::list(&agent)?;
            if list.is_empty() {
                crate::outln!("No printers are bound to this account.");
                return Ok(());
            }
            let w = list.iter().map(|p| p.name.len()).max().unwrap_or(4).max(4);
            crate::outln!(
                "{:<w$}  {:<16}  {:<17}  {:<7}  STATUS",
                "NAME",
                "MODEL",
                "SERIAL",
                "ONLINE"
            );
            for p in &list {
                let model = if p.dev_product_name.is_empty() {
                    &p.dev_model_name
                } else {
                    &p.dev_product_name
                };
                let default = if settings
                    .default_printer
                    .as_deref()
                    .is_some_and(|d| d == p.name || d == p.dev_id)
                {
                    " *"
                } else {
                    ""
                };
                crate::outln!(
                    "{:<w$}  {:<16}  {:<17}  {:<7}  {}{default}",
                    p.name,
                    model,
                    p.dev_id,
                    if p.online { "yes" } else { "no" },
                    p.print_status
                );
            }
            Ok(())
        }
        Command::Status {
            printer,
            json,
            timeout,
        } => {
            let agent = logged_in_agent(&paths, &settings)?;
            let p = printers::resolve(
                &printers::list(&agent)?,
                printer.as_deref().or(settings.default_printer.as_deref()),
            )?;
            agent.ensure_server_connected(Duration::from_secs(30))?;
            let report = printers::fetch_status(&agent, &p.dev_id, Duration::from_secs(timeout))?;
            if json {
                crate::outln!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                printers::print_status(&p, &report);
            }
            Ok(())
        }
        Command::Slice {
            inputs,
            output,
            plate,
            slicing,
        } => {
            let output = output.unwrap_or_else(|| slice::default_output(&inputs[0]));
            if inputs.iter().any(|i| same_file(i, &output)) {
                bail!("the output would overwrite an input; choose another name with -o");
            }
            let out = run_slicer(&paths, &settings, &slicing, inputs, output, plate, false)?;
            let project = threemf::read(&out)?;
            crate::outln!("Wrote {}", out.display());
            for plate in project.plates.iter().filter(|p| p.has_gcode) {
                crate::outln!("  plate {}: {}", plate.index, plate_summary(plate));
            }
            Ok(())
        }
        Command::Print(args) => print_cmd(&paths, &settings, args),
        Command::Config(args) => {
            let cmd = match (args.interactive, args.cmd) {
                (true, _) => ConfigCmd::Set {
                    key: None,
                    value: None,
                    interactive: true,
                },
                (false, cmd) => cmd.unwrap_or(ConfigCmd::Show),
            };
            config_cmd(&paths, &mut settings, cmd)
        }
    }
}

fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (std::path::absolute(a), std::path::absolute(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn logged_in_agent(paths: &Paths, settings: &Settings) -> Result<Agent> {
    let agent = Agent::open(paths, settings)?;
    if !agent.is_logged_in() {
        bail!("not signed in; run `bambuprint login`");
    }
    Ok(agent)
}

fn login(paths: &Paths, settings: &mut Settings, args: LoginArgs) -> Result<()> {
    if let Some(region) = args.region {
        settings.region = region;
        settings.save(paths)?;
    }
    let agent = Agent::open(paths, settings)?;
    if let Some(token) = args.token {
        auth::activate(
            &agent,
            settings,
            &auth::token_login(token, args.refresh_token),
        )?;
    } else if args.password || args.email.is_some() || args.password_stdin {
        let email = match args.email {
            Some(e) => e,
            None => menu::ask("Email", None)?,
        };
        let password = if args.password_stdin {
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s)?;
            s.trim_end_matches(['\r', '\n']).to_owned()
        } else {
            rpassword::prompt_password("Password: ")?
        };
        let tokens = auth::password_login(settings, &email, &password)?;
        auth::activate(&agent, settings, &tokens)?;
    } else {
        let browser = args
            .browser
            .unwrap_or_else(|| settings.browser().to_owned());
        auth::browser_login(&agent, settings, &browser)?;
    }
    crate::outln!(
        "Signed in as {} ({})",
        agent.user_nickname(),
        agent.user_name()
    );
    Ok(())
}

fn logout(paths: &Paths, settings: &Settings) -> Result<()> {
    {
        let agent = Agent::open(paths, settings)?;
        if !agent.is_logged_in() {
            crate::outln!("Not signed in.");
            return Ok(());
        }
        agent.logout();
    }
    // The plugin keeps the session in its config file; remove it so the token is gone for good.
    let conf = paths.agent_dir.join("BambuNetworkEngine.conf");
    if conf.exists() {
        std::fs::remove_file(&conf).with_context(|| format!("cannot remove {}", conf.display()))?;
    }
    crate::outln!("Signed out.");
    Ok(())
}

fn run_slicer(
    paths: &Paths,
    settings: &Settings,
    args: &SliceArgs,
    inputs: Vec<PathBuf>,
    output: PathBuf,
    plate: u32,
    timelapse: bool,
) -> Result<PathBuf> {
    let slicer_path = args.slicer.as_deref().or(settings.slicer.as_deref());
    let slicer = slice::Slicer::find(slicer_path)?;
    let project = inputs.iter().any(|i| threemf::is_3mf(i));

    // Projects carry their own settings; plain models need presets (flags, else setup's defaults).
    let machine = args.machine.clone().or_else(|| {
        (!project)
            .then(|| settings.machine_preset.clone())
            .flatten()
    });
    let process = args.process.clone().or_else(|| {
        (!project)
            .then(|| settings.process_preset.clone())
            .flatten()
    });
    let filaments = if args.filaments.is_empty() && !project {
        settings.filament_presets.clone()
    } else {
        args.filaments.clone()
    };
    if !project && machine.is_none() {
        bail!(
            "no printer preset for slicing models: run `bambuprint setup` or pass --machine/--process/--filament"
        );
    }

    let mut presets: Option<presets::Presets> = None;
    let mut resolve = |value: &str, kind: &str| -> Result<PathBuf> {
        let as_file = PathBuf::from(value);
        if as_file.is_file() {
            return Ok(as_file);
        }
        if presets.is_none() {
            let mut s = settings.clone();
            s.slicer = slicer_path.map(str::to_owned);
            presets = Some(studio::ensure_presets(paths, &s).with_context(|| {
                format!("{value:?} is not a file, and presets are unavailable")
            })?);
        }
        let p = presets.as_ref().unwrap();
        match kind {
            "machine" => p.machine_path(value),
            "process" => p.process_path(value),
            _ => p.filament_path(value),
        }
    };
    let machine_name = machine.clone();
    let machine = machine.map(|m| resolve(&m, "machine")).transpose()?;
    let process = process.map(|p| resolve(&p, "process")).transpose()?;
    let filaments = filaments
        .iter()
        .map(|f| resolve(f, "filament"))
        .collect::<Result<Vec<_>>>()?;

    // The plate sets the bed temperatures, so it has to be chosen when slicing.
    let bed_type = args
        .plate_type
        .map(str::to_owned)
        .or_else(|| (!project).then(|| settings.plate_type.clone()).flatten())
        .or_else(|| {
            // Not chosen yet: the plate the printer ships with, not Studio's default Cool Plate.
            let m = machine_name.filter(|_| !project)?;
            presets.as_ref()?.default_plate(&m).map(str::to_owned)
        });

    let opts = slice::SliceOptions {
        inputs,
        output,
        plate,
        machine,
        process,
        filaments,
        // Loose models have no placement yet; put them on the plate.
        arrange: args.arrange || !project,
        orient: args.orient,
        bed_type,
        timelapse,
        extra_args: args.slicer_args.clone(),
    };
    slicer.slice(&opts)
}

fn slicer_status(paths: &Paths, settings: &Settings) -> Result<()> {
    match settings.slicer.as_deref() {
        Some(s) => crate::outln!("slicer:   {s}"),
        None => match slice::Slicer::find(None) {
            Ok(f) => crate::outln!("slicer:   {} (auto-detected)", f.describe()),
            Err(_) => crate::outln!("slicer:   none (run `bambuprint slicer install`)"),
        },
    }
    if let Some(v) = studio::installed_version(paths) {
        crate::outln!(
            "managed:  Bambu Studio {v} in {}",
            paths.studio_dir().display()
        );
    }
    if settings.slicer.is_some() {
        let p = studio::ensure_presets(paths, settings)?;
        crate::outln!(
            "presets:  {} ({} printers, {} process, {} filament presets)",
            p.dir.display(),
            p.index.machines.len(),
            p.index.processes.len(),
            p.index.filaments.len()
        );
    }
    Ok(())
}

fn plate_summary(plate: &threemf::Plate) -> String {
    let mut parts = Vec::new();
    if let Some(s) = plate.prediction_s {
        parts.push(format!("{}h {:02}m", s / 3600, (s % 3600) / 60));
    }
    if let Some(w) = &plate.weight_g {
        parts.push(format!("{w} g"));
    }
    let fil: Vec<String> = plate
        .filaments
        .iter()
        .map(|f| {
            if f.used_g.is_empty() {
                format!("#{} {} {}", f.id, f.kind, f.color)
            } else {
                format!("#{} {} {} {}g", f.id, f.kind, f.color, f.used_g)
            }
        })
        .collect();
    if !fil.is_empty() {
        parts.push(fil.join(", "));
    }
    parts.join(", ")
}

fn print_cmd(paths: &Paths, settings: &Settings, args: PrintArgs) -> Result<()> {
    // 1. Get a sliced file.
    let first = &args.inputs[0];
    let already_sliced =
        args.inputs.len() == 1 && threemf::is_3mf(first) && threemf::read(first)?.is_sliced();
    let file = if already_sliced {
        first.clone()
    } else {
        let output = args
            .output
            .clone()
            .unwrap_or_else(|| slice::default_output(first));
        if args.inputs.iter().any(|i| same_file(i, &output)) {
            bail!("the sliced output would overwrite an input; choose another name with -o");
        }
        let out = run_slicer(
            paths,
            settings,
            &args.slicing,
            args.inputs.clone(),
            output,
            args.plate.unwrap_or(0),
            args.timelapse,
        )?;
        eprintln!("Sliced to {}", out.display());
        out
    };
    let project = threemf::read(&file)?;

    // 2. Pick the plate.
    let sliced = project.sliced_plates();
    let plate_no = match args.plate {
        Some(n) => n,
        None if sliced.len() == 1 => sliced[0],
        None if sliced.is_empty() => bail!("{} contains no sliced plates", file.display()),
        None => bail!(
            "{} has several sliced plates ({sliced:?}); choose one with --plate",
            file.display()
        ),
    };
    let plate = project
        .plate(plate_no)
        .filter(|p| p.has_gcode)
        .with_context(|| {
            format!(
                "plate {plate_no} is not sliced in {} (sliced: {sliced:?})",
                file.display()
            )
        })?
        .clone();

    // 3. Find the printer.
    let agent = logged_in_agent(paths, settings)?;
    let printer = printers::resolve(
        &printers::list(&agent)?,
        args.printer
            .as_deref()
            .or(settings.default_printer.as_deref()),
    )?;
    if !printer.online && !args.force {
        bail!("{} is offline (use --force to send anyway)", printer.name);
    }
    agent.ensure_server_connected(Duration::from_secs(30))?;

    // 4. Read its live state for AMS matching and a busy check.
    let report = match printers::fetch_status(&agent, &printer.dev_id, Duration::from_secs(20)) {
        Ok(r) => Some(r),
        Err(e)
            if args.force
                || args.no_ams
                || args.ams.is_some()
                || settings.ams_mode != AmsMode::Auto
                || plate.filaments.is_empty() =>
        {
            eprintln!("warning: {e:#}");
            None
        }
        Err(e) => return Err(e.context(
            "cannot read the printer's AMS state; pass --ams or --no-ams to map filaments yourself",
        )),
    };
    if let Some(state) = report
        .as_ref()
        .and_then(|r| r.get("gcode_state"))
        .and_then(|v| v.as_str())
        && matches!(state, "RUNNING" | "PAUSE" | "PREPARE" | "SLICING")
        && !args.force
    {
        bail!(
            "{} is busy ({state}); wait for it to finish or use --force",
            printer.name
        );
    }

    // 5. Map filaments to trays.
    let pairs: Vec<(u32, print::Slot)> = if plate.filaments.is_empty() {
        Vec::new()
    } else if args.no_ams || (args.ams.is_none() && settings.ams_mode == AmsMode::External) {
        plate
            .filaments
            .iter()
            .map(|f| (f.id, print::Slot::External))
            .collect()
    } else if let Some(spec) = &args.ams {
        print::parse_ams_spec(spec, &plate)?
    } else if settings.ams_mode == AmsMode::Ask {
        print::ask_map(&plate, report.as_ref())?
    } else {
        print::auto_map(
            &plate,
            report
                .as_ref()
                .expect("status is required for auto mapping"),
        )?
    };
    let mapping = (!pairs.is_empty())
        .then(|| print::build_mapping(&project, &plate, &pairs, report.as_ref()));

    let task_name = args.name.clone().unwrap_or_else(|| {
        let n = file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let lower = n.to_ascii_lowercase();
        let trimmed = if lower.ends_with(".gcode.3mf") {
            &n[..n.len() - 10]
        } else {
            n.trim_end_matches(".3mf")
        };
        trimmed.to_owned()
    });
    let sliced_bed = plate.bed_type.clone().or_else(|| project.bed_type.clone());
    let bed_type = match args.slicing.plate_type.map(threemf::bed_type_code) {
        Some(asked) => {
            if sliced_bed.as_ref().is_some_and(|b| *b != asked) {
                eprintln!(
                    "warning: {} was sliced for {}, not {asked}; bed temperatures follow the slice",
                    file.display(),
                    sliced_bed.as_deref().unwrap_or_default()
                );
            }
            asked
        }
        None => sliced_bed.unwrap_or_else(|| "auto".into()),
    };

    crate::outln!(
        "Printing {} (plate {plate_no}) on {} [{}]",
        file.display(),
        printer.name,
        printer.dev_id
    );
    crate::outln!("  {}", plate_summary(&plate));
    crate::outln!("  bed: {bed_type}");
    for (id, slot) in &pairs {
        let f = plate.filaments.iter().find(|f| f.id == *id);
        let to = match slot {
            print::Slot::External => "external spool".to_owned(),
            print::Slot::Ams(n) if *n >= 128 => format!("AMS HT {}", n - 127),
            print::Slot::Ams(n) => format!("AMS {} tray {} (slot {n})", n / 4 + 1, n % 4 + 1),
        };
        crate::outln!(
            "  filament #{id} {} -> {to}",
            f.map(|f| format!("{} {}", f.kind, f.color))
                .unwrap_or_default()
        );
    }
    if args.dry_run {
        if let Some(m) = &mapping {
            crate::outln!("  ams_mapping:  {}", m.ams_mapping);
            crate::outln!("  ams_mapping2: {}", m.ams_mapping2);
        }
        crate::outln!("Dry run: nothing was sent.");
        return Ok(());
    }

    let req = print::PrintRequest {
        file: &file,
        printer: &printer,
        plate: plate_no,
        task_name,
        bed_type,
        mapping,
        use_ams_without_mapping: !args.no_ams,
        bed_leveling: !args.no_bed_leveling,
        flow_cali: args.flow_cali,
        vibration_cali: args.vibration_cali,
        layer_inspect: args.layer_inspect,
        timelapse: args.timelapse,
    };
    print::send(&agent, &req)?;
    crate::outln!("Print started on {}.", printer.name);
    Ok(())
}

fn config_cmd(paths: &Paths, settings: &mut Settings, cmd: ConfigCmd) -> Result<()> {
    match cmd {
        ConfigCmd::Show => {
            crate::outln!("region:          {:?}", settings.region);
            crate::outln!(
                "slicer:          {}",
                settings.slicer.as_deref().unwrap_or("(auto-detect)")
            );
            crate::outln!(
                "default-printer: {}",
                settings.default_printer.as_deref().unwrap_or("(none)")
            );
            crate::outln!("browser:         {}", settings.browser());
            crate::outln!("ams-mode:        {:?}", settings.ams_mode);
            crate::outln!(
                "machine:         {}",
                settings.machine_preset.as_deref().unwrap_or("(none)")
            );
            crate::outln!(
                "process:         {}",
                settings.process_preset.as_deref().unwrap_or("(none)")
            );
            crate::outln!(
                "filament:        {}",
                if settings.filament_presets.is_empty() {
                    "(none)".into()
                } else {
                    settings.filament_presets.join(", ")
                }
            );
            crate::outln!(
                "plate:           {}",
                settings
                    .plate_type
                    .as_deref()
                    .unwrap_or("(printer default)")
            );
            crate::outln!("settings file:   {}", paths.settings_file().display());
            crate::outln!("plugin dir:      {}", paths.plugin_dir.display());
            crate::outln!("session dir:     {}", paths.agent_dir.display());
            return Ok(());
        }
        ConfigCmd::Set { key: None, .. } => return setup::edit_menu(paths, settings),
        ConfigCmd::Set {
            key: Some(key),
            value: None,
            ..
        } => {
            setup::edit_key(paths, settings, &key)?;
            let key = setup::canonical_key(&key).unwrap_or_default();
            crate::outln!("Saved: {key} = {}", setup::current_value(settings, key));
            return Ok(());
        }
        ConfigCmd::Set {
            key: Some(key),
            value: Some(value),
            ..
        } => match key.as_str() {
            "region" => {
                settings.region = match value.to_lowercase().as_str() {
                    "global" | "us" => Region::Global,
                    "china" | "cn" => Region::China,
                    _ => bail!("region must be `global` or `china`"),
                }
            }
            "slicer" => settings.slicer = Some(value),
            "default-printer" | "printer" => settings.default_printer = Some(value),
            "browser" => settings.browser = Some(value),
            "ams-mode" | "ams" => {
                settings.ams_mode = match value.to_lowercase().as_str() {
                    "auto" => AmsMode::Auto,
                    "ask" => AmsMode::Ask,
                    "external" | "ext" => AmsMode::External,
                    _ => bail!("ams-mode must be auto, ask or external"),
                }
            }
            "plate" | "plate-type" | "bed-type" => {
                settings.plate_type = Some(threemf::parse_plate(&value)?.to_owned())
            }
            "machine" => settings.machine_preset = Some(value),
            "process" => settings.process_preset = Some(value),
            "filament" | "filaments" => {
                settings.filament_presets = value
                    .split(',')
                    .map(|v| v.trim().to_owned())
                    .filter(|v| !v.is_empty())
                    .collect()
            }
            _ => bail!("unknown setting {key:?} (see `bambuprint config set --help`)"),
        },
        ConfigCmd::Unset { key } => match key.as_str() {
            "slicer" => settings.slicer = None,
            "default-printer" | "printer" => settings.default_printer = None,
            "region" => settings.region = Region::Global,
            "browser" => settings.browser = None,
            "ams-mode" | "ams" => settings.ams_mode = AmsMode::Auto,
            "machine" => settings.machine_preset = None,
            "process" => settings.process_preset = None,
            "filament" | "filaments" => settings.filament_presets.clear(),
            "plate" | "plate-type" | "bed-type" => settings.plate_type = None,
            _ => bail!("unknown setting {key:?} (see `bambuprint config set --help`)"),
        },
    }
    settings.save(paths)?;
    crate::outln!("Saved.");
    Ok(())
}
