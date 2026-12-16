//! The log: shown in the window and written, line by line, to a file per
//! launch (Documents/DDT4All/logs/ddt4all_YYYY-MM-DD_HH-MM-SS.log). The file
//! is the record of what was read from which ECU and what was written.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::rc::Rc;

use chrono::Local;
use ddt_transport::{Trace, TraceKind};
use slint::{Model, SharedString, VecModel};

use crate::LogLine;

const UI_LIMIT: usize = 2000;
/// All log files together are kept under this size: the oldest go first.
pub const KEEP_TOTAL: u64 = 500 * 1024 * 1024;
/// One file is continued in a new part above this size.
const PART_LIMIT: u64 = 50 * 1024 * 1024;

pub const INFO: i32 = 0;
pub const SENT: i32 = 1;
pub const BLOCKED: i32 = 2;
pub const ERROR: i32 = 3;
pub const OK: i32 = 4;
pub const RECEIVED: i32 = 5;

pub struct Journal {
    file: Option<File>,
    path: Option<PathBuf>,
    /// bytes written to the current part, its number and the launch stamp
    written: u64,
    part: u32,
    stamp: String,
    pub model: Rc<VecModel<LogLine>>,
}

pub fn log_dir() -> PathBuf {
    crate::config::log_folder().unwrap_or_else(|| crate::config::default_folder("logs"))
}

fn level_tag(level: i32) -> &'static str {
    match level {
        SENT => "TX ",
        RECEIVED => "RX ",
        BLOCKED => "BLK",
        ERROR => "ERR",
        OK => "OK ",
        _ => "   ",
    }
}

impl Journal {
    pub fn open() -> Self {
        let dir = log_dir();
        let now = Local::now();
        let stamp = now.format("%Y-%m-%d_%H-%M-%S").to_string();
        let path = dir.join(format!("ddt-next_{stamp}.log"));
        let file = std::fs::create_dir_all(&dir)
            .ok()
            .and_then(|_| File::create(&path).ok());
        let removed = prune(&dir, KEEP_TOTAL, file.as_ref().map(|_| path.as_path()));
        let mut j = Self {
            path: file.as_ref().map(|_| path),
            file,
            written: 0,
            part: 1,
            stamp,
            model: Rc::new(VecModel::default()),
        };
        j.write_raw(&format!(
            "# DDT-Next {} - session started {}\n",
            env!("CARGO_PKG_VERSION"),
            now.format("%Y-%m-%d %H:%M:%S %:z")
        ));
        if removed > 0 {
            j.write_raw(&format!(
                "# log retention: {removed} old log file(s) removed (limit {} MB)\n",
                KEEP_TOTAL / 1024 / 1024
            ));
        }
        j
    }

    pub fn path(&self) -> Option<&PathBuf> {
        self.path.as_ref()
    }

    fn write_raw(&mut self, s: &str) {
        if self.written > PART_LIMIT {
            self.next_part();
        }
        if let Some(f) = self.file.as_mut() {
            let _ = f.write_all(s.as_bytes());
            let _ = f.flush();
            self.written += s.len() as u64;
        }
    }

    /// The log folder changed in Settings: go on in a new file there.
    pub fn move_to_log_dir(&mut self) {
        let dir = log_dir();
        let _ = std::fs::create_dir_all(&dir);
        self.part = 0;
        self.next_part();
        let v = env!("CARGO_PKG_VERSION");
        self.write_raw(&format!("# DDT-Next {v} - log continued here\n"));
    }

    /// A very long session goes on in ddt4all_<stamp>_partN.log.
    fn next_part(&mut self) {
        self.part += 1;
        let dir = log_dir();
        let path = if self.part <= 1 {
            dir.join(format!("ddt-next_{}.log", self.stamp))
        } else {
            dir.join(format!("ddt-next_{}_part{}.log", self.stamp, self.part))
        };
        if let Some(f) = self.file.as_mut() {
            let _ = writeln!(f, "# continued in {}", path.display());
        }
        self.file = File::create(&path).ok();
        self.written = 0;
        prune(&dir, KEEP_TOTAL, Some(path.as_path()));
        self.path = self.file.as_ref().map(|_| path);
    }

