//! Ballista native plugin: cycle monitor inputs over DDC/CI with ddcutil.
//!
//! There is one action, "Switch Input". Each key shows one monitor, and a press
//! switches that monitor to its next input. The monitor is picked in the key's
//! Action Settings. On "Automatic", the keys of a page share out the monitors in
//! reading order as arranged in the desktop's display settings.

mod check;
mod draw;
mod layout;
mod monitors;
mod screens;

use base64::{Engine, engine::general_purpose::STANDARD};
use monitors::{Monitor, Monitors};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    env,
    io::{self, BufRead, Read, Write},
    panic::{AssertUnwindSafe, catch_unwind},
    process::{Command, ExitCode, Stdio},
    sync::{
        Arc, LazyLock, Mutex, MutexGuard,
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    thread,
    time::{Duration, Instant},
};

pub const PLUGIN: &str = "com_mattdubs9699_MonitorInputs";

/// Skip automatic rescans closer together than this.
const RESCAN: Duration = Duration::from_secs(5);
/// Time between re-reads while a key is visible and was just used...
const POLL: Duration = Duration::from_secs(3);
/// ...and once nothing was pressed for ACTIVE.
const POLL_IDLE: Duration = Duration::from_secs(30);
const ACTIVE: Duration = Duration::from_secs(60);
/// A stuck ddcutil is stopped after this.
const PATIENCE: Duration = Duration::from_secs(20);

/// Writes to stderr, which Ballista adds to its log.
#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}

/// Runs a program and returns (succeeded, its output). Our own stdin and stdout
/// carry Ballista's protocol, so they are never handed down.
pub fn run(command: &[&str]) -> (bool, String) {
    let child = Command::new(command[0])
        .args(&command[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) => {
            log!("{} failed: {e}", command[0]);
            return (false, String::new());
        }
    };
    // Some monitors (Alienware AW2725DM) make ddcutil print stray non-UTF-8 bytes.
    fn reader(mut pipe: impl Read + Send + 'static) -> thread::JoinHandle<String> {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            String::from_utf8_lossy(&bytes).into_owned()
        })
    }
    let out = reader(child.stdout.take().expect("piped"));
    let err = reader(child.stderr.take().expect("piped"));
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < PATIENCE => thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                log!("{} took too long", command.join(" "));
                return (false, String::new());
            }
        }
    };
    let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
    if !status.success() {
        let why: String = if err.trim().is_empty() { &out } else { &err }.trim().chars().take(300).collect();
        // Once is enough for a sleeping monitor that is read every few seconds.
        static LAST: Mutex<String> = Mutex::new(String::new());
        let text = format!("{} -> {status}: {why}", command.join(" "));
        let mut last = lock(&LAST);
        if *last != text {
            log!("{text}");
            *last = text;
        }
    }
    (status.success(), out)
}

enum Output {
    Event(Value),
    /// Answered once everything before it is written.
    Flush(Sender<()>),
}

/// Writes events from its own thread, so a slow reader never blocks the rest.
static OUTPUT: LazyLock<Mutex<Sender<Output>>> = LazyLock::new(|| {
    let (sender, receiver) = channel();
    thread::spawn(move || {
        let mut out = io::stdout().lock();
        for output in receiver {
            match output {
                Output::Event(event) => {
                    if writeln!(out, "{event}").and_then(|()| out.flush()).is_err() {
                        std::process::exit(0); // Ballista is gone
                    }
                }
                Output::Flush(done) => drop(done.send(())),
            }
        }
    });
    Mutex::new(sender)
});

fn emit(event: Value) {
    let _ = lock(&OUTPUT).send(Output::Event(event));
}

/// Rows in Action Settings.
const PICK: u64 = 0;
const RESCAN_BUTTON: u64 = 1;
/// Shown while a key has no monitor.
const NONE: &str = "Choose a monitor";
/// Ballista creates a page's keys one by one; they are all there after this pause.
const SETTLED: Duration = Duration::from_millis(500);

struct Slot {
    size: u32,
    /// As saved in the user's profile: "monitor" (its key) and "monitor_name"
    /// once one is picked.
    settings: Map<String, Value>,
    /// The monitors behind the dropdown's entries, as last sent.
    offered: Vec<(String, String)>,
}

