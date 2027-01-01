//! Finds monitors and reads and switches their inputs with ddcutil.

use crate::{layout::arrange, log, run, screens};
use serde_json::{Map, Value};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::PathBuf,
    thread::sleep,
    time::{Duration, Instant},
};

const PNP_IDS: &str = "/usr/share/hwdata/pnp.ids";
/// Short names for common makers; others are looked up in PNP_IDS.
const VENDORS: [(&str, &str); 21] = [
    ("SKG", "KTC"), ("ACR", "Acer"), ("DEL", "Dell"), ("GSM", "LG"), ("SAM", "Samsung"),
    ("AUS", "ASUS"), ("ACI", "ASUS"), ("BNQ", "BenQ"), ("HPN", "HP"), ("HWP", "HP"),
    ("LEN", "Lenovo"), ("GBT", "Gigabyte"), ("PHL", "Philips"), ("VSC", "ViewSonic"),
    ("IVM", "iiyama"), ("ENC", "Eizo"), ("SNY", "Sony"), ("APP", "Apple"), ("XMI", "Xiaomi"),
    ("MSI", "MSI"), ("AOC", "AOC"),
];
/// What may look different while a monitor shows another device: its input, signal
/// frequencies and size, and a few undocumented values.
const SIGNS: [&str; 11] = ["60", "AC", "AE", "22", "32", "72", "A7", "BE", "D6", "E0", "E9"];
/// How long an input gets to show a picture. Monitors leave an empty one after 5-10 s.
const TRIAL: Duration = Duration::from_secs(14);
/// A monitor that reports its input has switched by then, or never will.
const REACTION: Duration = Duration::from_secs(5);
/// Order of a monitor whose position is not known (yet).
const NOWHERE: usize = 99;

fn data_dir() -> PathBuf {
    env::var_os("BALLISTA_DATA_DIR").unwrap_or_else(|| "/nonexistent".into()).into()
}

fn maker(code: &str) -> String {
    if let Some((_, name)) = VENDORS.iter().find(|(c, _)| *c == code) {
        return name.to_string();
    }
    let list = fs::read(PNP_IDS).unwrap_or_default();
    String::from_utf8_lossy(&list)
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .find(|(c, _)| *c == code)
        .map(|(_, name)| name.split_whitespace().take(2).collect::<Vec<_>>().join(" "))
        .unwrap_or_else(|| code.to_string())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    pub connector: String,
    pub vendor: String,
    pub model: String,
    /// Where it is on the desk, or its connector when unknown.
    pub place: String,
    /// Tells monitors apart, also between runs.
    pub key: String,
    /// The inputs we cycle through, in the monitor's own order: the ones that
    /// showed a picture at the last Rescan.
    pub inputs: Vec<(u8, String)>,
    pub current: Option<u8>,
    /// True when the monitor itself reported `current`.
    pub known: bool,
    pub present: bool,
    bus: String,
    order: usize,
    all_inputs: Vec<(u8, String)>,
    /// `all_inputs` without the ones the user ruled out.
    allowed: Vec<(u8, String)>,
    switched: bool,
}

impl Monitor {
    /// From "maker/serial/connector".
    #[cfg(test)]
    pub fn example(key: &str) -> Monitor {
        let parts: Vec<_> = key.split('/').collect();
        let text = format!("Display 1\n /dev/i2c-1\n DRM connector: card1-{}\n Monitor: {}::{}", parts[2], parts[0], parts[1]);
        parse_detect(&text, |_| None).remove(0)
    }

    pub fn name(&self) -> String {
        // Some models already start with the maker ("Dell AW2725DM").
        if self.model.to_lowercase().starts_with(&format!("{} ", self.vendor.to_lowercase())) {
            return self.model.clone();
        }
        format!("{} {}", self.vendor, self.model).trim().to_string()
    }

    pub fn title(&self) -> String {
        let place = if self.place.is_empty() { &self.connector } else { &self.place };
        if self.place.is_empty() && self.unplaced() {
            return self.name(); // the only monitor, and "i2c-4" tells nobody anything
        }
        format!("{} ({place})", self.name())
    }

