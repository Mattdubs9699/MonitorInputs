//! Turns "Monitors" keys into Ballista folders with every monitor's keys inside.
//!
//! The plugin runs this on the key's first press, as a separate process:
//! Ballista only reads its profiles at startup and rewrites them while running,
//! so it has to be restarted.

use crate::{PLUGIN, detached, layout::arrange, run, screens};
use serde_json::{Map, Value, json};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread::sleep,
    time::Duration,
};

/// A problem to show on the key, as "line 1|line 2".
type Outcome = Result<(), String>;

fn data() -> PathBuf {
    let base = env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()).map(PathBuf::from);
    base.unwrap_or_else(|| home().join(".local/share")).join("ballista")
}

fn home() -> PathBuf {
    env::var_os("HOME").unwrap_or_else(|| "/".into()).into()
}

/// Key columns and rows; the Pedal has no screens.
fn grid(device: &str) -> Option<(usize, usize)> {
    Some(match device {
        "StreamDeckXL" => (8, 4),
        "StreamDeckPlusXL" => (9, 4),
        "StreamDeckMK2" | "StreamDeckOriginal" => (5, 3),
        "StreamDeckPlus" | "StreamDeckNeo" => (4, 2),
        "StreamDeckMini" => (3, 2),
        "StreamDeckStudio" => (16, 2),
        _ => return None,
    })
}

fn uuid() -> String {
    fs::read_to_string("/proc/sys/kernel/random/uuid").unwrap_or_default().trim().to_string()
}

fn key(plugin: (&str, &str), action: &str, name: &str, settings: Value, look: Value) -> Value {
    let mut appearance = json!({
        "title": "", "show_title": true, "font_family": "Cantarell", "font_size": 11,
        "text_color": "#ffffff", "bg_color": "#000000", "vertical_align": "Bottom",
        "icon_path": null, "icon_scale": 100, "top_label": null, "center_label": null,
        "bottom_label": null, "custom_title_override": false, "custom_icon_override": false,
    });
    if let (Some(a), Value::Object(look)) = (appearance.as_object_mut(), look) {
        a.extend(look);
    }
    json!({
        "uuid": uuid(), "plugin_id": plugin.0, "plugin_name": plugin.1,
        "action_id": action, "action_name": name, "states": [appearance.clone()],
        "appearance": appearance, "current_state": 0, "parameters": {}, "raw_settings": settings,
    })
}

/// The keys of a new folder: Back and Rescan, then a column per monitor. The
/// rest are blank, so that the whole page has the same black background.
fn folder_keys((cols, rows): (usize, usize), assets: &Path) -> Map<String, Value> {
    let ours = |role: &str, name: &str| key((PLUGIN, "Monitor Inputs"), &format!("{PLUGIN}::{role}"), name, json!({}), json!({}));
    // Ballista draws its own Back key on grey; a full-size picture covers that.
    let back = json!({"title": "Back", "icon_path": assets.join("back.png").to_string_lossy(),
                      "custom_icon_override": true});
    let mut keys = Map::new();
    keys.insert("0".into(), key(CORE, "ballista.folder_back", "Back", json!({}), back));
    keys.insert(cols.to_string(), ours("Rescan", "Rescan"));
    for col in 1..cols {
        keys.insert(col.to_string(), ours("Name", "Monitor Name"));
        keys.insert((cols + col).to_string(), ours("Next", "Next Input"));
    }
    for slot in 2 * cols..rows * cols {
        keys.insert(slot.to_string(), ours("Blank", "Blank"));
    }
    keys
}

const CORE: (&str, &str) = ("com.ballista.core", "Ballista");

