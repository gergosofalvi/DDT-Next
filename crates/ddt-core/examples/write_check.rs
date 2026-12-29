//! Every stored-value write of a database against made-up module answers:
//! nothing changed must give the present bytes back, and one changed
//! parameter only its own bits.
//!   write_check <folder with ecu.zip> [text in a button or screen name] [part] [of parts] [threads]
//!
//! Many files are versions of the same module, with the same writes. The
//! result depends only on what `Case` holds, so an equal case is counted
//! again but not computed again. One processor core is used unless told
//! otherwise.
use ddt_core::model::{EcuFile, EcuRequest};
use ddt_core::{stored, EcuDatabase};
use std::collections::{BTreeMap, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

type Counts = BTreeMap<&'static str, usize>;
type Seen = Mutex<HashMap<[u64; 2], Arc<OnceLock<Outcome>>>>;

fn bytes(h: &str) -> Vec<u8> {
    let c: String = h.chars().filter(|c| !c.is_whitespace()).collect();
    (0..c.len() / 2)
        .map_while(|i| u8::from_str_radix(&c[2 * i..2 * i + 2], 16).ok())
        .collect()
}

/// All that decides the outcome of one write.
struct Case {
    /// the file, reduced to the requests and parameters of this write
    file: EcuFile,
    write: EcuRequest,
    template: Vec<u8>,
    read: Vec<u8>,
    head: usize,
}

struct Outcome {
    result: &'static str,
    other_bytes: bool,
    tried: usize,
    stopped: usize,
    /// parameters that changed more than their own bits
    bad: Vec<String>,
}

impl Case {
    fn new(f: &EcuFile, w: &EcuRequest) -> Option<Case> {
        let template = bytes(&w.sentbytes);
        let (read, head) = stored::read_for(&template)?;
        let mut file = EcuFile::default();
        file.endianness = f.endianness.clone();
        file.requests = f
            .requests
            .iter()
            .filter(|r| bytes(&r.sentbytes) == read)
            .map(|r| EcuRequest {
                sentbytes: r.sentbytes.clone(),
                dataitems: r.dataitems.clone(),
                ..Default::default()
            })
            .collect();
        for k in w.sendbyte_dataitems.keys() {
            if let Some(d) = f.data.get(k) {
                file.data.insert(k.clone(), d.clone());
            }
        }
        let write = EcuRequest {
            sentbytes: w.sentbytes.clone(),
            sendbyte_dataitems: w.sendbyte_dataitems.clone(),
            ..Default::default()
        };
        Some(Case {
            file,
            write,
            template,
            read,
            head,
        })
    }

    fn key(&self) -> [u64; 2] {
        let all = serde_json::to_vec(&(&self.file, &self.write)).expect("json");
        [1u8, 2].map(|salt| {
            let mut h = DefaultHasher::new();
            (salt, &all).hash(&mut h);
            h.finish()
        })
    }

    fn check(&self) -> Outcome {
        let (f, w, t, head) = (&self.file, &self.write, &self.template, self.head);
        let mut now = self.read.clone();
        now[0] += 0x40;
        let mut x = 0x9E37u32 ^ (t[1] as u32) << 8 ^ t.len() as u32;
        now.extend((head..t.len()).map(|_| {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (x >> 16) as u8
        }));
        let mut want = t[..head].to_vec();
        want.extend(&now[head..]);
        let r = stored::build(f, w, &[], &[], Some(&now));
        let result = match &r {
            Ok(b) if *b == want => "unchanged: present bytes kept",
            Ok(_) => "unchanged: OTHER BYTES SENT",
            Err(stored::WriteError::Unknown(_)) => "stopped: present value not known",
            Err(stored::WriteError::Layout) => "stopped: read and written differently",
            Err(stored::WriteError::Unnamed) => "stopped: unnamed bits not certain",
            Err(_) => "stopped: definition not usable",
        };
        let mut o = Outcome {
            result,
            other_bytes: r.as_ref().is_ok_and(|b| *b != want),
            tried: 0,
            stopped: 0,
            bad: Vec::new(),
        };
        let Ok(base) = r else { return o };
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
            match stored::build(f, w, &[(k.clone(), v)], &[], Some(&now)) {
                Ok(b) => {
                    o.tried += 1;
                    if b.len() != base.len() || (0..b.len()).any(|i| (b[i] ^ base[i]) & !m[i] != 0)
                    {
                        o.bad.push(k.clone());
                    }
                }
                Err(_) => o.stopped += 1,
            }
        }
        o
    }
}