    fn push(&mut self, header: bool, level: i32, ecu: &str, text: &str) {
        self.push_at(Local::now(), header, level, ecu, text);
    }

    fn push_at(
        &mut self,
        now: chrono::DateTime<Local>,
        header: bool,
        level: i32,
        ecu: &str,
        text: &str,
    ) {
        let file_line = if header {
            format!(
                "\n=== {} {}{}\n",
                now.format("%Y-%m-%d %H:%M:%S%.3f"),
                if ecu.is_empty() {
                    String::new()
                } else {
                    format!("[{ecu}] ")
                },
                text
            )
        } else {
            format!(
                "{} {} {}{}\n",
                now.format("%H:%M:%S%.3f"),
                level_tag(level),
                if ecu.is_empty() {
                    String::new()
                } else {
                    format!("[{ecu}] ")
                },
                text
            )
        };
        self.write_raw(&file_line);
        self.model.push(LogLine {
            header,
            time: SharedString::from(now.format("%H:%M:%S").to_string()),
            ecu: SharedString::from(ecu),
            text: SharedString::from(text),
            level,
        });
        let n = self.model.row_count();
        if n > UI_LIMIT {
            for _ in 0..(n - UI_LIMIT) {
                self.model.remove(0);
            }
        }
    }

    /// Start a new block: one user action (button, scan, screen read…).
    pub fn begin(&mut self, ecu: &str, title: &str) {
        self.push(true, INFO, ecu, title);
    }

    pub fn line(&mut self, level: i32, ecu: &str, text: &str) {
        self.push(false, level, ecu, text);
    }

    pub fn trace(&mut self, t: &Trace) {
        let (level, prefix) = match t.kind {
            TraceKind::Info => (INFO, "· "),
            TraceKind::Sent => (SENT, "→ "),
            TraceKind::Received => (RECEIVED, "← "),
            TraceKind::Negative => (ERROR, "← "),
            TraceKind::Blocked => (BLOCKED, "⛔ "),
            TraceKind::Error => (ERROR, "✗ "),
        };
        let text = format!("{prefix}{}", t.text);
        let ecu = t.ecu.clone();
        self.push_at(t.at.into(), false, level, &ecu, &text);
    }

    /// Clear the window's log. The file keeps everything.
    pub fn clear_view(&mut self) {
        self.model.set_vec(Vec::new());
        self.write_raw("# (log view cleared)\n");
    }
}

/// Delete the oldest ddt4all_*.log files in `dir` until all of them together
/// are under `limit` bytes. The file in use is never deleted. Returns how many
/// files were removed.
pub fn prune(dir: &std::path::Path, limit: u64, keep: Option<&std::path::Path>) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut logs: Vec<(PathBuf, u64)> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let md = e.metadata().ok()?;
            (md.is_file()
                && (name.starts_with("ddt-next_") || name.starts_with("ddt4all_"))
                && name.ends_with(".log"))
            .then(|| (e.path(), md.len()))
        })
        .collect();
    // names carry the date and time, so sorting by name is oldest first
    logs.sort();
    let mut total: u64 = logs.iter().map(|(_, n)| n).sum();
    let mut removed = 0;
    for (p, n) in logs {
        if total <= limit {
            break;
        }
        if Some(p.as_path()) == keep {
            continue;
        }
        if std::fs::remove_file(&p).is_ok() {
            total -= n;
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod retention_tests {
    use super::prune;

    #[test]
    fn oldest_logs_go_first() {
        let dir = std::env::temp_dir().join(format!("ddt4all-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in [
            "ddt4all_2026-01-01_10-00-00.log",
            "ddt4all_2026-02-01_10-00-00.log",
            "ddt4all_2026-03-01_10-00-00.log",
        ] {
            std::fs::write(dir.join(name), vec![b'x'; 100]).unwrap();
        }
        std::fs::write(dir.join("other.txt"), vec![b'x'; 1000]).unwrap();
        let keep = dir.join("ddt4all_2026-03-01_10-00-00.log");
        assert_eq!(prune(&dir, 150, Some(&keep)), 2);
        assert!(keep.exists());
        assert!(dir.join("other.txt").exists());
        assert!(!dir.join("ddt4all_2026-01-01_10-00-00.log").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