/// Every page in a profile: its pages, its folders and the folders' extra pages.
fn pages(profile: &mut Value) -> Vec<&mut Value> {
    let mut all = Vec::new();
    for (name, part) in profile.as_object_mut().into_iter().flatten() {
        match (name.as_str(), part) {
            ("pages", Value::Array(list)) => all.extend(list),
            ("folders", Value::Object(folders)) => all.extend(folders.values_mut()),
            ("folder_extra_pages", Value::Object(folders)) => {
                all.extend(folders.values_mut().filter_map(Value::as_array_mut).flatten())
            }
            _ => {}
        }
    }
    all
}

/// Turns every "Monitors" key into a folder with its content. Returns how many.
fn convert(store: &mut Value, assets: &Path) -> usize {
    let mut done = 0;
    for profile in store["profiles"].as_array_mut().into_iter().flatten() {
        let Some(grid) = profile["device_kind"].as_str().and_then(grid) else {
            continue;
        };
        let mut new = Map::new();
        for page in pages(profile) {
            for (_, slot) in page["keys"].as_object_mut().into_iter().flatten() {
                if slot["action_id"] != format!("{PLUGIN}::Monitors") {
                    continue;
                }
                let id = uuid();
                *slot = key(
                    CORE,
                    "ballista.folder",
                    "Folder",
                    json!({"folder_id": id, "folder_name": "Monitors"}),
                    json!({"title": "Monitors", "icon_path": assets.join("icon.png").to_string_lossy(), "icon_scale": 80, "custom_icon_override": true}),
                );
                new.insert(id, json!({"id": 0, "name": "Monitors", "keys": folder_keys(grid, assets),
                                      "dial_actions": {}, "touchscreen_action": null}));
            }
        }
        if !new.is_empty() {
            done += new.len();
            if !profile["folders"].is_object() {
                profile["folders"] = json!({});
            }
            profile["folders"].as_object_mut().unwrap().extend(new);
        }
    }
    done
}

/// Local time as "20261231-140000".
fn timestamp() -> String {
    let mut text = [0u8; 32];
    // SAFETY: every pointer is to a live local of the right type and size.
    let len = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        libc::strftime(text.as_mut_ptr().cast(), text.len(), c"%Y%m%d-%H%M%S".as_ptr(), &tm)
    };
    String::from_utf8_lossy(&text[..len]).into_owned()
}

/// The plugin's folder; this program is in its bin/linux-<arch>/.
fn plugin_dir() -> io::Result<PathBuf> {
    let program = env::current_exe()?;
    program.ancestors().nth(3).map(Path::to_path_buf).ok_or_else(|| io::ErrorKind::NotFound.into())
}

fn edit_profiles() -> io::Result<()> {
    let path = data().join("profiles.json");
    let mut store: Value = serde_json::from_slice(&fs::read(&path)?)?;
    if convert(&mut store, &plugin_dir()?.join("assets")) == 0 {
        return Ok(());
    }
    let beside = |end: &str| path.with_file_name(format!("profiles.json{end}"));
    fs::copy(&path, beside(&format!(".bak-monitors-{}", timestamp())))?;
    fs::write(beside(".tmp"), serde_json::to_string_pretty(&store)?)?;
    fs::rename(beside(".tmp"), &path)
}

fn proc(pid: u32, name: &str) -> io::Result<String> {
    Ok(String::from_utf8_lossy(&fs::read(format!("/proc/{pid}/{name}"))?).into_owned())
}

fn alive(pid: u32) -> bool {
    proc(pid, "stat").is_ok_and(|s| s.rsplit(") ").next().is_some_and(|rest| !rest.starts_with('Z')))
}

/// Left out: plugins, GTK's image loaders (glycin, run through bwrap; a bare
/// bwrap can be a Flatpak app), our own ddcutil calls and dead processes.
fn is_app(command: &str, name: &str, data: &str) -> bool {
    !command.is_empty() && name != "ddcutil" && !command.contains(data) && !command.contains("glycin")
}

