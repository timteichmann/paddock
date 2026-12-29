// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! Files and paths.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use crate::ui::{Context, Res};

/// `n` random bytes in hex.
pub fn random_hex(n: usize) -> io::Result<String> {
    let mut b = vec![0; n];
    File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b.iter().map(|b| format!("{b:02x}")).collect())
}

/// Writes `data` to `dest` atomically (same directory, then rename), mode 0644.
pub fn atomic_write(dest: &Path, data: &[u8]) -> Res<()> {
    let mut name = OsString::from(".");
    name.push(dest.file_name().unwrap_or_default());
    name.push(format!(".{}", random_hex(4)?));
    let tmp = dest.with_file_name(name);
    let write = || {
        let mut f = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        f.write_all(data)?;
        f.set_permissions(fs::Permissions::from_mode(0o644))?;
        fs::rename(&tmp, dest)
    };
    write()
        .inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
        .context(|| format!("cannot write {}", dest.display()))
}

/// Removes a file or directory tree; no error if there is none.
pub fn remove_all(p: &Path) -> Res<()> {
    let r = match fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(p),
        Ok(_) => fs::remove_file(p),
        Err(e) => Err(e),
    };
    match r {
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            Err(e).context(|| format!("cannot remove {}", p.display()))
        }
        _ => Ok(()),
    }
}

/// A private temporary directory, removed when dropped.
pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new() -> Res<Self> {
        let p = std::env::temp_dir().join(format!("paddock.{}", random_hex(8)?));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&p)
            .context(|| format!("cannot create {}", p.display()))?;
        Ok(TempDir(p))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Content of a file without its trailing newlines, like `$(cat file)`.
pub fn read_line_file(p: &Path) -> Option<Vec<u8>> {
    let mut b = fs::read(p).ok()?;
    while b.last() == Some(&b'\n') {
        b.pop();
    }
    Some(b)
}

/// The path stored in a file.
pub fn read_path_file(p: &Path) -> Option<PathBuf> {
    read_line_file(p).map(|b| PathBuf::from(OsString::from_vec(b)))
}

/// A file the agent may have replaced.
pub enum Untrusted {
    Missing,
    /// No regular file, too large, or unreadable.
    Bad,
    Data(Vec<u8>),
}

/// Reads a file the agent controls: does not block on a FIFO, and reads at
/// most `max` bytes.
pub fn read_untrusted(p: &Path, max: u64) -> Untrusted {
    if fs::symlink_metadata(p).is_err() {
        return Untrusted::Missing;
    }
    let read = || -> io::Result<Option<Vec<u8>>> {
        let f = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(p)?;
        if !f.metadata()?.is_file() {
            return Ok(None);
        }
        let mut b = Vec::new();
        f.take(max + 1).read_to_end(&mut b)?;
        Ok((b.len() as u64 <= max).then_some(b))
    };
    match read() {
        Ok(Some(b)) => Untrusted::Data(b),
        _ => Untrusted::Bad,
    }
}

/// True if `p` exists, also as a dangling symlink.
pub fn exists_or_link(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

pub fn is_symlink(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_symlink())
}

/// Names of the directories (or symlinks to one) in `dir`, sorted; those
/// starting with a dot only with `hidden`.
pub fn subdirs(dir: &Path, hidden: bool) -> Vec<OsString> {
    let mut v: Vec<OsString> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name())
        .filter(|n| hidden || !n.as_bytes().starts_with(b"."))
        .collect();
    v.sort();
    v
}

fn absolute(p: &Path) -> io::Result<PathBuf> {
    Ok(if p.is_absolute() { p.into() } else { std::env::current_dir()?.join(p) })
}

/// `realpath -ms`: absolute, with `.` and `..` resolved by name only.
pub fn normalize(p: &Path) -> io::Result<PathBuf> {
    let mut r = PathBuf::from("/");
    for c in absolute(p)?.components() {
        match c {
            Component::ParentDir => {
                r.pop();
            }
            Component::Normal(n) => r.push(n),
            _ => {}
        }
    }
    Ok(r)
}

/// `realpath -m`: symlinks resolved; components need not exist.
pub fn resolve(p: &Path) -> io::Result<PathBuf> {
    let split = |p: &Path| -> Vec<OsString> {
        p.components().rev().map(|c| c.as_os_str().to_owned()).collect()
    };
    let mut todo = split(&absolute(p)?);
    let mut r = PathBuf::from("/");
    let mut links = 0;
    while let Some(c) = todo.pop() {
        if c == "/" {
            r = PathBuf::from("/");
        } else if c == ".." {
            r.pop();
        } else if c != "." {
            r.push(&c);
            // A symlink loop is left as it is.
            if links < 64
                && let Ok(target) = fs::read_link(&r)
            {
                links += 1;
                r.pop();
                todo.extend(split(&target));
            }
        }
    }
    Ok(r)
}

/// True if absolute path `p` lies below `dir`.
pub fn is_below(p: &Path, dir: &Path) -> bool {
    let (p, d) = (p.as_os_str().as_bytes(), dir.as_os_str().as_bytes());
    p.len() > d.len() && p.starts_with(d) && p[d.len()] == b'/'
}

/// True if one of the absolute paths is, or contains, the other.
pub fn overlap(a: &Path, b: &Path) -> bool {
    a == b || is_below(a, b) || is_below(b, a)
}

/// Path of program `cmd` in `$PATH`.
pub fn find_program(cmd: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(cmd))
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

/// `a` followed by `b`, as one argument.
pub fn concat(parts: &[&OsStr]) -> OsString {
    parts.iter().copied().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlaps() {
        let o = |a: &str, b: &str| overlap(Path::new(a), Path::new(b));
        assert!(o("/a/b", "/a/b") && o("/a", "/a/b") && o("/a/b/c", "/a/b"));
        assert!(!o("/a/b", "/a/bc") && !o("/a/bc", "/a/b"));
    }

    #[test]
    fn normalizes() {
        assert_eq!(normalize(Path::new("/a/./b/../../../c/")).unwrap(), Path::new("/c"));
    }

    #[test]
    fn resolves_symlinks_and_missing_parts() {
        let t = TempDir::new().unwrap();
        let t = fs::canonicalize(&t.0).map(|p| (t, p)).unwrap();
        let link = |to: &str, name: &str| std::os::unix::fs::symlink(to, t.1.join(name)).unwrap();
        fs::create_dir_all(t.1.join("d/e")).unwrap();
        link("d/e", "l");
        link("loop", "loop");
        link("missing/x", "dangling");
        for (p, want) in [
            ("l/../f", "d/f"),
            ("no/such/../x", "no/x"),
            ("loop/a", "loop/a"),
            ("dangling/y", "missing/x/y"),
        ] {
            assert_eq!(resolve(&t.1.join(p)).unwrap(), t.1.join(want), "{p}");
        }
    }

    #[test]
    fn untrusted_fifo_does_not_block() {
        let t = TempDir::new().unwrap();
        let f = t.0.join("fifo");
        assert!(std::process::Command::new("mkfifo").arg(&f).status().unwrap().success());
        assert!(matches!(read_untrusted(&f, 10), Untrusted::Bad));
        fs::write(t.0.join("big"), [0; 11]).unwrap();
        assert!(matches!(read_untrusted(&t.0.join("big"), 10), Untrusted::Bad));
        assert!(matches!(read_untrusted(&t.0.join("none"), 10), Untrusted::Missing));
    }
}
