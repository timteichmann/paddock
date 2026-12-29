// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! Syntax of names, domains, packages and versions.

use crate::quote::quote;
use crate::ui::{Fail, Res};

pub const NAME_RE: &str = "^[a-z0-9][a-z0-9-]{0,30}$";

/// Instance, tool and setting names: `NAME_RE`.
pub fn is_name(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=31).contains(&b.len())
        && b[0] != b'-'
        && b.iter().all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

/// `label(.label)+`, or `.label(.label)+` for a wildcard; lowercase. The last
/// label must start with a letter, so IPv4 literals are rejected.
pub fn is_domain(s: &str) -> bool {
    let labels: Vec<&[u8]> =
        s.strip_prefix('.').unwrap_or(s).split('.').map(str::as_bytes).collect();
    s.len() <= 254
        && labels.len() >= 2
        && labels[labels.len() - 1].first().is_some_and(u8::is_ascii_lowercase)
        && labels.iter().all(|l| {
            (1..=63).contains(&l.len())
                && l[0] != b'-'
                && l[l.len() - 1] != b'-'
                && l.iter().all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'-'))
        })
}

/// pacman package or group name, e.g. godot, base-devel, gtk4, libc++.
pub fn is_package(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=128).contains(&b.len())
        && !matches!(b[0], b'.' | b'-')
        && b.iter().all(|c| c.is_ascii_alphanumeric() || b"@._+-".contains(c))
}

/// `1.2.3`, optionally with a `-` or `+` suffix.
pub fn is_version(s: &str) -> bool {
    let (core, suffix) = match s.find(['-', '+']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()))
        && suffix.is_none_or(|x| {
            !x.is_empty() && x.bytes().all(|c| c.is_ascii_alphanumeric() || b".-".contains(&c))
        })
}

pub fn check_name(s: &str) -> Res<()> {
    if !is_name(s) {
        die!("invalid instance name '{s}' (must match {NAME_RE})");
    }
    Ok(())
}

pub fn check_setting_name(s: &str) -> Res<()> {
    if !is_name(s) {
        die!("invalid setting name '{s}'");
    }
    Ok(())
}

pub fn check_package(s: &str) -> Res<()> {
    if !is_package(s) {
        die!("invalid package name '{s}' (an Arch repository package, e.g. godot)");
    }
    Ok(())
}

/// The domain in lowercase, or an error.
pub fn normalize_domain(s: &str) -> Res<String> {
    let d = s.to_ascii_lowercase();
    if !is_domain(&d) {
        die!(
            "invalid domain '{s}' (use example.com or .example.com; no IPs, URLs, ports or wildcards)"
        );
    }
    Ok(d)
}

/// What a list file (domains.txt, packages.txt, settings.txt) holds.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Item {
    Domain,
    Package,
    Setting,
}

/// Parses the text of list file `file`: entries separated by blanks or
/// newlines, `#` starts a comment. Returns the entries before the first
/// invalid one, and the error for that.
pub fn parse_list(text: &[u8], file: &str, item: Item) -> (Vec<String>, Option<Fail>) {
    let mut found = Vec::new();
    for (n, line) in text.split(|&b| b == b'\n').enumerate() {
        let line = line.split(|&b| b == b'#').next().unwrap_or_default();
        for word in line.split(|b| b" \t".contains(b)).filter(|w| !w.is_empty()) {
            let s = String::from_utf8_lossy(word);
            let (ok, s, what) = match item {
                Item::Domain => {
                    let d = s.to_ascii_lowercase();
                    (is_domain(&d), d, "domain")
                }
                Item::Package => (is_package(&s), s.into_owned(), "package name"),
                Item::Setting => (is_name(&s), s.into_owned(), "setting name"),
            };
            if !ok {
                let e = Fail::new(format!("{file}:{}: invalid {what} {}", n + 1, quote(word)));
                return (found, Some(e));
            }
            found.push(s);
        }
    }
    (found, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domains() {
        for d in ["example.com", ".example.com", "a-b.c0", "1.2.com", "xn--p1ai.xn--p1ai"] {
            assert!(is_domain(d), "{d}");
        }
        let long = format!("{}.com", "a".repeat(64));
        for d in [
            "",
            ".",
            "com",
            ".com",
            "1.2.3.4",
            "a..b",
            "..a.b",
            "a.b.",
            "-a.b",
            "a-.b",
            "a_b.c",
            "a.b:443",
            "*.a.b",
            "http://a.b",
            "A.b",
            "a.0b",
            "a.b\n",
            &long,
            &"a.".repeat(128),
        ] {
            assert!(!is_domain(d), "{d:?}");
        }
        assert_eq!(normalize_domain("Example.COM").unwrap(), "example.com");
    }

    #[test]
    fn names() {
        assert!(is_name("a") && is_name("0-") && is_name(&"a".repeat(31)));
        for n in ["", "-a", "A", "a_b", "a/b", "..", "a\n", &"a".repeat(32)] {
            assert!(!is_name(n), "{n:?}");
        }
    }

    #[test]
    fn packages() {
        assert!(
            is_package("libc++")
                && is_package("gtk4")
                && is_package("_x")
                && is_package(&"a".repeat(128))
        );
        for p in ["", "-rf", ".a", "a b", "a;b", "a/b", &"a".repeat(129)] {
            assert!(!is_package(p), "{p:?}");
        }
    }

    #[test]
    fn versions() {
        assert!(is_version("2.1.0") && is_version("2.1.0-beta.1") && is_version("1.0.0+x"));
        for v in ["2.1", "2.1.0.1", "latest", "2.1.0-", "2.1.0;x", "2..0", "v2.1.0"] {
            assert!(!is_version(v), "{v}");
        }
    }

    #[test]
    fn lists() {
        let (l, e) = parse_list(b"# c\nA.com b.com # x\n\n\t.c.com", "f", Item::Domain);
        assert_eq!(l, ["a.com", "b.com", ".c.com"]);
        assert!(e.is_none());
        let (l, e) = parse_list(b"a.com\nb.com 1.2.3.4\r\n", "f", Item::Domain);
        assert_eq!(l, ["a.com", "b.com"]);
        assert_eq!(e.unwrap().msg.unwrap(), "f:2: invalid domain $'1.2.3.4\\r'");
    }
}
