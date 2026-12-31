//! Asks the desktop where each screen is: {connector: rectangle}.

use crate::{layout::Rect, log, run};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::Duration,
};

pub const DRM: &str = "/sys/class/drm";

/// Every connector the kernel knows, as (name such as "DP-1", its folder).
pub fn connectors() -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    for entry in fs::read_dir(DRM).into_iter().flatten().flatten() {
        let folder = entry.file_name().to_string_lossy().into_owned();
        if let Some((card, name)) = folder.split_once('-')
            && card.starts_with("card")
        {
            found.push((name.to_string(), entry.path()));
        }
    }
    found
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

fn u32_at(body: &[u8], at: usize) -> io::Result<u32> {
    let bytes = body.get(at..at + 4).ok_or_else(|| bad("short Wayland message"))?;
    Ok(u32::from_ne_bytes(bytes.try_into().unwrap()))
}

fn string_at(body: &[u8], at: usize) -> io::Result<String> {
    let len = u32_at(body, at)? as usize; // counts the closing NUL
    let bytes = body.get(at + 4..(at + 3 + len).max(at + 4)).ok_or_else(|| bad("short Wayland string"))?;
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

struct Wayland {
    stream: UnixStream,
    buffer: Vec<u8>,
}

impl Wayland {
    fn send(&mut self, object: u32, opcode: u32, body: &[u8]) -> io::Result<()> {
        let mut message = Vec::with_capacity(8 + body.len());
        message.extend(object.to_ne_bytes());
        message.extend((((8 + body.len()) as u32) << 16 | opcode).to_ne_bytes());
        message.extend(body);
        self.stream.write_all(&message)
    }

    fn bind(&mut self, number: u32, interface: &str, version: u32, new: u32) -> io::Result<()> {
        let mut body = number.to_ne_bytes().to_vec();
        body.extend((interface.len() as u32 + 1).to_ne_bytes());
        body.extend(interface.as_bytes());
        body.push(0);
        body.resize(body.len().next_multiple_of(4), 0);
        body.extend(version.to_ne_bytes());
        body.extend(new.to_ne_bytes());
        self.send(2, 0, &body)
    }

    /// Everything sent until the compositor has handled our requests so far.
    fn events(&mut self, callback: u32) -> io::Result<Vec<(u32, u32, Vec<u8>)>> {
        self.send(1, 0, &callback.to_ne_bytes())?;
        let mut events = Vec::new();
        loop {
            while self.buffer.len() < 8 || self.buffer.len() < (u32_at(&self.buffer, 4)? >> 16) as usize {
                let mut chunk = [0; 4096];
                match self.stream.read(&mut chunk)? {
                    0 => return Err(bad("compositor closed the connection")),
                    n => self.buffer.extend(&chunk[..n]),
                }
            }
            let (object, word) = (u32_at(&self.buffer, 0)?, u32_at(&self.buffer, 4)?);
            let size = (word >> 16) as usize;
            if size < 8 {
                return Err(bad("broken Wayland message"));
            }
            let body = self.buffer[8..size].to_vec();
            self.buffer.drain(..size);
            match (object, word & 0xffff) {
                (1, 0) => return Err(bad(&format!("Wayland error: {}", String::from_utf8_lossy(&body)))),
                (o, _) if o == callback => return Ok(events),
                (o, opcode) => events.push((o, opcode, body)),
            }
        }
    }
}

/// A minimal Wayland client that works with any compositor: list the outputs,
/// then ask xdg-output for each one's logical rectangle (scaling and rotation
/// already applied).
fn wayland() -> io::Result<Vec<(String, Rect)>> {
    let Some(display) = env::var_os("WAYLAND_DISPLAY").filter(|d| !d.is_empty()) else {
        return Ok(vec![]);
    };
    let path = Path::new(&env::var_os("XDG_RUNTIME_DIR").unwrap_or_default()).join(display);
    let stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let mut wayland = Wayland { stream, buffer: vec![] };

    wayland.send(1, 1, &2u32.to_ne_bytes())?; // get_registry
    let (mut outputs, mut manager) = (Vec::new(), None);
    for (object, opcode, body) in wayland.events(3)? {
        if (object, opcode) == (2, 0) {
            let number = u32_at(&body, 0)?;
            let version = u32_at(&body, body.len().saturating_sub(4))?;
            match string_at(&body, 4)?.as_str() {
                "wl_output" => outputs.push((number, version.min(4))),
                "zxdg_output_manager_v1" => manager = Some((number, version.min(3))),
                _ => {}
            }
        }
    }
    let Some((number, version)) = manager else {
        return Ok(vec![]);
    };
    wayland.bind(number, "zxdg_output_manager_v1", version, 4)?;
    // Objects from 5 on come in pairs: wl_output, then its xdg_output.
    for (i, (number, version)) in outputs.iter().enumerate() {
        let new = 5 + 2 * i as u32;
        wayland.bind(*number, "wl_output", *version, new)?;
        wayland.send(4, 1, &[(new + 1).to_ne_bytes(), new.to_ne_bytes()].concat())?; // get_xdg_output
    }

    #[derive(Default, Clone)]
    struct Output {
        name: Option<String>,
        position: Option<[i32; 2]>,
        size: Option<[i32; 2]>,
    }
    let mut found = vec![Output::default(); outputs.len()];
    let pair = |b: &[u8]| Ok::<_, io::Error>([u32_at(b, 0)? as i32, u32_at(b, 4)? as i32]);
    for (object, opcode, body) in wayland.events(5 + 2 * outputs.len() as u32)? {
        let Some(output) = object.checked_sub(5).and_then(|i| found.get_mut(i as usize / 2)) else {
            continue;
        };
        match (object % 2, opcode) {
            (1, 4) => output.name = Some(string_at(&body, 0)?), // wl_output.name
            (0, 0) => output.position = Some(pair(&body)?),
            (0, 1) => output.size = Some(pair(&body)?),
            (0, 3) if output.name.is_none() => output.name = Some(string_at(&body, 0)?),
            _ => {}
        }
    }
    Ok(found
        .into_iter()
        .filter_map(|o| {
            let ([x, y], [w, h]) = (o.position?, o.size?);
            (w > 0 && h > 0).then_some((o.name?, [x, y, w, h]))
        })
        .collect())
}

/// "1920x1080+0+0" -> x, y, width, height
fn geometry(text: &str) -> Option<Rect> {
    let (w, rest) = text.split_once('x')?;
    let mut numbers = rest.split('+').map(str::parse);
    let (h, x, y) = (numbers.next()?.ok()?, numbers.next()?.ok()?, numbers.next()?.ok()?);
    Some([x, y, w.parse().ok()?, h])
}

/// Reads `xrandr --verbose`. X drivers name connectors their own way, so match
/// them to the kernel's names by the monitor's EDID.
fn parse_xrandr(text: &str, kernel: &[(String, Vec<u8>)]) -> Vec<(String, Rect)> {
    let mut found: Vec<(String, Rect, Vec<u8>)> = Vec::new();
    let (mut skipping, mut in_edid) = (true, false);
    for line in text.lines() {
        if !line.starts_with(char::is_whitespace) {
            let mut parts = line.split_whitespace();
            let name = parts.next().unwrap_or_default();
            let connected = parts.next() == Some("connected");
            let place = parts.find(|p| *p != "primary").and_then(geometry).filter(|_| connected);
            skipping = place.is_none();
            in_edid = false;
            if let Some(rect) = place {
                found.push((name.to_string(), rect, vec![]));
            }
        } else if !skipping {
            let line = line.trim();
            if in_edid && line.len() == 32 && line.bytes().all(|b| b.is_ascii_hexdigit()) {
                let bytes = (0..16).filter_map(|i| u8::from_str_radix(&line[2 * i..2 * i + 2], 16).ok());
                found.last_mut().unwrap().2.extend(bytes);
            } else {
                in_edid = line == "EDID:";
            }
        }
    }
    found
        .into_iter()
        .map(|(name, rect, mut edid)| {
            edid.truncate(128);
            let same: Vec<_> = kernel.iter().filter(|(_, e)| !edid.is_empty() && *e == edid).collect();
            let name = match (same.as_slice(), name.strip_prefix("HDMI-")) {
                ([(kernel_name, _)], _) => kernel_name.clone(),
                (_, Some(n)) if n.bytes().all(|b| b.is_ascii_digit()) => format!("HDMI-A-{n}"),
                _ => name,
            };
            (name, rect)
        })
        .collect()
}

fn x11() -> io::Result<Vec<(String, Rect)>> {
    if env::var_os("DISPLAY").is_none_or(|d| d.is_empty()) {
        return Ok(vec![]);
    }
    let kernel: Vec<_> = connectors()
        .into_iter()
        .filter_map(|(name, folder)| {
            let mut edid = fs::read(folder.join("edid")).ok().filter(|e| !e.is_empty())?;
            edid.truncate(128);
            Some((name, edid))
        })
        .collect();
    Ok(parse_xrandr(&run(&["xrandr", "--current", "--verbose"]).1, &kernel))
}

/// Returns where the answer came from and every screen's rectangle.
pub fn screens() -> (Option<&'static str>, Vec<(String, Rect)>) {
    type Reader = fn() -> io::Result<Vec<(String, Rect)>>;
    for (source, read) in [("Wayland", wayland as Reader), ("xrandr", x11)] {
        match read() {
            Ok(found) if !found.is_empty() => {
                let unique: BTreeMap<_, _> = found.into_iter().collect();
                return (Some(source), unique.into_iter().collect());
            }
            Ok(_) => {}
            Err(e) => log!("{source} gave no screen positions: {e}"),
        }
    }
    (None, vec![])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xrandr() {
        let hex = "00ffffffffffff000472";
        let edid = format!("{hex}{}", "11".repeat(16 - hex.len() / 2));
        let text = format!(
            "Screen 0: minimum 8 x 8, current 3840 x 1080\n\
             HDMI-0 connected primary 1920x1080+0+0 (0x1) normal (normal left)\n\tEDID: \n\t\t{edid}\n\t\t{edid}\n\tBorderDimensions: 4\n\
             HDMI-1 connected 1920x1080+-1920+0 (0x1) normal\n\
             DP-3 connected (normal left inverted)\n\
             DP-4 disconnected (normal left)\n\tEDID:\n\t\t{edid}\n"
        );
        let bytes: Vec<u8> = (0..16).map(|i| u8::from_str_radix(&edid[2 * i..2 * i + 2], 16).unwrap()).collect();
        let kernel = vec![("DP-1".to_string(), [bytes.clone(), bytes].concat())];
        assert_eq!(
            parse_xrandr(&text, &kernel),
            vec![("DP-1".to_string(), [0, 0, 1920, 1080]), ("HDMI-A-1".to_string(), [-1920, 0, 1920, 1080])]
        );
    }

    #[test]
    fn broken_wayland_strings() {
        assert!(string_at(&[200, 0, 0, 0, b'a'], 0).is_err());
        assert_eq!(string_at(&[0, 0, 0, 0], 0).unwrap(), "");
        assert_eq!(string_at(&[3, 0, 0, 0, b'D', b'P', 0, 0], 0).unwrap(), "DP");
    }
}