impl Slot {
    fn picked(&self) -> Option<&str> {
        self.settings.get("monitor")?.as_str()
    }

    fn choose(&mut self, key: &str, name: &str) {
        self.settings.insert("monitor".into(), key.into());
        self.settings.insert("monitor_name".into(), name.into());
    }

    fn picked_name(&self) -> &str {
        self.settings.get("monitor_name").and_then(Value::as_str).unwrap_or("Monitor")
    }
}

/// What a key has to show.
#[derive(Debug, PartialEq)]
enum Target<'a> {
    Monitor(&'a Monitor),
    Missing(&'a str),
}

/// Splits "device::key_3" into the device and the key's number. None for the
/// steps of a multi-action ("device::key_3::multi_x").
fn key_number(slot: &str) -> Option<(&str, usize)> {
    let (device, key) = slot.rsplit_once("::").unwrap_or(("", slot));
    Some((device, key.strip_prefix("key_")?.parse().ok()?))
}

/// Finds a picked monitor, also when it moved to another port. That needs its
/// serial number, or a twin could be mistaken for it. Bus numbers ("i2c-4") are
/// not ports: they can change at every boot.
fn find<'a>(monitors: &'a [Monitor], key: &str) -> Option<&'a Monitor> {
    monitors.iter().find(|m| m.key == key).or_else(|| {
        let (identity, port) = key.rsplit_once('/')?;
        let mut same = monitors.iter().filter(|m| m.key.rsplit_once('/').is_some_and(|(i, _)| i == identity));
        same.next().filter(|_| (port.starts_with("i2c") || !identity.ends_with('/')) && same.next().is_none())
    })
}

enum Job {
    /// `asked` when the user pressed Rescan.
    Scan { asked: bool },
    /// Save a monitor for the keys that have none yet.
    Settle,
    Next { slot: String, monitor: String },
}

#[derive(Default)]
struct State {
    slots: BTreeMap<String, Slot>,
    monitors: Vec<Monitor>,
    scanned: bool,
    scanning: bool,
    /// Rescan is trying the monitors' inputs, so key presses have to wait.
    checking: bool,
    /// When the last key appeared.
    created: Option<Instant>,
    /// Devices that are switched off for now.
    asleep: HashSet<String>,
}

