//! Ballista native plugin: cycle monitor inputs over DDC/CI with ddcutil.
//!
//! A key's grid column picks its monitor: column 0 is left for the folder's Back
//! and Rescan keys, then monitors follow in reading order (top to bottom, left to
//! right) as arranged in the desktop's display settings. Columns without a
//! monitor stay blank.
//!
//! Ballista only offers the user one action, "Monitors". Plugins cannot create
//! folders, so its first press runs setup.rs, which turns the key into a real
//! Ballista folder already holding the Rescan, Name, Next and Blank keys below.

mod draw;
mod layout;
mod monitors;
mod screens;
mod setup;

use base64::{Engine, engine::general_purpose::STANDARD};
use monitors::{Monitor, Monitors};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::process::CommandExt,
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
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
/// Time between looks at Ballista's profiles while the page is open.
const TICK: Duration = Duration::from_secs(1);
/// Time between re-reads just after the page is used...
const POLL: Duration = Duration::from_secs(3);
/// ...and once it has sat open for ACTIVE.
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
        log!("{} -> {status}: {why}", command.join(" "));
    }
    (status.success(), out)
}

/// Lets a program outlive this one.
pub fn detached(command: &mut Command) -> &mut Command {
    // SAFETY: setsid is async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        })
    }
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

#[derive(Clone, Copy, PartialEq)]
enum Role {
    /// The key the user places; its first press creates the folder.
    Monitors,
    Rescan,
    Name,
    Next,
    /// Only there for its black background.
    Blank,
}