    /// True when only the I2C bus is known, not the connector.
    fn unplaced(&self) -> bool {
        self.connector.starts_with("i2c-")
    }

    pub fn input_name(&self, value: Option<u8>) -> Option<&str> {
        self.all_inputs.iter().find(|(v, _)| Some(*v) == value).map(|(_, n)| n.as_str())
    }

    /// The input after the current one, wrapping around.
    pub fn next(&self) -> Option<&(u8, String)> {
        let at = self.inputs.iter().position(|(v, _)| Some(*v) == self.current);
        self.inputs.get(at.map_or(0, |i| (i + 1) % self.inputs.len()))
    }

    fn read_current(&mut self, last: &Map<String, Value>) {
        let (_, text) = run(&["ddcutil", "--bus", &self.bus, "getvcp", "60", "--terse"]);
        let got = parse_current(&text).filter(|v| self.input_name(Some(*v)).is_some());
        if got.is_some() {
            (self.current, self.known) = (got, true);
            return;
        }
        if self.known {
            return; // one failed read, e.g. while it is switching
        }
        // Never reported (some monitors always answer 0): use the last input we
        // set, else the first one matching the PC's own cable type.
        if self.input_name(self.current).is_none() {
            let saved = last.get(&self.key).and_then(Value::as_u64).and_then(|v| u8::try_from(v).ok());
            self.current = saved.filter(|v| self.input_name(Some(*v)).is_some()).or_else(|| self.likely_input());
        }
    }

    /// The first input matching the PC's own cable type.
    fn likely_input(&self) -> Option<u8> {
        let kind = match self.connector.split('-').next() {
            Some(kind) if !kind.starts_with("DP") => kind,
            _ => "DisplayPort",
        };
        self.allowed.iter().find(|(_, n)| n.starts_with(kind)).map(|(v, _)| *v)
    }