impl State {
    /// The monitor for a key: the picked one, or for a new key the next one
    /// that no other key of the page has.
    fn target(&self, name: &str) -> Option<Target<'_>> {
        let slot = self.slots.get(name)?;
        if let Some(key) = slot.picked() {
            return Some(find(&self.monitors, key).map_or(Target::Missing(slot.picked_name()), Target::Monitor));
        }
        let Some((device, number)) = key_number(name) else {
            return self.monitors.first().map(Target::Monitor);
        };
        let page = || self.slots.iter().filter_map(|(n, s)| Some((key_number(n)?, s))).filter(|((d, _), _)| *d == device);
        let taken: Vec<_> = page().filter_map(|(_, s)| Some(&find(&self.monitors, s.picked()?)?.key)).collect();
        let place = page().filter(|((_, n), s)| *n < number && s.picked().is_none()).count();
        self.monitors.iter().filter(|m| !taken.contains(&&m.key)).nth(place).map(Target::Monitor)
    }

    /// Gives every key without a monitor the one it shows; returns those keys.
    fn settle(&mut self) -> Vec<String> {
        let new = self.slots.iter().filter(|(_, s)| s.picked().is_none());
        let choices: Vec<_> = new
            .filter_map(|(name, _)| match self.target(name)? {
                Target::Monitor(m) => Some((name.clone(), m.key.clone(), m.name())),
                Target::Missing(_) => None,
            })
            .collect();
        for (name, key, title) in &choices {
            if let Some(slot) = self.slots.get_mut(name) {
                slot.choose(key, title);
            }
        }
        choices.into_iter().map(|(name, ..)| name).collect()
    }

    fn visible(&self) -> bool {
        self.slots.keys().any(|name| !self.asleep.iter().any(|d| on_device(name, d)))
    }

    /// The controls in Action Settings.
    fn rows(&mut self, name: &str) -> Option<Value> {
        let mut offered: Vec<_> = self.monitors.iter().map(|m| (m.key.clone(), m.title())).collect();
        let slot = self.slots.get(name)?;
        let selected = match self.target(name) {
            Some(Target::Monitor(m)) => offered.iter().position(|(k, _)| *k == m.key).unwrap_or(0),
            _ => {
                // Picking this last entry changes nothing.
                offered.push(match slot.picked() {
                    Some(key) => (key.to_string(), format!("{}, not connected", slot.picked_name())),
                    None => (String::new(), NONE.to_string()),
                });
                offered.len() - 1
            }
        };
        let inputs = match self.target(name) {
            _ if !self.scanned => "Looking for monitors...".to_string(),
            _ if self.checking => "Trying every input. Screens go dark for up to a minute...".into(),
            Some(Target::Monitor(m)) if !m.present => "This monitor is not answering".into(),
            Some(Target::Monitor(m)) if m.inputs.is_empty() => "This monitor does not list its inputs".into(),
            Some(Target::Monitor(m)) => {
                let names: Vec<_> = m.inputs.iter().map(|(_, n)| n.as_str()).collect();
                let only = if names.len() == 1 { ". Turn on your other devices, then press Rescan to find them" } else { "" };
                names.join(", ") + only
            }
            Some(Target::Missing(_)) => "This monitor is not connected".into(),
            None if self.monitors.is_empty() => check::problem().unwrap_or("No monitor found").into(),
            None => "Every monitor already has a key".into(),
        };
        let busy = self.scanning || self.checking;
        let options: Vec<_> = offered.iter().map(|(_, title)| title.as_str()).collect();
        let rows = json!([
            {"index": PICK, "type": "ComboRow", "title": "Monitor", "options": options, "selected": selected},
            {"index": RESCAN_BUTTON, "type": "ButtonRow", "title": "", "inline": true,
             "button_label": if busy { "Scanning" } else { "Rescan" }, "sensitive": !busy,
             "subtitle": "Finds monitors and tries their inputs. Screens go dark for a moment"},
            {"index": 2, "type": "ActionRow", "title": "Inputs", "subtitle": inputs},
            {"index": 3, "type": "ActionRow", "title": "Tip",
             "subtitle": "Keep Auto Input (or Auto Source) on in the monitor's own menu, or it can get stuck on an input without a picture"},
        ]);
        self.slots.get_mut(name)?.offered = offered;
        Some(rows)
    }
}

fn on_device(slot: &str, device: &str) -> bool {
    slot.strip_prefix(device).is_some_and(|rest| rest.starts_with("::"))
}

