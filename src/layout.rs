//! Names each screen's place ("Top Left") from its position on the desktop.

/// x, y, width, height
pub type Rect = [i32; 4];

/// Names for `count` positions along one axis.
fn words(count: usize, [first, middle, last]: [&str; 3]) -> Vec<String> {
    match count {
        1 => vec![String::new()],
        2 => vec![first.into(), last.into()],
        3 => vec![first.into(), middle.into(), last.into()],
        4 => vec![first.into(), format!("{middle} {first}"), format!("{middle} {last}"), last.into()],
        _ => (1..=count).map(|i| i.to_string()).collect(),
    }
}

/// Groups screens into rows (axis 1) or columns (axis 0). Screens share a band
/// when they overlap by over a quarter of the smaller one, so slightly
/// misaligned monitors still count as one row.
fn bands(screens: &[(String, Rect)], axis: usize) -> Vec<Vec<(String, Rect)>> {
    let span = |r: &Rect| (i64::from(r[axis]), i64::from(r[axis + 2]));
    let mut groups: Vec<Vec<(String, Rect)>> = Vec::new();
    for screen in screens {
        let (lo, size) = span(&screen.1);
        let (touching, mut rest): (Vec<_>, Vec<_>) = groups.into_iter().partition(|g| {
            g.iter().any(|(_, r)| {
                let (other, other_size) = span(r);
                let overlap = (lo + size).min(other + other_size) - lo.max(other);
                overlap * 4 > size.min(other_size)
            })
        });
        let mut group: Vec<_> = touching.into_iter().flatten().collect();
        group.push(screen.clone());
        rest.push(group);
        groups = rest;
    }
    groups.sort_by_key(|g| g.iter().map(|(_, r)| r[axis]).min());
    groups
}

/// Returns (name, vertical words, horizontal words) in reading order.
fn split(screens: &[(String, Rect)]) -> Vec<(String, Vec<String>, Vec<String>)> {
    if screens.is_empty() {
        return vec![];
    }
    if let [(name, _)] = screens {
        return vec![(name.clone(), vec![], vec![])];
    }
    for (axis, names) in [(1, ["Top", "Middle", "Bottom"]), (0, ["Left", "Center", "Right"])] {
        let groups = bands(screens, axis);
        if groups.len() > 1 {
            let mut out = Vec::new();
            for (word, group) in words(groups.len(), names).into_iter().zip(&groups) {
                for (name, mut vertical, mut horizontal) in split(group) {
                    let part = if axis == 1 { &mut vertical } else { &mut horizontal };
                    part.insert(0, word.clone());
                    out.push((name, vertical, horizontal));
                }
            }
            return out;
        }
    }
    let mut order = screens.to_vec(); // e.g. mirrored
    order.sort_by_key(|(_, r)| (r[1], r[0]));
    order.into_iter().enumerate().map(|(i, (name, _))| (name, vec![], vec![format!("#{}", i + 1)])).collect()
}

/// Returns (name, "Top Left") in reading order: top to bottom, then left to right.
pub fn arrange(screens: &[(String, Rect)]) -> Vec<(String, String)> {
    let mut sorted = screens.to_vec();
    sorted.sort();
    split(&sorted).into_iter().map(|(name, v, h)| (name, [v, h].concat().join(" "))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(screens: &[(&str, Rect)], want: &str) {
        let screens: Vec<_> = screens.iter().map(|(n, r)| (n.to_string(), *r)).collect();
        let got: Vec<_> = arrange(&screens).iter().map(|(n, p)| format!("{n} {p}")).collect();
        assert_eq!(got.join(","), want);
    }

    fn hd(x: i32, y: i32) -> Rect {
        [x, y, 1920, 1080]
    }

    #[test]
    fn rows() {
        check(&[("a", hd(0, 0))], "a ");
        check(&[("b", hd(1920, 0)), ("a", hd(0, 0))], "a Left,b Right");
        check(&[("a", hd(-1920, 0)), ("b", hd(0, 0))], "a Left,b Right");
        check(&[("a", [0, 0, 1536, 864]), ("k", [1536, 0, 2048, 1152]), ("b", [3584, 0, 1536, 864])],
              "a Left,k Center,b Right");
        check(&[("a", hd(0, 300)), ("b", hd(1920, 0)), ("c", hd(3840, 420))], "a Left,b Center,c Right");
        check(&[("a", hd(0, 0)), ("b", hd(1920, 0)), ("c", hd(3840, 0)), ("d", hd(5760, 0))],
              "a Left,b Center Left,c Center Right,d Right");
    }

    #[test]
    fn stacks() {
        check(&[("a", hd(0, 0)), ("b", hd(0, 1080))], "a Top,b Bottom");
        check(&[("a", hd(0, 0)), ("b", hd(0, 1080)), ("c", hd(0, 2160))], "a Top,b Middle,c Bottom");
    }

    #[test]
    fn mixed() {
        check(&[("t", hd(960, 0)), ("l", hd(0, 1080)), ("r", hd(1920, 1080))],
              "t Top,l Bottom Left,r Bottom Right");
        check(&[("l", hd(0, 0)), ("r", hd(1920, 0)), ("b", hd(960, 1080))],
              "l Top Left,r Top Right,b Bottom");
        for shift in [0, 40] {
            check(&[("a", hd(0, 0)), ("b", hd(1920, shift)), ("c", hd(0, 1080)), ("d", hd(1920, 1080 + shift))],
                  "a Top Left,b Top Right,c Bottom Left,d Bottom Right");
        }
        check(&[("p", [0, 0, 1080, 1920]), ("t", [1080, 0, 1920, 960]), ("b", [1080, 960, 1920, 960])],
              "p Left,t Top Right,b Bottom Right");
        check(&[("t", hd(1920, 0)), ("a", hd(0, 1080)), ("b", hd(1920, 1080)), ("c", hd(3840, 1080))],
              "t Top,a Bottom Left,b Bottom Center,c Bottom Right");
        check(&[("a", hd(0, 0)), ("b", hd(0, 0))], "a #1,b #2");
        check(&[], "");
    }
}
