//! Slicing through Bambu Studio's command-line mode.
//!
//! The network plugin only talks to the cloud; it cannot slice. Bambu Studio
//! has a headless CLI that loads a project or models plus optional preset
//! JSON files and writes a sliced `.gcode.3mf`, which is what the printer runs.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Default)]
pub struct SliceOptions {
    pub inputs: Vec<PathBuf>,
    pub output: PathBuf,
    /// 0 = all plates.
    pub plate: u32,
    pub machine: Option<PathBuf>,
    pub process: Option<PathBuf>,
    pub filaments: Vec<PathBuf>,
    pub arrange: bool,
    pub orient: bool,
    pub bed_type: Option<String>,
    pub timelapse: bool,
    pub extra_args: Vec<String>,
}

/// How to launch Bambu Studio.
pub struct Slicer {
    program: String,
    prefix: Vec<String>,
}

impl Slicer {
    /// Uses `configured` if set, else looks for a native install, then the Flatpak.
    pub fn find(configured: Option<&str>) -> Result<Slicer> {
        if let Some(p) = configured.filter(|p| !p.is_empty()) {
            return Ok(Slicer {
                program: p.to_owned(),
                prefix: vec![],
            });
        }
        for name in ["bambu-studio", "BambuStudio", "bambustudio"] {
            if let Some(path) = which(name) {
                return Ok(Slicer {
                    program: path.to_string_lossy().into_owned(),
                    prefix: vec![],
                });
            }
        }
        for path in [
            "/opt/bambu-studio/bin/bambu-studio",
            "/opt/BambuStudio/bin/bambu-studio",
            "/usr/share/bambu-studio/bin/bambu-studio",
        ] {
            if Path::new(path).exists() {
                return Ok(Slicer {
                    program: path.into(),
                    prefix: vec![],
                });
            }
        }
        if which("flatpak").is_some()
            && Command::new("flatpak")
                .args(["info", "com.bambulab.BambuStudio"])
                .output()
                .is_ok_and(|o| o.status.success())
        {
            return Ok(Slicer {
                program: "flatpak".into(),
                prefix: vec![
                    "run".into(),
                    "--command=bambu-studio".into(),
                    "com.bambulab.BambuStudio".into(),
                ],
            });
        }
        bail!(
            "Bambu Studio was not found. Install it, then point bambuprint at it with\n  bambuprint config set slicer /path/to/bambu-studio\n(an AppImage path works too), or pass --slicer."
        )
    }

    /// The executable path, unless it runs through a wrapper such as Flatpak.
    pub fn path(&self) -> Option<&str> {
        self.prefix.is_empty().then_some(self.program.as_str())
    }

    pub fn describe(&self) -> String {
        std::iter::once(self.program.as_str())
            .chain(self.prefix.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn slice(&self, opts: &SliceOptions) -> Result<PathBuf> {
        if opts.inputs.is_empty() {
            bail!("nothing to slice");
        }
        let output = absolute(&opts.output)?;
        let final_dir = output
            .parent()
            .context("output path has no directory")?
            .to_path_buf();
        std::fs::create_dir_all(&final_dir)?;
        let file_name = output
            .file_name()
            .context("output path has no file name")?
            .to_string_lossy()
            .into_owned();
        // Studio also drops loose plate_N.gcode and result.json files into --outputdir,
        // so slice into a scratch folder next to the target and keep only the 3MF.
        let out_dir = final_dir.join(format!(".bambuprint-slice-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out_dir);
        std::fs::create_dir_all(&out_dir)?;
        let result_json = out_dir.join("result.json");
        let produced = out_dir.join(&file_name);

        let mut cmd = Command::new(&self.program);
        cmd.args(&self.prefix);
        let mut settings = Vec::new();
        if let Some(m) = &opts.machine {
            settings.push(absolute(m)?);
        }
        if let Some(p) = &opts.process {
            settings.push(absolute(p)?);
        }
        if !settings.is_empty() {
            cmd.arg("--load-settings").arg(join_paths(&settings));
        }
        if !opts.filaments.is_empty() {
            let f: Vec<PathBuf> = opts
                .filaments
                .iter()
                .map(|p| absolute(p))
                .collect::<Result<_>>()?;
            cmd.arg("--load-filaments").arg(join_paths(&f));
        }
        if opts.arrange {
            cmd.args(["--arrange", "1"]);
        }
        if opts.orient {
            cmd.args(["--orient", "1"]);
        }
        if let Some(bed) = &opts.bed_type {
            cmd.arg("--curr-bed-type").arg(bed);
        }
        if opts.timelapse {
            cmd.args(["--enable-timelapse"]);
        }
        cmd.arg("--allow-newer-file"); // boolean switch: takes no value
        cmd.arg("--slice").arg(opts.plate.to_string());
        cmd.arg("--outputdir").arg(&out_dir);
        cmd.arg("--export-3mf").arg(&file_name);
        cmd.args(&opts.extra_args);
        for input in &opts.inputs {
            cmd.arg(absolute(input)?);
        }

        eprintln!("Slicing with {} ...", self.describe());
        let out = cmd
            .output()
            .with_context(|| format!("cannot run {}", self.describe()));
        let result: Option<Value> = std::fs::read_to_string(&result_json)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok());
        let made = produced.exists();
        let code = result
            .as_ref()
            .and_then(|r| r.get("return_code"))
            .and_then(Value::as_i64);
        let ok = matches!(&out, Ok(o) if o.status.success()) && code.is_none_or(|c| c == 0) && made;
        let moved = if ok {
            std::fs::rename(&produced, &output).map_err(anyhow::Error::from)
        } else {
            Ok(())
        };
        let _ = std::fs::remove_dir_all(&out_dir);
        let out = out?;
        moved.with_context(|| format!("cannot move the sliced file to {}", output.display()))?;

        if !ok {
            let mut msg = format!("slicing failed ({})", out.status);
            if let Some(err) = result
                .as_ref()
                .and_then(|r| r.get("error_string"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                msg.push_str(&format!(": {err}"));
            }
            let log = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            let tail: Vec<&str> = log
                .lines()
                .filter(|l| !l.trim().is_empty())
                .rev()
                .take(15)
                .collect();
            if !tail.is_empty() {
                msg.push_str("\n--- slicer output (last lines) ---\n");
                msg.push_str(&tail.into_iter().rev().collect::<Vec<_>>().join("\n"));
            }
            bail!(msg);
        }
        Ok(output)
    }
}

fn join_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(";")
}

fn absolute(p: &Path) -> Result<PathBuf> {
    std::path::absolute(p).with_context(|| format!("bad path {}", p.display()))
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

/// Default output name: `model.stl` -> `model.gcode.3mf` next to the input.
pub fn default_output(input: &Path) -> PathBuf {
    let name = input
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "output".into());
    let lower = name.to_ascii_lowercase();
    let stem = if lower.ends_with(".gcode.3mf") {
        &name[..name.len() - ".gcode.3mf".len()]
    } else {
        name.rsplit_once('.').map(|(s, _)| s).unwrap_or(&name)
    };
    input.with_file_name(format!("{stem}.gcode.3mf"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_names() {
        assert_eq!(
            default_output(Path::new("/a/cube.stl")),
            PathBuf::from("/a/cube.gcode.3mf")
        );
        assert_eq!(
            default_output(Path::new("proj.3mf")),
            PathBuf::from("proj.gcode.3mf")
        );
        assert_eq!(
            default_output(Path::new("x.gcode.3mf")),
            PathBuf::from("x.gcode.3mf")
        );
    }
}