    /// Offers the inputs in `live`, or only the current one before any Rescan.
    fn offer(&mut self, live: Option<&Value>) {
        let live: Vec<u64> = live.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64).collect();
        let listed = |list: &[(u8, String)], keep: &dyn Fn(u8) -> bool| -> Vec<(u8, String)> {
            list.iter().filter(|(v, _)| keep(*v)).cloned().collect()
        };
        self.inputs = listed(&self.allowed, &|v| live.contains(&v.into()));
        if self.inputs.is_empty() {
            let now = if self.known { self.current } else { self.likely_input().or(self.current) };
            self.inputs = listed(&self.all_inputs, &|v| Some(v) == now);
        }
        if !self.known && !self.inputs.iter().any(|(v, _)| Some(*v) == self.current) {
            self.current = self.inputs.first().map(|(v, _)| *v);
        }
    }

    fn set_input(&self, value: u8) -> bool {
        run(&["ddcutil", "--bus", &self.bus, "--noverify", "setvcp", "60", &format!("0x{value:02x}")]).0
    }

    /// Reads the SIGNS; None when the monitor does not answer.
    fn look(&self) -> Option<Vec<String>> {
        let signs = if self.known { &SIGNS[..1] } else { &SIGNS[..] };
        let read = |sign: &&str| {
            let (ok, text) = run(&["ddcutil", "--bus", &self.bus, "getvcp", sign, "--terse"]);
            if ok { text.trim().to_string() } else { String::new() }
        };
        let first = read(&signs[0]);
        if first.is_empty() {
            return None;
        }
        Some([first].into_iter().chain(signs[1..].iter().map(read)).collect())
    }

    /// Switches to an input and watches whether the monitor stays there.
    fn try_input(&self, value: u8, name: &str, home: &[String], steady: &[bool]) -> Trial {
        if !self.set_input(value) {
            return Trial::Silent;
        }
        let differs = |now: &[String]| -> Vec<String> {
            let pairs = home.iter().zip(now).zip(steady);
            pairs.filter(|((a, b), steady)| **steady && a != b && !b.is_empty()).map(|((a, b), _)| format!("{a} -> {b}")).collect()
        };
        let start = Instant::now();
        let (mut seen, mut before, mut last) = (false, None, Trial::Empty);
        while start.elapsed() < TRIAL {
            sleep(Duration::from_millis(500));
            let now = self.look().map(|now| differs(&now));
            if before.as_ref() != Some(&now) {
                let text = match &now {
                    None => "no answer".into(),
                    Some(d) if d.is_empty() => "same as before".into(),
                    Some(d) => d.join(", "),
                };
                log!("{}: {name} after {:.1} s: {text}", self.title(), start.elapsed().as_secs_f32());
            }
            last = match &now {
                None => Trial::Silent,
                Some(d) if !d.is_empty() => Trial::Live,
                Some(_) if seen || (self.known && start.elapsed() > REACTION) => return Trial::Empty, // went back
                Some(_) => Trial::Empty,
            };
            seen |= last != Trial::Empty;
            before = Some(now);
        }
        last
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Trial {
    Live,
    /// The monitor went back by itself, or nothing about it changed.
    Empty,
    /// It stopped answering and did not come back.
    Silent,
}

/// Reads `ddcutil detect --terse`. Before 1.3 it never prints the connector, and
/// later versions leave it out when they cannot tell; `connector_of` gets the bus then.
fn parse_detect(text: &str, connector_of: impl Fn(&str) -> Option<String>) -> Vec<Monitor> {
    let mut found: Vec<Monitor> = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    for block in lines.split(|l| l.trim().is_empty()) {
        if !block.first().is_some_and(|l| l.trim_start().starts_with("Display")) {
            continue;
        }
        let after = |label: &str| block.iter().find_map(|l| Some(l.split_once(label)?.1.trim()));
        let digits = |t: &str| t.chars().take_while(char::is_ascii_digit).collect::<String>();
        let bus = after("/dev/i2c-").map(digits).filter(|b| !b.is_empty());
        let connector = after("DRM connector:").and_then(|c| c.split_whitespace().next()).filter(|c| c.contains('-'));
        let mut parts = after("Monitor:").unwrap_or_default().splitn(3, ':').map(str::trim);
        let (Some(bus), Some(code), Some(model), Some(serial)) =
            (bus, parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let connector = match connector.map(|c| (c, c.split_once('-'))) {
            Some((_, Some((card, name)))) if card.strip_prefix("card").is_some_and(|n| n.parse::<u32>().is_ok()) => name.into(),
            Some((name, _)) => name.to_string(),
            None => connector_of(&bus).unwrap_or_else(|| format!("i2c-{bus}")),
        };
        let mut monitor = Monitor {
            connector: connector.clone(),
            vendor: maker(code),
            model: model.to_string(),
            place: connector.clone(),
            key: String::new(),
            inputs: vec![],
            current: None,
            known: false,
            present: true,
            bus,
            order: NOWHERE,
            all_inputs: vec![],
            allowed: vec![],
            switched: false,
        };
        monitor.key = format!("{}/{serial}/{connector}", monitor.name());
        // Some models start with the maker's code ("LEN T2324pA"). Keys keep it, so
        // choices saved by older versions stay valid.
        if let Some(rest) = model.strip_prefix(code).and_then(|m| m.strip_prefix(' ')).map(str::trim).filter(|m| !m.is_empty()) {
            monitor.model = rest.to_string();
        }
        found.retain(|m| m.key != monitor.key);
        found.push(monitor);
    }
    // Bus numbers can change at every boot, so leave them out of the key where the
    // serial number is enough.
    let identity = |m: &Monitor| m.key.rsplit_once('/').map(|(i, _)| i.to_string()).unwrap_or_default();
    let identities: Vec<_> = found.iter().map(identity).collect();
    for (m, own) in found.iter_mut().zip(&identities) {
        if m.unplaced() && !own.ends_with('/') && identities.iter().filter(|i| *i == own).count() == 1 {
            m.key = format!("{own}/i2c");
        }
    }
    found
}

/// Reads the input list (feature 60) from `ddcutil capabilities`.
fn parse_inputs(text: &str) -> Vec<(u8, String)> {
    text.lines()
        .map(str::trim)
        .skip_while(|l| !l.starts_with("Feature: 60 "))
        .skip(1)
        .take_while(|l| !l.starts_with("Feature:"))
        .filter_map(|l| {
            let (value, name) = l.split_once(": ")?;
            let value = u8::from_str_radix(value, 16).ok().filter(|_| value.len() == 2)?;
            Some((value, name.trim().to_string()))
        })
        .collect()
}

/// Reads `ddcutil getvcp 60 --terse`, such as "VCP 60 SNC x0f".
fn parse_current(text: &str) -> Option<u8> {
    let (_, value) = text.split_once("VCP 60 SNC x")?;
    u8::from_str_radix(value.get(..2)?, 16).ok()
}

fn detect() -> (bool, Vec<Monitor>) {
    let (ok, text) = run(&["ddcutil", "detect", "--terse"]);
    (ok, if ok { parse_detect(&text, connector_of) } else { vec![] })
}

/// The connector an I2C bus belongs to, as far as the graphics driver tells.
fn connector_of(bus: &str) -> Option<String> {
    let device = format!("i2c-{bus}");
    let all = screens::connectors();
    let own = all.iter().find(|(_, folder)| folder.join(&device).exists());
    let linked = || all.iter().find(|(_, folder)| fs::canonicalize(folder.join("ddc")).is_ok_and(|p| p.ends_with(&device)));
    own.or_else(linked).map(|(name, _)| name.clone())
}

/// Connectors with a cable attached, leaving out laptop panels (no DDC/CI).
fn plugged_in() -> HashSet<String> {
    let connected = |folder: &PathBuf| fs::read_to_string(folder.join("status")).is_ok_and(|s| s.trim() == "connected");
    screens::connectors()
        .into_iter()
        .filter(|(name, folder)| !name.starts_with("eDP") && !name.starts_with("LVDS") && connected(folder))
        .map(|(name, _)| name)
        .collect()
}

/// Optional {"<monitor name>": ["<input name>", ...]}: cycle only these inputs.
fn inputs_in_use() -> HashMap<String, Vec<String>> {
    let path = data_dir().join("inputs_in_use.json");
    let Ok(text) = fs::read(&path) else {
        return HashMap::new();
    };
    let map = match serde_json::from_slice::<Map<String, Value>>(&text) {
        Ok(map) => map,
        Err(e) => {
            log!("ignoring {}: {e}", path.display());
            return HashMap::new();
        }
    };
    map.into_iter()
        .map(|(name, list)| {
            let list = list.as_array().into_iter().flatten().filter_map(|v| v.as_str().map(String::from));
            (name, list.collect())
        })
        .collect()
}

pub struct Monitors {
    pub items: Vec<Monitor>,
    pub scanned: Option<Instant>,
    /// The last scan found a monitor on every connected port.
    pub complete: bool,
    /// The last input we set, by monitor key.
    last: Map<String, Value>,
    /// The inputs that showed a picture at the last Rescan, by monitor key.
    live: Map<String, Value>,
}

fn load(name: &str) -> Map<String, Value> {
    fs::read(data_dir().join(name)).ok().and_then(|t| serde_json::from_slice(&t).ok()).unwrap_or_default()
}

fn save(name: &str, map: &Map<String, Value>) {
    if let Err(e) = fs::write(data_dir().join(name), Value::Object(map.clone()).to_string()) {
        log!("cannot save {name}: {e}");
    }
}

impl Monitors {
    pub fn new() -> Self {
        Monitors { items: vec![], scanned: None, complete: false, last: load("last_inputs.json"), live: load("live_inputs.json") }
    }

    /// Tries every input of one monitor and keeps those that show a picture. The
    /// screen goes dark meanwhile.
    pub fn check_inputs(&mut self, index: usize) {
        let Some(m) = self.items.get_mut(index).filter(|m| m.present && m.allowed.len() > 1) else {
            return;
        };
        let start = if m.known { m.current } else { m.likely_input().or(m.current) };
        let Some(start) = start else {
            return;
        };
        if !m.known {
            m.set_input(start); // it may be showing something else
            sleep(Duration::from_secs(4));
        }
        let Some(home) = m.look() else {
            log!("{}: not answering, inputs not checked", m.title());
            return;
        };
        sleep(Duration::from_secs(1));
        let steady: Vec<bool> = m.look().map(|again| home.iter().zip(&again).map(|(a, b)| a == b).collect()).unwrap_or_default();
        let mut live = vec![start];
        for (value, name) in m.allowed.clone().into_iter().filter(|(v, _)| *v != start) {
            let result = m.try_input(value, &name, &home, &steady);
            log!("{}: {name} is {result:?}", m.title());
            if result != Trial::Empty {
                live.push(value);
            }
            let back = m.set_input(start);
            sleep(Duration::from_secs(if result == Trial::Empty { 1 } else { 4 }));
            if !back || (result != Trial::Empty && m.look().is_none()) {
                log!("{}: cannot be switched back from {name}, stopped checking", m.title());
                break;
            }
        }
        m.current = Some(start);
        self.last.insert(m.key.clone(), start.into());
        self.live.insert(m.key.clone(), live.into());
        m.offer(self.live.get(&m.key));
        save("last_inputs.json", &self.last);
        save("live_inputs.json", &self.live);
    }

    /// Detects monitors. `asked` is true when the user pressed a key for it.
    pub fn scan(&mut self, asked: bool) {
        let plugged = plugged_in();
        let (mut ok, mut found) = detect();
        if found.len() < plugged.len() {
            sleep(Duration::from_secs(1)); // another program may have been using the bus
            let (again, more) = detect();
            ok |= again;
            found.retain(|m| more.iter().all(|n| n.key != m.key));
            found.extend(more);
        }
        let taken: HashSet<String> = found.iter().map(|m| m.connector.clone()).collect();
        let mut items = Vec::new();
        for mut old in self.items.drain(..) {
            if let Some(i) = found.iter().position(|m| m.key == old.key) {
                let new = found.remove(i);
                (old.bus, old.connector) = (new.bus, new.connector);
                old.present = true;
                items.push(old);
            } else if taken.contains(&old.connector) {
                // another monitor took its place
            } else if plugged.contains(&old.connector) || !ok || (old.switched && !asked) {
                // Showing another input can look like an unplug, so keep that
                // column to switch it back, until the user asks for a rescan.
                old.present = false;
                items.push(old);
            } else {
                log!("{}: gone", old.title());
            }
        }
        items.extend(found);

        let in_use = inputs_in_use();
        for m in items.iter_mut().filter(|m| m.present) {
            if m.all_inputs.is_empty() {
                m.all_inputs = parse_inputs(&run(&["ddcutil", "--bus", &m.bus, "capabilities"]).1);
            }
            // Before 2.1.2 the name could contain the maker's code, as the key still does.
            let wanted = in_use.get(&m.name()).or_else(|| in_use.get(m.key.rsplitn(3, '/').nth(2)?));
            m.allowed = m.all_inputs.clone();
            m.allowed.retain(|(_, name)| wanted.is_some_and(|w| w.contains(name)));
            if m.allowed.is_empty() {
                m.allowed = m.all_inputs.clone();
            }
            m.read_current(&self.last);
            m.offer(self.live.get(&m.key));
        }
        // The desktop closes the gap while a monitor is away, so keep the places
        // everyone had, unless a new monitor needs one.
        if items.iter().all(|m| m.present) || items.iter().any(|m| m.order == NOWHERE) {
            let places = arrange(&screens::screens().1);
            for m in items.iter_mut().filter(|m| m.present) {
                (m.order, m.place) = match places.iter().position(|(c, _)| *c == m.connector) {
                    Some(i) => (i, places[i].1.clone()),
                    None => (NOWHERE, m.connector.clone()),
                };
            }
        }
        if let [only] = &mut items[..]
            && only.unplaced()
        {
            only.place.clear();
        }
        self.complete = items.iter().filter(|m| m.present).count() >= plugged.len();
        items.sort_by(|a, b| (a.order, &a.connector).cmp(&(b.order, &b.connector)));
        self.items = items;
        self.scanned = Some(Instant::now());
        let list: Vec<_> = self
            .items
            .iter()
            .map(|m| {
                let away = if m.present { "" } else { ", not answering" };
                format!("{} on {}, {} input(s){away}", m.title(), m.connector, m.inputs.len())
            })
            .collect();
        log!("monitors: {}", if list.is_empty() { "none".into() } else { list.join("; ") });
    }

    /// Reads every monitor again; true when a label needs redrawing. Monitors
    /// leave an input without a signal by themselves after a while.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        for m in self.items.iter_mut().filter(|m| m.present) {
            let before = (m.current, m.known);
            m.read_current(&self.last);
            if (m.current, m.known) != before {
                changed = true;
                log!("{}: now on {}", m.title(), m.input_name(m.current).unwrap_or("unknown"));
            }
        }
        changed
    }

    /// Switches a monitor to its next input; false when that failed.
    pub fn cycle(&mut self, key: &str) -> bool {
        let Some(m) = self.items.iter_mut().find(|m| m.key == key) else {
            return false;
        };
        if m.inputs.len() < 2 {
            log!("{} has no other input", m.title());
            return false;
        }
        if m.known {
            m.read_current(&self.last); // may have been changed with its own buttons
        }
        let Some((value, name)) = m.next().cloned() else {
            return false;
        };
        log!("{}: switching to {name} (0x{value:02x})", m.title());
        if !m.set_input(value) {
            return false;
        }
        (m.current, m.switched) = (Some(value), true);
        self.last.insert(m.key.clone(), value.into());
        save("last_inputs.json", &self.last);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_output() {
        let text = "Display 1\n   I2C bus:          /dev/i2c-9\n   DRM connector:    card1-HDMI-A-1\n   \
                    Monitor:          ACR:KA242Y:123\n\nInvalid display\n   I2C bus: /dev/i2c-4\n   \
                    DRM connector: card1-DP-9\n   Monitor: X:Y:Z\n   \nDisplay 2\n   I2C bus:  /dev/i2c-11\n   \
                    DRM connector:    card0-DP-2\n   Monitor:          SKG:H32S17:\n";
        let found = parse_detect(text, |_| None);
        let got: Vec<_> = found.iter().map(|m| (m.key.as_str(), m.bus.as_str())).collect();
        assert_eq!(got, [("Acer KA242Y/123/HDMI-A-1", "9"), ("KTC H32S17//DP-2", "11")]);
    }

    #[test]
    fn detect_output_without_connector() {
        // ddcutil 1.2.2 (Linux Mint 21)
        let text = "Display 1\n   I2C bus:  /dev/i2c-4\n   Monitor:             LEN:T2324pA:V1234\n\n\
                    Display 2\n   I2C bus:  /dev/i2c-5\n   Monitor:             LEN:T2324pA:V5678\n";
        let found = parse_detect(text, |bus| (bus == "4").then(|| "HDMI-A-1".into()));
        let got: Vec<_> = found.iter().map(|m| (m.key.as_str(), m.bus.as_str())).collect();
        assert_eq!(got, [("Lenovo T2324pA/V1234/HDMI-A-1", "4"), ("Lenovo T2324pA/V5678/i2c", "5")]);
        assert_eq!(found[1].title(), "Lenovo T2324pA (i2c-5)");
    }

    #[test]
    fn maker_code_in_model() {
        // ddcutil 1.4.1 on Linux Mint 22
        let text = "Display 1\n   I2C bus:          /dev/i2c-4\n   Monitor:          LEN:LEN T2324pA:V1554226\n";
        let mut m = parse_detect(text, |_| None).remove(0);
        assert_eq!((m.name().as_str(), m.key.as_str()), ("Lenovo T2324pA", "Lenovo LEN T2324pA/V1554226/i2c"));
        m.place.clear();
        assert_eq!(m.title(), "Lenovo T2324pA");
    }

    #[test]
    fn twins_on_unknown_connectors() {
        let text = "Display 1\n /dev/i2c-4\n Monitor: LEN:A:0\n\nDisplay 2\n /dev/i2c-5\n Monitor: LEN:A:0\n\n\
                    Display 3\n /dev/i2c-6\n Monitor: LEN:B:\n";
        let keys: Vec<_> = parse_detect(text, |_| None).into_iter().map(|m| m.key).collect();
        assert_eq!(keys, ["Lenovo A/0/i2c-4", "Lenovo A/0/i2c-5", "Lenovo B//i2c-6"]);
    }

    #[test]
    fn maker_is_not_repeated() {
        assert_eq!(Monitor::example("DEL/1/DP-1").name(), "Dell");
        let named = |model: &str| Monitor { model: model.into(), ..Monitor::example("DEL/1/DP-1") }.name();
        assert_eq!([named("Dell AW2725DM"), named("U2720Q")], ["Dell AW2725DM", "Dell U2720Q"]);
    }

    #[test]
    fn capabilities_output() {
        let text = String::from_utf8_lossy(
            b"VCP Features:\n   Feature: 10 (Brightness)\n   Feature: 60 (Input Source)\n      Values:\n         \
              0f: DisplayPort-1\n         11: HDMI-1\n         1b: Unrecognized value\n   Feature: EC (\xff\xfe)\n      \
              Values:\n         01: No\n   Feature: F5 (\xa0)\n",
        )
        .into_owned();
        let want = [(0x0f, "DisplayPort-1"), (0x11, "HDMI-1"), (0x1b, "Unrecognized value")];
        assert_eq!(parse_inputs(&text), want.map(|(v, n)| (v, n.to_string())));
        assert!(parse_inputs("garbage").is_empty());
    }

    #[test]
    fn current_input() {
        assert_eq!(parse_current("VCP 60 SNC x0f\n"), Some(0x0f));
        assert_eq!(parse_current("VCP 60 SNC x"), None);
        assert_eq!(parse_current("VCP 60 ERR"), None);
    }

    #[test]
    fn offers_live_inputs() {
        let mut m = Monitor::example("KTC/1/DP-2");
        m.all_inputs = vec![(17, "HDMI-1".into()), (18, "HDMI-2".into()), (15, "DisplayPort-1".into())];
        m.allowed = m.all_inputs.clone();
        let offered = |m: &mut Monitor, live: Option<Value>| {
            m.offer(live.as_ref());
            m.inputs.iter().map(|(v, _)| *v).collect::<Vec<_>>()
        };
        assert_eq!(offered(&mut m, None), [15]);
        assert_eq!(m.current, Some(15));
        assert_eq!(offered(&mut m, Some(vec![15, 17].into())), [17, 15]);
        assert_eq!(m.next().unwrap().0, 17);
        assert_eq!(offered(&mut m, Some(vec![99].into())), [15]);
        (m.known, m.current) = (true, Some(18)); // shown by its own buttons
        assert_eq!(offered(&mut m, Some(vec![15, 17].into())), [17, 15]);
        assert_eq!(m.input_name(m.current), Some("HDMI-2"));
    }

    #[test]
    fn next_input_wraps() {
        let mut m = parse_detect("Display 1\n /dev/i2c-1\n DRM connector: card1-DP-1\n Monitor: DEL:U27:1", |_| None).remove(0);
        assert_eq!(m.next(), None);
        m.inputs = vec![(1, "a".into()), (2, "b".into())];
        assert_eq!(m.next().unwrap().0, 1);
        m.current = Some(1);
        assert_eq!(m.next().unwrap().0, 2);
        m.current = Some(2);
        assert_eq!(m.next().unwrap().0, 1);
    }
}