/// A program started from the deck. Stopping the service would close it too.
fn deck_app(ballista: u32, cgroup: &str) -> io::Result<Option<String>> {
    let path = cgroup.trim().rsplit("::").next().unwrap_or_default();
    let data = data().to_string_lossy().into_owned();
    let pids = fs::read_to_string(format!("/sys/fs/cgroup{path}/cgroup.procs"))?;
    for pid in pids.split_whitespace().filter_map(|p| p.parse().ok()) {
        if let (Ok(command), Ok(name)) = (proc(pid, "cmdline"), proc(pid, "comm"))
            && ![ballista, std::process::id()].contains(&pid)
            && is_app(&command, name.trim(), &data)
        {
            return Ok(Some(name.trim().to_string()));
        }
    }
    Ok(None)
}

fn in_path(command: &str) -> Option<PathBuf> {
    let usable = |p: &PathBuf| p.is_file() && accessible(p, libc::X_OK);
    if command.contains('/') {
        return Some(PathBuf::from(command)).filter(usable);
    }
    env::split_paths(&env::var_os("PATH")?).map(|d| d.join(command)).find(usable)
}

fn accessible(path: &Path, mode: libc::c_int) -> bool {
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: the path is a valid C string for the length of the call.
    std::ffi::CString::new(path.as_os_str().as_bytes()).is_ok_and(|p| unsafe { libc::access(p.as_ptr(), mode) } == 0)
}

/// Quits Ballista, edits its profiles and starts it again.
pub fn restart_with_folder(ballista: u32) -> Outcome {
    let failed = |e: io::Error| {
        eprintln!("{e}");
        "Setup failed,|see log".to_string()
    };
    let failure = || Err("Setup failed,|see log".to_string());
    if proc(ballista, "comm").map_err(failed)?.trim() != "ballista" {
        return failure();
    }
    let cgroup = proc(ballista, "cgroup").map_err(failed)?;
    if cgroup.trim_end().ends_with("/ballista.service") {
        // systemd stops everything in the service, this program included, so
        // carry on outside it.
        let mut app = None;
        for _ in 0..6 {
            app = deck_app(ballista, &cgroup).map_err(failed)?;
            if app.is_none() {
                break;
            }
            sleep(Duration::from_millis(500)); // a plugin's short-lived helper is no app
        }
        if let Some(app) = app {
            return Err(format!("First close|{app}"));
        }
        let base = data().parent().unwrap_or(Path::new("/")).to_string_lossy().into_owned();
        let status = Command::new("systemd-run")
            .args(["--user", "--collect", "--quiet", &format!("--setenv=XDG_DATA_HOME={base}")])
            .arg(env::current_exe().map_err(failed)?)
            .arg("--convert-service")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        return if status.is_ok_and(|s| s.success()) { Ok(()) } else { failure() };
    }
    let command = proc(ballista, "cmdline").map_err(failed)?;
    let Some(command) = in_path(command.split('\0').next().unwrap_or_default()) else {
        return failure();
    };
    // SAFETY: plain system call; the name was checked above.
    unsafe { libc::kill(ballista as libc::pid_t, libc::SIGTERM) };
    let mut waited = 0;
    while alive(ballista) {
        if waited == 150 {
            return Err("Ballista did|not quit".into());
        }
        waited += 1;
        sleep(Duration::from_millis(100));
    }
    let edited = edit_profiles();
    // Whatever happened, bring Ballista back.
    let mut start = Command::new(command);
    start.arg("--background").current_dir(home()).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    for (name, _) in env::vars_os().filter(|(n, _)| n.to_string_lossy().starts_with("BALLISTA_")) {
        start.env_remove(name);
    }
    let started = detached(&mut start).spawn();
    edited.and(started.map(|_| ())).map_err(failed)
}

pub fn restart_service() -> Outcome {
    let systemctl = |what| Command::new("systemctl").args(["--user", what, "ballista.service"]).status();
    if !systemctl("stop").is_ok_and(|s| s.success()) {
        return Err("cannot stop ballista.service".into());
    }
    let edited = edit_profiles();
    let _ = systemctl("start");
    edited.map_err(|e| e.to_string())
}

