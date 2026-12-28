//! The installed J2534 drivers.
//!
//! Each one has a key under `HKLM\SOFTWARE\PassThruSupport.04.04` with its
//! `Name` and its DLL (`FunctionLibrary`). 32-bit drivers are in the 32-bit
//! view of the registry, but some makers get this wrong, so the word size is
//! read from the DLL itself.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// What a DLL was built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arch {
    X86,
    X64,
    Other,
}

impl Arch {
    /// What this program was built for.
    pub const OWN: Arch = if cfg!(target_arch = "x86") {
        Arch::X86
    } else if cfg!(target_arch = "x86_64") {
        Arch::X64
    } else {
        Arch::Other
    };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Driver {
    /// The name shown and stored in a profile; unique in the list.
    pub name: String,
    pub dll: PathBuf,
    pub arch: Arch,
}

/// The machine type in the header of a Windows DLL.
pub fn dll_arch(path: &Path) -> std::io::Result<Arch> {
    let bad = || std::io::Error::new(std::io::ErrorKind::InvalidData, "not a DLL");
    let mut f = std::fs::File::open(path)?;
    let mut dos = [0u8; 64];
    f.read_exact(&mut dos)?;
    if &dos[..2] != b"MZ" {
        return Err(bad());
    }
    let pe = u32::from_le_bytes([dos[60], dos[61], dos[62], dos[63]]);
    f.seek(SeekFrom::Start(pe.into()))?;
    let mut head = [0u8; 6];
    f.read_exact(&mut head)?;
    if &head[..4] != b"PE\0\0" {
        return Err(bad());
    }
    Ok(match u16::from_le_bytes([head[4], head[5]]) {
        0x014C => Arch::X86,
        0x8664 => Arch::X64,
        _ => Arch::Other,
    })
}

/// Where a registered DLL can really be. `wow`: from the 32-bit view, where
/// `System32` means `SysWOW64`. A bare file name is looked up in the system
/// folder of its view.
#[cfg(any(windows, test))]
fn candidates(library: &str, wow: bool, windows_dir: &str) -> Vec<String> {
    let library = library.trim().trim_matches('"');
    let own = if wow { "SysWOW64" } else { "System32" };
    if !library.contains(['\\', '/']) {
        return vec![
            format!(r"{windows_dir}\{own}\{library}"),
            format!(r"{windows_dir}\{library}"),
        ];
    }
    let system32 = r"\system32\";
    let mut out = vec![library.to_string()];
    if let (true, Some(at)) = (wow, library.to_ascii_lowercase().find(system32)) {
        let rest = &library[at + system32.len()..];
        out.insert(0, format!(r"{}\SysWOW64\{rest}", &library[..at]));
    }
    out
}

/// Make the names unique and sort them. The same DLL can be in both views.
#[cfg(any(windows, test))]
fn tidy(found: Vec<Driver>) -> Vec<Driver> {
    let mut out: Vec<Driver> = Vec::new();
    for mut d in found {
        if out
            .iter()
            .any(|o| o.dll.as_os_str().eq_ignore_ascii_case(d.dll.as_os_str()))
        {
            continue;
        }
        if d.arch == Arch::X86 {
            d.name.push_str(" (32-bit)");
        }
        let base = d.name.clone();
        let mut n = 2;
        while out.iter().any(|o| o.name == d.name) {
            d.name = format!("{base} #{n}");
            n += 1;
        }
        out.push(d);
    }
    out.sort_by_key(|d| d.name.to_lowercase());
    out
}

#[cfg(not(windows))]
pub fn drivers() -> Vec<Driver> {
    Vec::new()
}

/// Every installed 04.04 driver, whether its interface is plugged in or not.
#[cfg(windows)]
pub fn drivers() -> Vec<Driver> {
    use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY};
    use winreg::RegKey;