struct Plugin {
    state: Mutex<State>,
    /// Held while drawing, so an older picture never lands on a newer one.
    drawing: Mutex<()>,
    jobs: Mutex<Sender<Job>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Plugin {
    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    fn queue(&self, job: Job) {
        let _ = lock(&self.jobs).send(job);
    }

    /// Draws every key and refreshes their Action Settings.
    fn show(&self) {
        let _drawing = lock(&self.drawing);
        let mut state = self.state();
        let names: Vec<_> = state.slots.keys().cloned().collect();
        for name in names {
            let size = state.slots[&name].size;
            let png = match state.target(&name) {
                _ if !state.scanned => draw::searching(size),
                Some(Target::Monitor(m)) => draw::monitor(size, m),
                Some(Target::Missing(title)) => draw::missing(size, title),
                None => draw::missing(size, "Monitor"),
            };
            emit(json!({"event": "set_frame", "slot": name, "format": "png", "data": STANDARD.encode(png)}));
            if let Some(rows) = state.rows(&name) {
                emit(json!({"event": "action_config_rows", "slot": name, "rows": rows}));
            }
        }
    }

    /// Handles one command; returns false when Ballista asks us to quit.
    fn command(&self, c: &Value) -> bool {
        let slot = c["slot"].as_str().unwrap_or_default();
        match c["cmd"].as_str().unwrap_or_default() {
            "init_plugin" => {
                emit(json!({
                    "event": "plugin_initialized", "plugin_id": PLUGIN, "plugin_name": "Monitor Inputs",
                    "actions": [{
                        "action_id": format!("{PLUGIN}::SwitchInput"), "action_name": "Switch Input",
                        "icon_name": "video-display-symbolic", "icon_path": "",
                        "supports_key": true, "supports_dial": false, "supports_touchscreen": false,
                        "show_labels": false,
                    }],
                }));
                self.queue(Job::Scan { asked: false });
            }
            "create_action" => self.create_action(slot, c),
            "update_action_settings" => {
                if let Some(s) = self.state().slots.get_mut(slot) {
                    s.settings = c["settings"].as_object().cloned().unwrap_or_default();
                }
                self.show();
            }
            "destroy_action" => {
                self.state().slots.remove(slot);
                self.show(); // another key may need its monitor
            }
            // The device shows another page now.
            "clear_device_actions" => self.state().slots.retain(|name, _| !on_device(name, slot)),
            "device_sleep" => {
                if c["sleeping"] == true {
                    self.state().asleep.insert(slot.to_string());
                } else {
                    self.state().asleep.remove(slot);
                    self.show();
                    self.queue(Job::Scan { asked: false });
                }
            }
            "get_action_config_rows" | "refresh_slot" => self.show(),
            "set_action_config_row" if c["index"] == PICK => {
                if let Some(choice) = c["selected"].as_u64() {
                    self.pick(slot, choice as usize);
                }
            }
            "trigger_action_config_button" if c["index"] == RESCAN_BUTTON => {
                // The worker clears both when done.
                let mut state = self.state();
                let busy = std::mem::replace(&mut state.checking, true);
                state.scanning = true;
                drop(state);
                if !busy {
                    self.queue(Job::Scan { asked: true });
                }
                self.show();
            }
            "key_event" if c["event"] == "short_up" && !self.state().checking => {
                if let Some(Target::Monitor(m)) = self.state().target(slot) {
                    self.queue(Job::Next { slot: slot.into(), monitor: m.key.clone() });
                }
            }
            "shutdown" => return false,
            _ => {}
        }
        true
    }

    fn create_action(&self, slot: &str, c: &Value) {
        if slot.is_empty() || !c["action_id"].as_str().is_some_and(|id| id.ends_with("::SwitchInput")) {
            return;
        }
        let side = |name: &str| c[name].as_u64().filter(|n| *n > 0).unwrap_or(96);
        let size = side("key_width").min(side("key_height")) as u32;
        let settings = c["settings"].as_object().cloned().unwrap_or_default();
        let mut state = self.state();
        state.slots.insert(slot.to_string(), Slot { size, settings, offered: vec![] });
        state.created = Some(Instant::now());
        drop(state);
        // Python plugins can still draw on a key after its page was left, and
        // Ballista saves that (github.com/oparada1988/Ballista/issues/7), so start
        // clean. On a clean key these change nothing.
        emit(json!({"event": "set_media", "slot": slot, "media_path": ""}));
        for position in ["top", "center", "bottom"] {
            emit(json!({"event": "set_label", "slot": slot, "text": "", "position": position}));
        }
        self.show();
        self.queue(Job::Scan { asked: false });
        self.queue(Job::Settle);
    }

    /// The user picked an entry in the dropdown.
    fn pick(&self, name: &str, choice: usize) {
        let mut state = self.state();
        let names: BTreeMap<_, _> = state.monitors.iter().map(|m| (m.key.clone(), m.name())).collect();
        let Some(slot) = state.slots.get_mut(name) else {
            return;
        };
        let Some((key, _)) = slot.offered.get(choice).cloned() else {
            return;
        };
        let Some(title) = names.get(&key) else {
            return; // not connected, or NONE
        };
        slot.choose(&key, title);
        emit(json!({"event": "set_settings", "slot": name, "settings": slot.settings}));
        drop(state);
        self.show();
    }

    /// Everything that talks to the monitors happens here, one job at a time.
    fn work(&self, jobs: Receiver<Job>) {
        let mut monitors = Monitors::new();
        let (mut used, mut polled) = (Instant::now(), Instant::now());
        loop {
            let pause = if used.elapsed() < ACTIVE { POLL } else { POLL_IDLE };
            let job = jobs.recv_timeout(pause.saturating_sub(polled.elapsed()));
            // Keep going whatever a monitor answers.
            let done = catch_unwind(AssertUnwindSafe(|| match job {
                Ok(job) => {
                    used = Instant::now();
                    self.job(&mut monitors, job);
                    true
                }
                Err(RecvTimeoutError::Timeout) => {
                    if self.state().visible() && monitors.poll() {
                        self.publish(&monitors);
                    }
                    polled = Instant::now();
                    true
                }
                Err(RecvTimeoutError::Disconnected) => false,
            }));
            match done {
                Ok(true) => {}
                Ok(false) => return,
                Err(_) => {
                    let mut state = self.state();
                    (state.scanning, state.checking) = (false, false);
                    drop(state);
                    polled = Instant::now();
                }
            }
        }
    }

    fn job(&self, monitors: &mut Monitors, job: Job) {
        match job {
            Job::Scan { asked } => {
                if !asked && monitors.scanned.is_some_and(|t| t.elapsed() <= RESCAN) {
                    return;
                }
                self.state().scanning = true;
                monitors.scan(asked);
                if asked {
                    self.publish(monitors);
                    for index in 0..monitors.items.len() {
                        monitors.check_inputs(index);
                    }
                }
                let mut state = self.state();
                state.scanning = false;
                state.checking &= !asked;
                drop(state);
                self.publish(monitors);
                self.settle(monitors, asked);
            }
            Job::Settle => self.settle(monitors, false),
            Job::Next { slot, monitor } => {
                if monitors.cycle(&monitor) {
                    self.publish(monitors);
                } else {
                    emit(json!({"event": "show_error", "slot": slot, "duration": 2}));
                }
            }
        }
    }

    /// Saves a monitor for new keys. While one is still missing, e.g. right after
    /// startup, that waits for the next scan, or until the user asks for one.
    fn settle(&self, monitors: &Monitors, asked: bool) {
        if monitors.scanned.is_none() || !(monitors.complete || asked) {
            return;
        }
        let mut state = self.state();
        while let Some(left) = state.created.and_then(|t| SETTLED.checked_sub(t.elapsed())).filter(|d| !d.is_zero()) {
            drop(state);
            thread::sleep(left);
            state = self.state();
        }
        let changed = state.settle();
        for name in &changed {
            emit(json!({"event": "set_settings", "slot": name, "settings": state.slots[name].settings}));
        }
        drop(state);
        if !changed.is_empty() {
            self.show();
        }
    }

    fn publish(&self, monitors: &Monitors) {
        let mut state = self.state();
        state.monitors = monitors.items.clone();
        state.scanned = true;
        drop(state);
        self.show();
    }
}

fn serve() -> ! {
    let (sender, receiver) = channel();
    let plugin = Arc::new(Plugin {
        state: Mutex::new(State::default()),
        drawing: Mutex::new(()),
        jobs: Mutex::new(sender),
    });
    let worker = plugin.clone();
    thread::spawn(move || worker.work(receiver));
    for line in io::stdin().lock().split(b'\n').map_while(Result::ok) {
        if let Ok(c) = serde_json::from_slice::<Value>(&line)
            && !plugin.command(&c)
        {
            break;
        }
    }
    // Finish the messages already on their way, but don't wait long.
    let (done, flushed) = channel();
    let _ = lock(&OUTPUT).send(Output::Flush(done));
    let _ = flushed.recv_timeout(Duration::from_millis(100));
    // SAFETY: ends the process at once; exit() could wait for the output thread.
    unsafe { libc::_exit(0) }
}

fn main() -> ExitCode {
    match env::args().nth(1).as_deref() {
        None => serve(),
        Some("--version") => println!("{}", env!("CARGO_PKG_VERSION")),
        Some("--check") => return if check::check() { ExitCode::SUCCESS } else { ExitCode::FAILURE },
        Some(_) => {
            println!("Started by Ballista. Use --check to test the requirements.");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Monitors as "maker/serial/connector".
    fn state(monitors: &[&str], slots: &[(&str, Option<&str>)]) -> State {
        let monitors = monitors.iter().map(|key| Monitor::example(key)).collect();
        let slots = slots.iter().map(|(name, picked)| {
            let settings = picked.map(|p| json!({"monitor": p, "monitor_name": "Old"})).unwrap_or(json!({}));
            (name.to_string(), Slot { size: 96, settings: settings.as_object().unwrap().clone(), offered: vec![] })
        });
        State { slots: slots.collect(), monitors, scanned: true, ..Default::default() }
    }

    fn shown(state: &State, slot: &str) -> String {
        match state.target(slot) {
            Some(Target::Monitor(m)) => m.key.clone(),
            Some(Target::Missing(name)) => format!("missing {name}"),
            None => "none".into(),
        }
    }

    #[test]
    fn new_keys_share_out_the_monitors() {
        let s = state(&["A/1/x", "B/2/y", "C/3/z"], &[("d::key_10", None), ("d::key_2", None), ("d::key_9", None),
                      ("d::key_11", None), ("e::key_0", None), ("d::key_5::multi_a", None)]);
        let got = ["d::key_2", "d::key_9", "d::key_10", "d::key_11", "e::key_0", "d::key_5::multi_a"].map(|k| shown(&s, k));
        assert_eq!(got, ["A/1/x", "B/2/y", "C/3/z", "none", "A/1/x", "A/1/x"]);
    }

    #[test]
    fn new_keys_skip_picked_monitors() {
        let s = state(&["A/1/x", "B/2/y"], &[("d::key_0", None), ("d::key_1", Some("A/1/x")), ("d::key_2", None)]);
        assert_eq!(["d::key_0", "d::key_1", "d::key_2"].map(|k| shown(&s, k)), ["B/2/y", "A/1/x", "none"]);
    }

    #[test]
    fn picked_monitor_is_found_again() {
        let pick = |monitors: &[&str], key| shown(&state(monitors, &[("d::key_0", Some(key))]), "d::key_0");
        assert_eq!(pick(&["A/1/x", "B/2/y"], "B/2/y"), "B/2/y");
        assert_eq!(pick(&["A/1/x", "B/2/z"], "B/2/y"), "B/2/z"); // other port
        assert_eq!(pick(&["A/1/x"], "B/2/y"), "missing Old");
        assert_eq!(pick(&["B//x"], "B//y"), "missing Old"); // maybe its twin
        assert_eq!(pick(&["B/0/x", "B/0/z"], "B/0/y"), "missing Old");
        assert_eq!(pick(&["A/1/x", "B//i2c-5"], "B//i2c-4"), "B//i2c-5"); // other bus number
        assert_eq!(pick(&["B//i2c-5", "B//i2c-6"], "B//i2c-4"), "missing Old");
    }

    #[test]
    fn new_keys_keep_their_monitor() {
        let mut s = state(&["A/1/x", "B/2/y"], &[("d::key_0", None), ("d::key_1", Some("A/1/x")), ("d::key_2", None)]);
        assert_eq!(s.settle(), ["d::key_0"]);
        assert_eq!(s.slots["d::key_0"].settings["monitor"], "B/2/y");
        assert!(s.settle().is_empty());
        s.slots.remove("d::key_1");
        assert_eq!(shown(&s, "d::key_0"), "B/2/y");
        assert_eq!(s.settle(), ["d::key_2"]);
        assert_eq!(shown(&s, "d::key_2"), "A/1/x");
    }

    #[test]
    fn settings_rows() {
        let mut s = state(&["A/1/x", "B/2/y"], &[("d::key_0", Some("B/2/y")), ("d::key_1", Some("C/3/z")), ("d::key_2", None)]);
        let row = |s: &mut State, k| s.rows(k).unwrap()[0].clone();
        let first = row(&mut s, "d::key_0");
        assert_eq!((first["selected"].as_u64(), first["options"].as_array().unwrap().len()), (Some(1), 2));
        let gone = row(&mut s, "d::key_1");
        assert_eq!((gone["selected"].as_u64(), &gone["options"][2]), (Some(2), &json!("Old, not connected")));
        assert_eq!(s.slots["d::key_1"].offered[2].0, "C/3/z");
        assert_eq!(row(&mut s, "d::key_2")["selected"], 0);
        s.monitors.clear();
        assert_eq!(row(&mut s, "d::key_2")["options"], json!([NONE]));
        assert!(s.rows("d::key_9").is_none());
    }

    #[test]
    fn devices() {
        let mut s = state(&[], &[("usb:A::key_0", None)]);
        assert!(s.visible());
        s.asleep.insert("usb:A".into());
        assert!(!s.visible());
        assert!(on_device("usb:A::key_0", "usb:A") && !on_device("usb:AB::key_0", "usb:A"));
    }
}
