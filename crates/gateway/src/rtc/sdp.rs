//! Narrow SDP adaptations for the native TS client. No SDP, addresses or media are logged.
use std::collections::{BTreeMap, BTreeSet};
pub(super) type Profiles = BTreeMap<String, String>;
fn lines(s: &str) -> (Vec<&str>, &str) {
    (
        s.split('\n')
            .map(|v| v.strip_suffix('\r').unwrap_or(v))
            .collect(),
        if s.contains("\r\n") { "\r\n" } else { "\n" },
    )
}
fn attr<'a>(s: &'a str, k: &str) -> Option<(&'a str, &'a str)> {
    let (n, pt) = s.split_once(':')?;
    if !n.eq_ignore_ascii_case(k) {
        return None;
    }
    let (pt, p) = pt.split_once(' ')?;
    // RTP payload type is seven bits. Never retain arbitrary attacker-controlled keys per viewer.
    (pt.len() <= 3
        && pt.bytes().all(|b| b.is_ascii_digit())
        && pt.parse::<u8>().is_ok_and(|n| n < 128))
    .then_some((pt, p))
}
fn profile(p: &str) -> Option<usize> {
    let i = p.to_ascii_lowercase().rfind("profile-level-id=")? + "profile-level-id=".len();
    p.as_bytes()
        .get(i..i + 6)?
        .iter()
        .all(u8::is_ascii_hexdigit)
        .then_some(i)
}
enum Mode<'a> {
    Watch,
    Share,
    Restore(&'a Profiles),
    Send(&'a Profiles),
}
fn mend(s: &str, mode: Mode<'_>) -> (String, Profiles) {
    let (lines, eol) = lines(s);
    let h264: BTreeSet<_> = lines
        .iter()
        .filter_map(|s| attr(s, "a=rtpmap"))
        .filter(|(_, codec)| {
            codec
                .get(..5)
                .is_some_and(|s| s.eq_ignore_ascii_case("H264/"))
        })
        .map(|(pt, _)| pt)
        .collect();
    let mut result = Vec::with_capacity(lines.len());
    let mut original = Profiles::new();
    let mut listed = None;
    for line in &lines {
        if matches!(mode, Mode::Share) {
            if let Some(media) = line.strip_prefix("m=") {
                listed = Some(
                    media
                        .split_ascii_whitespace()
                        .skip(3)
                        .collect::<BTreeSet<_>>(),
                );
            }
            if line.starts_with("a=extmap:") && line.contains("urn:3gpp:video-orientation") {
                continue;
            }
            if let Some((pt, _)) = ["a=rtcp-fb", "a=fmtp", "a=rtpmap"]
                .iter()
                .find_map(|k| attr(line, k))
                && listed.as_ref().is_some_and(|l| !l.contains(pt))
            {
                continue;
            }
        }
        let mut changed = (*line).to_owned();
        if let Some((pt, params)) = attr(line, "a=fmtp") {
            let offset = line.len() - params.len();
            if let Some(i) = profile(params) {
                let value = &params[i..i + 6];
                let prefix = &value[..4];
                let replace = match mode {
                    Mode::Watch if prefix.eq_ignore_ascii_case("640c") => {
                        Some(format!("42e0{}", &value[4..]))
                    }
                    Mode::Share if h264.contains(pt) && !prefix.eq_ignore_ascii_case("640c") => {
                        Some(format!("640c{}", &value[4..]))
                    }
                    Mode::Restore(p) | Mode::Send(p) => p.get(pt).cloned(),
                    _ => None,
                };
                if let Some(v) = replace {
                    if matches!(mode, Mode::Watch | Mode::Share) {
                        original.insert(pt.to_owned(), value.to_owned());
                    }
                    changed.replace_range(offset + i..offset + i + 6, &v);
                }
            }
            if matches!(mode, Mode::Send(_)) && h264.contains(pt) {
                let mut items = vec!["level-asymmetry-allowed=1".to_string()];
                for param in changed[offset..].split(';').map(str::trim).filter(|p| {
                    !p.is_empty()
                        && !p
                            .to_ascii_lowercase()
                            .starts_with("level-asymmetry-allowed=")
                }) {
                    let mut item = param.to_owned();
                    if let Some(i) = profile(param)
                        && i + 6 == param.len()
                        && u8::from_str_radix(&param[i + 4..], 16).is_ok_and(|l| l < 0x34)
                    {
                        item.replace_range(i + 4.., "34");
                    }
                    items.push(item);
                }
                changed.replace_range(offset.., &items.join(";"));
            }
        }
        result.push(changed);
    }
    (result.join(eol), original)
}
pub(super) fn share(s: &str) -> (String, Profiles) {
    mend(s, Mode::Share)
}
pub(super) fn watch(s: &str) -> (String, Profiles) {
    mend(s, Mode::Watch)
}
pub(super) fn viewer_answer(s: &str, p: &Profiles) -> String {
    mend(s, Mode::Send(p)).0
}
pub(super) fn answer(s: &str, p: &Profiles, offer: &str) -> String {
    let s = mend(s, Mode::Restore(p)).0;
    fn version(line: &str) -> Option<(usize, &str)> {
        let (_, next) = line.strip_prefix("o=")?.split_once(' ')?;
        let (_, next) = next.split_once(' ')?;
        let (v, _) = next.split_once(' ')?;
        (!v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
            .then_some((line.len() - next.len(), v))
    }
    let Some((_, off)) = offer.lines().find_map(version) else {
        return s;
    };
    let mut base = 0;
    for line in s.split_inclusive('\n') {
        if let Some((start, old)) = version(line) {
            let end = base + start + old.len();
            let mut out = s.clone();
            out.replace_range(base + start..end, off);
            return out;
        }
        base += line.len();
    }
    s
}
pub(super) fn candidate(line: &str) -> String {
    let mut parts = line.splitn(4, ' ');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(a), Some(b), Some(proto @ ("UDP" | "TCP")), Some(t))
            if a.starts_with("candidate:")
                && !b.is_empty()
                && b.bytes().all(|c| c.is_ascii_digit()) =>
        {
            format!("{a} {b} {} {t}", proto.to_ascii_lowercase())
        }
        _ => line.to_owned(),
    }
}