impl Role {
    fn parse(action_id: &str) -> Option<Role> {
        Some(match action_id.rsplit("::").next()? {
            "Monitors" => Role::Monitors,
            "Rescan" => Role::Rescan,
            "Name" => Role::Name,
            "Next" => Role::Next,
            "Blank" => Role::Blank,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy)]
struct Slot {
    size: u32,
    role: Role,
    /// Column 0 has no monitor.
    monitor: Option<usize>,
}

enum Job {
    /// `asked` when the user pressed a key for it.
    Scan { asked: bool },
    Next { slot: String, monitor: String },
}

struct State {
    slots: BTreeMap<String, Slot>,
    monitors: Vec<Monitor>,
    scanned: bool,
    scanning: bool,
    status: Vec<String>,
    setting_up: bool,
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

    /// Draws one key, or all of them.
    fn draw(&self, only: Option<&str>) {
        let _drawing = lock(&self.drawing);
        let state = self.state();
        let frames: Vec<_> = state
            .slots
            .iter()
            .filter(|(name, _)| only.is_none_or(|o| o == *name))
            .map(|(name, slot)| {
                let monitor = slot.monitor.and_then(|i| state.monitors.get(i));
                let png = match (slot.role, monitor) {
                    (Role::Monitors, _) => draw::setup(slot.size, &state.status),
                    (Role::Blank, _) => draw::blank(slot.size),
                    (Role::Rescan, _) => draw::rescan(slot.size, state.scanning),
                    (Role::Name, Some(m)) => draw::name(slot.size, m),
                    (Role::Next, Some(m)) => draw::next(slot.size, m),
                    (Role::Name, None) if !state.scanned => draw::searching(slot.size),
                    _ => draw::blank(slot.size),
                };
                (name.clone(), png)
            })
            .collect();
        drop(state);
        for (slot, png) in frames {
            // Ballista lets some plugins (Discord, for one) keep drawing on a key
            // position after their page was left, and saves the result into our
            // key. Clear that first; on a clean key these change nothing.
            emit(json!({"event": "set_media", "slot": slot, "media_path": ""}));
            for position in ["top", "center", "bottom"] {
                emit(json!({"event": "set_label", "slot": slot, "text": "", "position": position}));
            }
            emit(json!({"event": "set_frame", "slot": slot, "format": "png", "data": STANDARD.encode(png)}));
        }
    }

    fn show(&self, status: &str) {
        self.state().status = status.split('|').map(String::from).collect();
        self.draw(None);
    }

    /// Hands over to setup.rs, which has to restart Ballista.
    fn create_folder(self: &Arc<Self>) {
        if std::mem::replace(&mut self.state().setting_up, true) {
            return;
        }
        self.show("Setting up,|please wait");
        let plugin = self.clone();
        thread::spawn(move || {
            if let Err(e) = plugin.run_setup() {
                log!("cannot start setup: {e}");
                plugin.show("Setup failed,|see log");
            }
            plugin.state().setting_up = false;
        });
    }

    fn run_setup(&self) -> io::Result<()> {
        let mut command = Command::new(env::current_exe()?);
        command.args(["--convert", &std::os::unix::process::parent_id().to_string()]);
        command.current_dir("/").stdin(Stdio::null()).stdout(Stdio::piped());
        let mut child = detached(&mut command).spawn()?;
        // On success Ballista (and this plugin) stops, so any line is a problem.
        for line in BufReader::new(child.stdout.take().expect("piped")).lines().map_while(Result::ok) {
            log!("setup: {line}");
            self.show(line.trim());
        }
        child.wait().map(|_| ())
    }

    /// Handles one command; returns false when Ballista asks us to quit.
    fn command(self: &Arc<Self>, c: &Value) -> bool {
        let slot = c["slot"].as_str().unwrap_or_default();
        match c["cmd"].as_str().unwrap_or_default() {
            "init_plugin" => {
                emit(json!({
                    "event": "plugin_initialized", "plugin_id": PLUGIN, "plugin_name": "Monitor Inputs",
                    "actions": [{
                        "action_id": format!("{PLUGIN}::Monitors"), "action_name": "Monitors",
                        "icon_name": "video-display-symbolic", "icon_path": "",
                        "supports_key": true, "supports_dial": false, "supports_touchscreen": false,
                        "show_labels": false,
                    }],
                }));
                self.queue(Job::Scan { asked: false });
            }
            "create_action" => self.create_action(slot, c),
            "destroy_action" => {
                self.state().slots.remove(slot);
            }
            "get_action_config_rows" => emit(json!({"event": "action_config_rows", "slot": slot, "rows": []})),
            "refresh_slot" => self.draw(Some(slot)),
            "device_sleep" if c["sleeping"] != true => self.draw(None),
            "key_event" if c["event"] == "short_up" => self.press(slot),
            "shutdown" => return false,
            _ => {}
        }
        true
    }

    fn create_action(&self, slot: &str, c: &Value) {
        let digits = slot.rsplit_once("key_").map(|(_, n)| n.parse::<usize>());
        let role = Role::parse(c["action_id"].as_str().unwrap_or_default());
        let (Some(Ok(key)), Some(role)) = (digits, role) else {
            return;
        };
        let number = |name: &str, or: u64| c[name].as_u64().filter(|n| *n > 0).unwrap_or(or);
        let size = number("key_width", 96).min(number("key_height", 96)) as u32;
        let column = key % number("cols", 8) as usize;
        self.state().slots.insert(slot.to_string(), Slot { size, role, monitor: column.checked_sub(1) });
        self.draw(Some(slot));
        if role != Role::Monitors {
            self.queue(Job::Scan { asked: false });
        }
    }

    fn press(self: &Arc<Self>, slot: &str) {
        let mut state = self.state();
        let Some(Slot { role, monitor, .. }) = state.slots.get(slot).copied() else {
            return;
        };
        match role {
            Role::Monitors => {
                drop(state);
                self.create_folder();
            }
            Role::Rescan | Role::Name => {
                // The worker clears `scanning` when done.
                if !std::mem::replace(&mut state.scanning, true) {
                    self.queue(Job::Scan { asked: true });
                }
            }
            Role::Blank => {}
            Role::Next => {
                if let Some(m) = monitor.and_then(|i| state.monitors.get(i)) {
                    self.queue(Job::Next { slot: slot.into(), monitor: m.key.clone() });
                }
            }
        }
    }

    /// Everything that talks to the monitors happens here, one job at a time.
    fn work(&self, jobs: Receiver<Job>) {
        let mut monitors = Monitors::new();
        let profiles = env::var_os("BALLISTA_DATA_DIR").map(|d| PathBuf::from(d).join("../../profiles.json"));
        let (mut used, mut polled) = (Instant::now(), Instant::now());
        let mut saved = None; // when Ballista last wrote its profiles
        loop {
            let visible = self.state().slots.values().any(|s| s.role != Role::Monitors);
            let job = if visible { jobs.recv_timeout(TICK) } else { jobs.recv().map_err(Into::into) };
            // Keep going whatever a monitor answers.
            let done = catch_unwind(AssertUnwindSafe(|| match job {
                Ok(job) => {
                    used = Instant::now();
                    self.job(&mut monitors, job);
                    true
                }
                Err(RecvTimeoutError::Timeout) => {
                    let written = profiles.as_ref().and_then(|p| fs::metadata(p).ok()?.modified().ok());
                    if written != saved {
                        saved = written; // maybe another plugin drew on our keys
                        self.draw(None);
                    }
                    let pause = if used.elapsed() < ACTIVE { POLL } else { POLL_IDLE };
                    if polled.elapsed() >= pause {
                        polled = Instant::now();
                        if monitors.poll() {
                            self.publish(&monitors);
                        }
                    }
                    true
                }
                Err(RecvTimeoutError::Disconnected) => false,
            }));
            match done {
                Ok(true) => {}
                Ok(false) => return,
                Err(_) => self.state().scanning = false,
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
                if asked {
                    self.draw(None);
                }
                monitors.scan(asked);
                self.state().scanning = false;
                self.publish(monitors);
            }
            Job::Next { slot, monitor } => {
                if monitors.cycle(&monitor) {
                    self.publish(monitors);
                } else {
                    emit(json!({"event": "show_error", "slot": slot, "duration": 2}));
                }
            }
        }
    }

    fn publish(&self, monitors: &Monitors) {
        let mut state = self.state();
        state.monitors = monitors.items.clone();
        state.scanned = true;
        drop(state);
        self.draw(None);
    }
}

fn serve() -> ! {
    let (sender, receiver) = channel();
    let plugin = Arc::new(Plugin {
        state: Mutex::new(State {
            slots: BTreeMap::new(),
            monitors: vec![],
            scanned: false,
            scanning: false,
            status: vec!["Press to".into(), "set up".into()],
            setting_up: false,
        }),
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
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let outcome = match args[..] {
        [] => serve(),
        ["--version"] => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        ["--check"] => return if setup::check() { ExitCode::SUCCESS } else { ExitCode::FAILURE },
        // The next two are run by the plugin itself.
        ["--convert", pid] if pid.parse::<u32>().is_ok() => setup::restart_with_folder(pid.parse().unwrap()),
        ["--convert-service"] => setup::restart_service(),
        _ => Err("Started by Ballista. Use --check to test the requirements.".into()),
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            println!("{problem}");
            ExitCode::FAILURE
        }
    }
}