/// One ECU file: counts, and the lines to print.
fn file(
    db: &EcuDatabase,
    href: &str,
    find: Option<&str>,
    seen: &Seen,
) -> (Counts, Vec<String>, Vec<String>) {
    let (mut n, mut lines, mut bad) = (Counts::new(), Vec::new(), Vec::new());
    let Ok(f) = db.open_ecu_file(href) else {
        n.insert("files not read", 1);
        return (n, lines, bad);
    };
    let layout = db.open_layout(href).ok();
    for w in f
        .requests
        .iter()
        .filter(|w| !w.sendbyte_dataitems.is_empty())
    {
        let Some(case) = Case::new(&f, w) else {
            continue;
        };
        *n.entry("writes").or_default() += 1;
        let slot = seen.lock().unwrap().entry(case.key()).or_default().clone();
        let mut new = 0;
        let o = slot.get_or_init(|| {
            new = 1;
            case.check()
        });
        *n.entry("different writes, computed").or_default() += new;
        *n.entry(o.result).or_default() += 1;
        *n.entry("one changed: tried").or_default() += o.tried;
        *n.entry("one changed: value cannot be encoded, stopped")
            .or_default() += o.stopped;
        if o.other_bytes {
            lines.push(format!("OTHER BYTES SENT: {href} {}", w.name));
        }
        bad.extend(o.bad.iter().map(|k| format!("{href} {} {k}", w.name)));

        // parameters of the write that a screen with its button hides
        for s in layout.iter().flat_map(|l| &l.screens) {
            for b in &s.buttons {
                if !b.send.iter().any(|x| x.request_name == w.name) {
                    continue;
                }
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
                let name = format!("{} {}", s.name, b.text).to_lowercase();
                if find.is_some_and(|q| name.contains(q)) {
                    lines.push(format!(
                        "{href} | {} | {} | {} | {} parameters, {hidden} hidden | {}",
                        s.name,
                        b.text,
                        w.name,
                        w.sendbyte_dataitems.len(),
                        o.result
                    ));
                }
            }
        }
    }
    (n, lines, bad)
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let db = EcuDatabase::load_dir(std::path::Path::new(&a[1])).expect("ecu.zip");
    let find = a.get(2).map(|s| s.to_lowercase());
    let mut hrefs: Vec<&str> = db.targets.iter().map(|t| t.href.as_str()).collect();
    hrefs.sort();
    hrefs.dedup();
    let num = |i: usize, or: usize| a.get(i).and_then(|s| s.parse().ok()).unwrap_or(or);
    let hrefs: Vec<&str> = hrefs
        .into_iter()
        .skip(num(3, 0))
        .step_by(num(4, 1))
        .collect();
    // versions of a module stand side by side: take files far from each other,
    // or the threads wait for the same write
    let hrefs: Vec<&str> = (0..97)
        .flat_map(|i| hrefs.iter().skip(i).step_by(97).copied())
        .collect();
    let threads = num(5, 1).max(1);
    let (seen, next) = (Mutex::default(), AtomicUsize::new(0));
    let done = Mutex::new((Counts::new(), Vec::new(), Vec::new()));
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                while let Some(href) = hrefs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let (n, lines, bad) = file(&db, href, find.as_deref(), &seen);
                    let mut d = done.lock().unwrap();
                    for (k, v) in n {
                        *d.0.entry(k).or_default() += v;
                    }
                    d.1.extend(lines);
                    d.2.extend(bad);
                }
            });
        }
    });
    let (n, mut lines, mut bad) = done.into_inner().unwrap();
    lines.sort();
    bad.sort();
    lines.iter().for_each(|l| println!("{l}"));
    println!("{:>9}  files", hrefs.len());
    for (k, v) in n.iter().filter(|(_, v)| **v > 0) {
        println!("{v:>9}  {k}");
    }
    println!("{:>9}  one changed: OTHER BITS CHANGED TOO", bad.len());
    bad.iter().take(20).for_each(|b| println!("   {b}"));
}