    let env = |name: &str| std::env::var(name).ok();
    let windows_dir = env("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let mut found = Vec::new();
    for (view, wow) in [(KEY_WOW64_64KEY, false), (KEY_WOW64_32KEY, true)] {
        let Ok(root) = RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey_with_flags(r"SOFTWARE\PassThruSupport.04.04", KEY_READ | view)
        else {
            continue;
        };
        for key_name in root.enum_keys().flatten() {
            let Ok(key) = root.open_subkey_with_flags(&key_name, KEY_READ | view) else {
                continue;
            };
            let Ok(library) = key.get_value::<String, _>("FunctionLibrary") else {
                continue;
            };
            let paths = candidates(&expand(&library, env), wow, &windows_dir);
            let there = paths.iter().map(PathBuf::from).find(|p| p.is_file());
            let dll = there.unwrap_or_else(|| PathBuf::from(&paths[0]));
            let name = key
                .get_value::<String, _>("Name")
                .ok()
                .map(|n| n.trim().to_string())
                .filter(|n| !n.is_empty())
                .unwrap_or(key_name);
            // a missing DLL is reported when the user connects
            let arch = dll_arch(&dll).unwrap_or(if wow { Arch::X86 } else { Arch::X64 });
            found.push(Driver { name, dll, arch });
        }
    }
    tidy(found)
}

/// `%ProgramFiles%\...` -> the value of the variable.
#[cfg(any(windows, test))]
fn expand(s: &str, var: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some((before, after)) = rest.split_once('%') {
        out.push_str(before);
        match after.split_once('%').and_then(|(n, r)| Some((var(n)?, r))) {
            Some((value, r)) => {
                out.push_str(&value);
                rest = r;
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn where_a_driver_dll_can_be() {
        let c = |l, wow| candidates(l, wow, r"C:\Windows");
        assert_eq!(
            c(r"C:\WINDOWS\System32\drv32.dll", true),
            [
                r"C:\WINDOWS\SysWOW64\drv32.dll",
                r"C:\WINDOWS\System32\drv32.dll"
            ]
        );
        assert_eq!(
            c(r"C:\WINDOWS\System32\drv.dll", false),
            [r"C:\WINDOWS\System32\drv.dll"]
        );
        assert_eq!(c("drv32.dll", true)[0], r"C:\Windows\SysWOW64\drv32.dll");
        assert_eq!(c("drv.dll", false)[0], r"C:\Windows\System32\drv.dll");
        assert_eq!(
            c("\"C:\\Program Files (x86)\\Maker\\j.dll\"", true),
            [r"C:\Program Files (x86)\Maker\j.dll"]
        );
    }

    #[test]
    fn variables_in_paths() {
        let var = |n: &str| (n == "ProgramFiles").then(|| r"C:\Program Files".to_string());
        assert_eq!(
            expand(r"%ProgramFiles%\M\a.dll", var),
            r"C:\Program Files\M\a.dll"
        );
        assert_eq!(expand(r"C:\100%\%no%\a.dll", var), r"C:\100%\%no%\a.dll");
    }

    #[test]
    fn names_are_unique_and_the_same_dll_is_listed_once() {
        let d = |name: &str, dll: &str, arch| Driver {
            name: name.into(),
            dll: dll.into(),
            arch,
        };
        let names: Vec<String> = tidy(vec![
            d("Box", r"C:\a\x64.dll", Arch::X64),
            d("Box", r"C:\a\x86.dll", Arch::X86),
            d("Box", r"C:\A\X86.dll", Arch::X86),
            d("Box", r"C:\b\x86.dll", Arch::X86),
        ])
        .into_iter()
        .map(|d| d.name)
        .collect();
        assert_eq!(names, ["Box", "Box (32-bit)", "Box (32-bit) #2"]);
    }

    #[test]
    fn word_size_of_a_dll() {
        let dir = std::env::temp_dir().join(format!("ddt-pe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str, machine: u16| {
            let mut b = vec![0u8; 0x80];
            b[..2].copy_from_slice(b"MZ");
            b[60] = 0x80;
            b.extend(b"PE\0\0");
            b.extend(machine.to_le_bytes());
            let p = dir.join(name);
            std::fs::write(&p, b).unwrap();
            p
        };
        assert_eq!(dll_arch(&file("a", 0x014C)).unwrap(), Arch::X86);
        assert_eq!(dll_arch(&file("b", 0x8664)).unwrap(), Arch::X64);
        assert_eq!(dll_arch(&file("c", 0xAA64)).unwrap(), Arch::Other);
        std::fs::write(dir.join("d"), [0u8; 100]).unwrap();
        assert!(dll_arch(&dir.join("d")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
