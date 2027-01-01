//! `monitor-inputs --check`: tests the requirements without changing anything.

use crate::{layout::arrange, run, screens};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

fn in_path(command: &str) -> Option<PathBuf> {
    let usable = |p: &PathBuf| p.is_file() && accessible(p, libc::X_OK);
    env::split_paths(&env::var_os("PATH")?).map(|d| d.join(command)).find(usable)
}

fn accessible(path: &Path, mode: libc::c_int) -> bool {
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: the path is a valid C string for the length of the call.
    std::ffi::CString::new(path.as_os_str().as_bytes()).is_ok_and(|p| unsafe { libc::access(p.as_ptr(), mode) } == 0)
}

fn i2c_access() -> bool {
    let buses = fs::read_dir("/dev").into_iter().flatten().flatten().map(|e| e.path());
    let mut buses = buses.filter(|p| p.to_string_lossy().starts_with("/dev/i2c-"));
    buses.any(|p| accessible(&p, libc::R_OK | libc::W_OK))
}

/// Why no monitor can be found, if something is missing on this computer.
pub fn problem() -> Option<&'static str> {
    if in_path("ddcutil").is_none() {
        return Some("The ddcutil command is not installed (ddcui alone is not enough)");
    }
    (!i2c_access()).then_some("No access to /dev/i2c-*: see \"You need\" in the README")
}

/// Reports anything that would stop the plugin from working.
pub fn check() -> bool {
    if in_path("ddcutil").is_none() {
        println!("FAIL  ddcutil is not installed");
        return false;
    }
    println!("ok    ddcutil");
    let access = i2c_access();
    if !access {
        println!("FAIL  no access to /dev/i2c-*: load i2c-dev and join the i2c group (see README)");
    }
    let variable = |n| env::var(n).unwrap_or_else(|_| "?".into());
    let desktop = format!("{}, {}", variable("XDG_CURRENT_DESKTOP"), variable("XDG_SESSION_TYPE"));
    match screens::screens() {
        (Some(source), found) => {
            let places: Vec<_> = arrange(&found)
                .into_iter()
                .map(|(name, place)| format!("{name} = {}", if place.is_empty() { "only screen" } else { &place }))
                .collect();
            println!("ok    locations from {source} ({desktop}): {}", places.join(", "));
        }
        _ => println!("note  no screen locations ({desktop}); keys will show connector names instead"),
    }
    let (_, text) = run(&["ddcutil", "detect", "--terse"]);
    let count = text.lines().filter(|l| l.starts_with("Display ")).count();
    println!("{}  ddcutil found {count} controllable monitor(s)", if count > 0 { "ok  " } else { "FAIL" });
    access && count > 0
}
