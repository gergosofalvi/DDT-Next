//! Reports for people who help with a problem: the adapter diagnostics as
//! text, and a prefilled GitHub issue. The issue is public, so everything that
//! identifies the car or the user is masked in it.

use std::path::Path;

pub const REPOSITORY: &str = "https://github.com/gergosofalvi/DDT-Next";

/// Longest address handed to the browser. Windows cuts longer ones.
const MAX_URL: usize = if cfg!(target_os = "windows") {
    2000
} else {
    6000
};

pub fn os_name() -> String {
    format!("{} ({})", os_info::get(), std::env::consts::ARCH)
}

fn vin_char(b: u8) -> bool {
    b.is_ascii_digit() || (b.is_ascii_uppercase() && !matches!(b, b'I' | b'O' | b'Q'))
}

/// 17 characters that can be a VIN: both letters and digits.
fn is_vin(b: &[u8]) -> bool {
    b.len() == 17
        && b.iter().all(|c| vin_char(*c))
        && b.iter().any(u8::is_ascii_digit)
        && b.iter().any(u8::is_ascii_uppercase)
}

/// Mask VINs written as text or as hex bytes, Bluetooth addresses and the
/// user's home folder.
pub fn redact(line: &str, home: Option<&Path>) -> String {
    let mut s = line.to_string();
    if let Some(h) = home.map(|h| h.display().to_string()) {
        if h.len() > 1 {
            s = s.replace(&h, "~");
        }
    }
    // hex: "62 F1 90 56 46 31 ..."
    let words: Vec<&str> = s.split(' ').collect();
    let bytes: Vec<Option<u8>> = words
        .iter()
        .map(|w| {
            (w.len() == 2)
                .then(|| u8::from_str_radix(w, 16).ok())
                .flatten()
        })
        .collect();
    let mut hide = vec![false; words.len()];
    for (i, w) in bytes.windows(17).enumerate() {
        let run: Option<Vec<u8>> = w.iter().copied().collect();
        if run.is_some_and(|r| is_vin(&r)) {
            hide[i..i + 17].fill(true);
        }
    }
    let s = words
        .iter()
        .zip(&hide)
        .map(|(w, h)| if *h { "**" } else { *w })
        .collect::<Vec<_>>()
        .join(" ");
    // text: runs of letters and digits; "AA:BB:CC:DD:EE:FF"
    let mut out = String::with_capacity(s.len());
    let mut word = String::new();
    for c in s.chars().chain(['\n']) {
        if c.is_ascii_alphanumeric() || c == ':' {
            word.push(c);
            continue;
        }
        let pairs: Vec<&str> = word.split(':').collect();
        let mac = pairs.len() == 6
            && pairs
                .iter()
                .all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()));
        if mac {
            out.push_str("**:**:**:**:**:**");
        } else {
            for (i, p) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push(':');
                }
                if is_vin(p.to_uppercase().as_bytes()) {
                    out.push_str("*VIN*");
                } else {
                    out.push_str(p);
                }
            }
        }
        word.clear();
        out.push(c);
    }
    out.pop();
    out
}

fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The address of a new issue with `facts` and as many of the last log lines
/// as fit. Nothing is sent before the user submits it on GitHub.
pub fn issue_url(facts: &[(&str, String)], log: &str, home: Option<&Path>) -> String {
    let mut head = String::from("**What happened?**\n\n\n**What did you expect?**\n\n\n");
    for (k, v) in facts {
        head.push_str(&format!("- {k}: {}\n", redact(v, home)));
    }
    head.push_str("\n**End of the log**\n```\n");
    let tail = "```\n";
    let base = format!("{REPOSITORY}/issues/new?body={}", encode(&head));
    let mut room = MAX_URL.saturating_sub(base.len() + encode(tail).len());
    let mut lines: Vec<String> = Vec::new();
    for l in log.lines().rev() {
        // a log line must not close the code block
        let l = encode(&format!("{}\n", redact(l, home).replace("```", "'''")));
        if l.len() > room {
            break;
        }
        room -= l.len();
        lines.push(l);
    }
    lines.reverse();
    format!("{base}{}{}", lines.concat(), encode(tail))
}

/// The last `max` bytes of a text file, from the start of a line.
pub fn file_tail(path: &Path, max: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else {
        return String::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let cut = len > max;
    if cut {
        let _ = f.seek(SeekFrom::Start(len - max));
    }
    let mut b = Vec::new();
    let _ = f.read_to_end(&mut b);
    let s = String::from_utf8_lossy(&b).into_owned();
    match s.split_once('\n') {
        Some((_, rest)) if cut => rest.to_string(),
        _ => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_data_is_masked() {
        let home = Path::new("/home/anna");
        let r = |s: &str| redact(s, Some(home));
        assert_eq!(
            r("← 62 F1 90 56 46 31 42 47 30 46 30 36 33 38 31 32 33 34 35 36 00"),
            format!("← 62 F1 90 {}00", "** ".repeat(17))
        );
        assert_eq!(r("VIN = VF1BG0F0638123456."), "VIN = *VIN*.");
        assert_eq!(
            r("log in /home/anna/Documents/x.log"),
            "log in ~/Documents/x.log"
        );
        assert_eq!(r("id AA:BB:cc:00:11:22 ok"), "id **:**:**:**:**:** ok");
        for same in [
            "12:30:01.123 TX  → 22 F1 90",
            "ELM327 v1.5",
            "12345678901234567",
            "Tűréshatár: 5 °C",
        ] {
            assert_eq!(r(same), same);
        }
    }

    #[test]
    fn issue_keeps_the_newest_lines_and_fits() {
        let log: String = (0..5000).map(|i| format!("line {i} é\n")).collect();
        let u = issue_url(&[("Version", "0.5.0".into())], &log, None);
        assert!(u.len() <= MAX_URL, "{}", u.len());
        assert!(u.starts_with("https://github.com/gergosofalvi/DDT-Next/issues/new?body="));
        assert!(u.contains("Version%3A%200.5.0"));
        assert!(u.contains("line%204999%20"));
        assert!(!u.contains("line%200%20"));
        assert!(u.ends_with("%60%60%60%0A"));
        assert!(!u.contains(' ') && !u.contains('&'));
    }
}
