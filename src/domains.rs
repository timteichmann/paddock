// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! Allowlist entries: exact (`a.b`) or wildcard (`.a.b`).

use std::collections::BTreeSet;

/// True if wildcard or exact entry `entry` allows `d` (itself maybe a wildcard).
fn covers(entry: &str, d: &str) -> bool {
    entry == d || (entry.starts_with('.') && (d == &entry[1..] || d.ends_with(entry)))
}

/// First of `entries` that allows `d`.
pub fn covering<'a>(entries: &'a [String], d: &str) -> Option<&'a str> {
    entries.iter().map(String::as_str).find(|e| covers(e, d))
}

/// Sorted, without duplicates and entries covered by a wildcard: Squid treats
/// overlaps as fatal.
pub fn dedupe(entries: &[String]) -> Vec<String> {
    let all: BTreeSet<&str> = entries.iter().map(String::as_str).collect();
    let covered = |d: &str| {
        // ".x" for d itself, then for each parent domain of d.
        let mut rest = d.strip_prefix('.');
        if rest.is_none() {
            if all.contains(format!(".{d}").as_str()) {
                return true;
            }
            rest = Some(d);
        }
        let mut s = rest.unwrap_or(d);
        while let Some(i) = s.find('.') {
            if all.contains(&s[i..]) {
                return true;
            }
            s = &s[i + 1..];
        }
        false
    };
    all.iter().filter(|d| !covered(d)).map(|d| d.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(l: &[&str]) -> Vec<String> {
        l.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn dedupes() {
        let l =
            v(&["b.com", ".a.com", "a.com", "x.a.com", ".x.a.com", "ba.com", "b.com", "y.b.com"]);
        assert_eq!(dedupe(&l), [".a.com", "b.com", "ba.com", "y.b.com"]);
    }

    #[test]
    fn covering_entry() {
        let l = v(&["notexample.com", ".example.com"]);
        assert_eq!(covering(&l, "api.example.com"), Some(".example.com"));
        assert_eq!(covering(&l, "example.com"), Some(".example.com"));
        assert_eq!(covering(&l, ".x.example.com"), Some(".example.com"));
        assert_eq!(covering(&l, "anexample.com"), None);
        assert_eq!(covering(&l, "a.notexample.com"), None);
    }
}
