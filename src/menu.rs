//! Numbered menus on the terminal: "enter a number".

use anyhow::{Result, bail};
use std::io::{BufRead, Write};

fn read_line() -> Result<String> {
    let mut line = String::new();
    if std::io::stdin().lock().read_line(&mut line)? == 0 {
        bail!("no answer (input closed)");
    }
    Ok(line.trim().to_owned())
}

/// Shows `options` numbered from 1 and returns the chosen index (0-based).
/// Pressing Enter picks `default` when there is one.
pub fn choose<S: AsRef<str>>(title: &str, options: &[S], default: Option<usize>) -> Result<usize> {
    if options.is_empty() {
        bail!("nothing to choose from for: {title}");
    }
    let default = default.filter(|d| *d < options.len());
    let mut err = std::io::stderr();
    writeln!(err, "\n{title}")?;
    let width = options.len().to_string().len();
    for (i, opt) in options.iter().enumerate() {
        let mark = if Some(i) == default {
            "  (default)"
        } else {
            ""
        };
        writeln!(err, "  {:>width$}) {}{mark}", i + 1, opt.as_ref())?;
    }
    loop {
        match default {
            Some(d) => write!(err, "Enter a number [{}]: ", d + 1)?,
            None => write!(err, "Enter a number: ")?,
        }
        err.flush()?;
        let answer = read_line()?;
        if answer.is_empty() {
            if let Some(d) = default {
                return Ok(d);
            }
            continue;
        }
        match answer.parse::<usize>() {
            Ok(n) if (1..=options.len()).contains(&n) => return Ok(n - 1),
            _ => writeln!(err, "Please enter a number from 1 to {}.", options.len())?,
        }
    }
}

/// Free-text question; Enter keeps `default`.
pub fn ask(prompt: &str, default: Option<&str>) -> Result<String> {
    let mut err = std::io::stderr();
    loop {
        match default {
            Some(d) if !d.is_empty() => write!(err, "{prompt} [{d}]: ")?,
            _ => write!(err, "{prompt}: ")?,
        }
        err.flush()?;
        let answer = read_line()?;
        if !answer.is_empty() {
            return Ok(answer);
        }
        if let Some(d) = default.filter(|d| !d.is_empty()) {
            return Ok(d.to_owned());
        }
    }
}
