//! Every stored-value write of a database against made-up module answers:
//! nothing changed must give the present bytes back, and one changed
//! parameter only its own bits.
//!   write_check <folder with ecu.zip> [text in a button or screen name] [part] [of parts]
use ddt_core::{stored, EcuDatabase};
use std::collections::BTreeMap;

fn bytes(h: &str) -> Vec<u8> {
    let c: String = h.chars().filter(|c| !c.is_whitespace()).collect();
    (0..c.len() / 2)
        .map_while(|i| u8::from_str_radix(&c[2 * i..2 * i + 2], 16).ok())
        .collect()
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let db = EcuDatabase::load_dir(std::path::Path::new(&a[1])).expect("ecu.zip");
    let find = a.get(2).map(|s| s.to_lowercase());
    let mut hrefs: Vec<&str> = db.targets.iter().map(|t| t.href.as_str()).collect();
    hrefs.sort();
    hrefs.dedup();
    let num = |i: usize, or: usize| a.get(i).and_then(|s| s.parse().ok()).unwrap_or(or);
    let (part, parts) = (num(3, 0), num(4, 1));
    let mut n: BTreeMap<&str, usize> = BTreeMap::new();
    let mut bad = Vec::new();
    for href in hrefs.into_iter().skip(part).step_by(parts) {
        let Ok(f) = db.open_ecu_file(href) else {
            *n.entry("files not read").or_default() += 1;
            continue;
        };
        let layout = db.open_layout(href).ok();
        for w in f
            .requests
            .iter()
            .filter(|w| !w.sendbyte_dataitems.is_empty())
        {
            let t = bytes(&w.sentbytes);
            let Some((read, head)) = stored::read_for(&t) else {
                continue;
            };
            *n.entry("writes").or_default() += 1;
            // parameters of the write that a screen with its button hides
            let mut buttons = Vec::new();
            if let Some(l) = &layout {
                for s in &l.screens {
                    for b in s
                        .buttons
                        .iter()
                        .filter(|b| b.send.iter().any(|x| x.request_name == w.name))
                    {
                        let hidden = w
                            .sendbyte_dataitems
                            .keys()
                            .filter(|k| {
                                !s.inputs
                                    .iter()
                                    .any(|i| i.request == w.name && &i.text == *k)
                            })
                            .count();
                        *n.entry("buttons").or_default() += 1;
                        if hidden > 0 {
                            *n.entry("buttons with parameters not on the screen")
                                .or_default() += 1;
                        }
                        buttons.push((s.name.clone(), b.text.clone(), hidden));
                    }
                }
            }
            let mut now = read.clone();
            now[0] += 0x40;
            let mut x = 0x9E37u32 ^ (t[1] as u32) << 8 ^ t.len() as u32;
            now.extend((head..t.len()).map(|_| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (x >> 16) as u8
            }));
            let mut want = t[..head].to_vec();
            want.extend(&now[head..]);
            let r = stored::build(&f, w, &[], &[], Some(&now));
            let result = match &r {
                Ok(b) if *b == want => "unchanged: present bytes kept",
                Ok(_) => {
                    println!("OTHER BYTES SENT: {href} {}", w.name);
                    "unchanged: OTHER BYTES SENT"
                }
                Err(stored::WriteError::Unknown(_)) => "stopped: present value not known",
                Err(stored::WriteError::Layout) => "stopped: read and written differently",
                Err(stored::WriteError::Unnamed) => "stopped: unnamed bits not certain",
                Err(_) => "stopped: definition not usable",
            };
            *n.entry(result).or_default() += 1;
            if let Some(q) = &find {
                for (s, b, hidden) in &buttons {
                    if format!("{s} {b}").to_lowercase().contains(q) {
                        println!(
                            "{href} | {s} | {b} | {} | {} parameters, {hidden} hidden | {result}",
                            w.name,
                            w.sendbyte_dataitems.len()
                        );
                    }
                }
            }
            let Ok(base) = r else { continue };
            for (k, item) in &w.sendbyte_dataitems {
                let Some(d) = f.data.get(k) else { continue };
                let Some(m) = stored::mask(d, item, f.endian(), t.len()) else {
                    continue;
                };
                let v = match d.lists.first() {
                    Some((_, l)) => l.clone(),
                    None if d.bytesascii => "A".into(),
                    None => "1".into(),
                };
                match stored::build(&f, w, &[(k.clone(), v)], &[], Some(&now)) {
                    Ok(b) => {
                        *n.entry("one changed: tried").or_default() += 1;
                        if b.len() != base.len()
                            || (0..b.len()).any(|i| (b[i] ^ base[i]) & !m[i] != 0)
                        {
                            bad.push(format!("{href} {} {k}", w.name));
                        }
                    }
                    Err(_) => {
                        *n.entry("one changed: value cannot be encoded, stopped")
                            .or_default() += 1
                    }
                }
            }
        }
    }
    for (k, v) in &n {
        println!("{v:>9}  {k}");
    }
    println!("{:>9}  one changed: OTHER BITS CHANGED TOO", bad.len());
    bad.iter().take(20).for_each(|b| println!("   {b}"));
}