/// Reports anything that would stop the plugin from working.
pub fn check() -> bool {
    if in_path("ddcutil").is_none() {
        println!("FAIL  ddcutil is not installed");
        return false;
    }
    println!("ok    ddcutil");
    let buses = fs::read_dir("/dev").into_iter().flatten().flatten().map(|e| e.path());
    let mut buses = buses.filter(|p| p.to_string_lossy().starts_with("/dev/i2c-"));
    let access = buses.any(|p| accessible(&p, libc::R_OK | libc::W_OK));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apps() {
        let data = "/home/u/.local/share/ballista";
        let glycin = "bwrap\0--unshare-all\0/usr/libexec/glycin-loaders/2+/glycin-image-rs\0--dbus-fd\x003\0";
        assert!(!is_app(glycin, "bwrap", data));
        assert!(!is_app("", "defunct", data));
        assert!(!is_app("ddcutil\0detect\0", "ddcutil", data));
        assert!(!is_app("/home/u/.local/share/ballista/plugins/x/bin/x\0", "x", data));
        assert!(is_app("bwrap\0--args\x0042\0steam\0", "bwrap", data));
        assert!(is_app("/usr/bin/steam\0", "steam", data));
    }

    #[test]
    fn whole_page_is_filled() {
        let devices = [("StreamDeckXL", 32), ("StreamDeckPlusXL", 36), ("StreamDeckMK2", 15), ("StreamDeckOriginal", 15),
                       ("StreamDeckPlus", 8), ("StreamDeckNeo", 8), ("StreamDeckMini", 6), ("StreamDeckStudio", 32)];
        for (device, count) in devices {
            let keys = folder_keys(grid(device).unwrap(), Path::new("/a"));
            assert_eq!(keys.len(), count, "{device}");
            assert!((0..count).all(|k| keys.contains_key(&k.to_string())), "{device}");
        }
    }

    #[test]
    fn folders() {
        let monitors = json!({"action_id": format!("{PLUGIN}::Monitors")});
        let other = json!({"action_id": "x::Y", "n": 1.1});
        let mut store = json!({"profiles": [
            {"device_kind": "StreamDeckPlus", "pages": [{"keys": {"5": monitors, "6": monitors, "1": other}}]},
            {"device_kind": "StreamDeckXL", "folders": {"f": {"keys": {"2": monitors}}}, "pages": [],
             "folder_extra_pages": {"f": [{"keys": {"3": monitors}}]}},
            {"device_kind": "StreamDeckPedal", "pages": [{"keys": {"0": monitors}}]},
        ]});
        assert_eq!(convert(&mut store, Path::new("/a")), 4);
        let plus = &store["profiles"][0];
        assert_eq!(plus["pages"][0]["keys"]["1"], other);
        for slot in ["5", "6"] {
            let id = plus["pages"][0]["keys"][slot]["raw_settings"]["folder_id"].as_str().unwrap();
            let keys = plus["folders"][id]["keys"].as_object().unwrap();
            assert_eq!(keys.len(), 8);
            assert_eq!(keys["0"]["action_id"], "ballista.folder_back");
            assert_eq!(keys["0"]["appearance"]["icon_path"], "/a/back.png");
            assert_eq!(keys["4"]["action_id"], format!("{PLUGIN}::Rescan"));
            assert_eq!(keys["3"]["action_id"], format!("{PLUGIN}::Name"));
            assert_eq!(keys["7"]["action_id"], format!("{PLUGIN}::Next"));
        }
        assert_eq!(store["profiles"][1]["folders"].as_object().unwrap().len(), 3);
        assert_eq!(store["profiles"][2]["pages"][0]["keys"]["0"], monitors);
        assert_eq!(convert(&mut store, Path::new("/a")), 0);
    }
}
