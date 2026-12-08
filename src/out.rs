//! Keeps stdout for bambuprint's own output.
//!
//! The network plugin prints debug chatter (e.g. "use_count = 4") straight to file
//! descriptor 1, which would corrupt output meant for scripts such as `status --json`.
//! At startup we keep a duplicate of the real stdout for ourselves and point fd 1 at
//! stderr, so anything else writing to stdout ends up on stderr.

use std::fs::File;
use std::io::Write;
use std::os::fd::{AsFd, FromRawFd};
use std::sync::{Mutex, OnceLock};

static OUT: OnceLock<Mutex<File>> = OnceLock::new();

/// Must run before any other thread starts.
pub fn init() {
    let Ok(saved) = std::io::stdout().as_fd().try_clone_to_owned() else {
        return;
    };
    // SAFETY: plain dup2 on valid descriptors; no other threads exist yet.
    if unsafe { libc::dup2(2, 1) } < 0 {
        return;
    }
    let file = unsafe { File::from_raw_fd(std::os::fd::IntoRawFd::into_raw_fd(saved)) };
    let _ = OUT.set(Mutex::new(file));
}

pub fn write_line(args: std::fmt::Arguments) {
    match OUT.get() {
        Some(f) => {
            let mut f = f.lock().unwrap_or_else(|e| e.into_inner());
            let _ = writeln!(f, "{args}");
        }
        None => println!("{args}"),
    }
}

/// `println!` for bambuprint's real output (see module docs).
#[macro_export]
macro_rules! outln {
    () => { $crate::out::write_line(format_args!("")) };
    ($($arg:tt)*) => { $crate::out::write_line(format_args!($($arg)*)) };
}
