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

#[derive(Clone, Debug)]
pub struct Monitor {
    pub connector: String,
    pub vendor: String,
    pub model: String,
    /// Where it is on the desk, or its connector when unknown.
    pub place: String,
    /// Tells monitors apart, also between runs.
    pub key: String,
    /// The inputs we cycle through, in the monitor's own order.
    pub inputs: Vec<(u8, String)>,
    pub current: Option<u8>,
    /// True when the monitor itself reported `current`.
    pub known: bool,
    pub present: bool,
    bus: String,
    order: usize,
    all_inputs: Vec<(u8, String)>,
    switched: bool,
}

impl Monitor {
    fn name(&self) -> String {
        format!("{} {}", self.vendor, self.model).trim().to_string()
    }

    fn title(&self) -> String {
        let place = if self.place.is_empty() { &self.connector } else { &self.place };
        format!("{} ({place})", self.name())
    }

    pub fn input_name(&self, value: Option<u8>) -> Option<&str> {
        self.inputs.iter().find(|(v, _)| Some(*v) == value).map(|(_, n)| n.as_str())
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
            let kind = match self.connector.split('-').next() {
                Some(kind) if !kind.starts_with("DP") => kind,
                _ => "DisplayPort",
            };
            self.current = saved
                .filter(|v| self.input_name(Some(*v)).is_some())
                .or_else(|| self.inputs.iter().find(|(_, n)| n.starts_with(kind)).map(|(v, _)| *v));
        }
    }
}

/// Reads `ddcutil detect --terse`.
fn parse_detect(text: &str) -> Vec<Monitor> {
    let mut found: Vec<Monitor> = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    for block in lines.split(|l| l.trim().is_empty()) {
        if !block.first().is_some_and(|l| l.trim_start().starts_with("Display")) {
            continue;
        }
        let after = |label: &str| block.iter().find_map(|l| Some(l.split_once(label)?.1.trim()));
        let digits = |t: &str| t.chars().take_while(char::is_ascii_digit).collect::<String>();
        let bus = after("/dev/i2c-").map(digits).filter(|b| !b.is_empty());
        let connector = after("DRM connector:").and_then(|c| c.split_whitespace().next());
        let mut parts = after("Monitor:").unwrap_or_default().splitn(3, ':').map(str::trim);
        let (Some(bus), Some(connector), Some(code), Some(model), Some(serial)) =
            (bus, connector, parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let connector = match connector.split_once('-') {
            Some((card, name)) if card.strip_prefix("card").is_some_and(|n| n.parse::<u32>().is_ok()) => name,
            _ => connector,
        };
        let mut monitor = Monitor {
            connector: connector.to_string(),
            vendor: maker(code),
            model: model.to_string(),
            place: connector.to_string(),
            key: String::new(),
            inputs: vec![],
            current: None,
            known: false,
            present: true,
            bus,
            order: NOWHERE,
            all_inputs: vec![],
            switched: false,
        };
        monitor.key = format!("{}/{serial}/{connector}", monitor.name());
        found.retain(|m| m.key != monitor.key);
        found.push(monitor);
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
    (ok, if ok { parse_detect(&text) } else { vec![] })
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
    /// The last input we set, by monitor key.
    last: Map<String, Value>,
}

impl Monitors {
    pub fn new() -> Self {
        let last = fs::read(data_dir().join("last_inputs.json")).ok();
        let last = last.and_then(|t| serde_json::from_slice(&t).ok()).unwrap_or_default();
        Monitors { items: vec![], scanned: None, last }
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
                old.bus = found.remove(i).bus;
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
            let wanted = in_use.get(&m.name());
            m.inputs = m.all_inputs.clone();
            m.inputs.retain(|(_, name)| wanted.is_some_and(|w| w.contains(name)));
            if m.inputs.is_empty() {
                m.inputs = m.all_inputs.clone();
            }
            m.read_current(&self.last);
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
        let hex = format!("0x{value:02x}");
        if !run(&["ddcutil", "--bus", &m.bus, "--noverify", "setvcp", "60", &hex]).0 {
            return false;
        }
        (m.current, m.switched) = (Some(value), true);
        self.last.insert(m.key.clone(), value.into());
        let text = Value::Object(self.last.clone()).to_string();
        if let Err(e) = fs::write(data_dir().join("last_inputs.json"), text) {
            log!("cannot save state: {e}");
        }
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
        let found = parse_detect(text);
        let got: Vec<_> = found.iter().map(|m| (m.key.as_str(), m.bus.as_str())).collect();
        assert_eq!(got, [("Acer KA242Y/123/HDMI-A-1", "9"), ("KTC H32S17//DP-2", "11")]);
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
    fn next_input_wraps() {
        let mut m = parse_detect("Display 1\n /dev/i2c-1\n DRM connector: card1-DP-1\n Monitor: DEL:U27:1").remove(0);
        assert_eq!(m.next(), None);
        m.inputs = vec![(1, "a".into()), (2, "b".into())];
        assert_eq!(m.next().unwrap().0, 1);
        m.current = Some(1);
        assert_eq!(m.next().unwrap().0, 2);
        m.current = Some(2);
        assert_eq!(m.next().unwrap().0, 1);
    }
}
