// Copyright (C) 2026 Tim Teichmann
// SPDX-License-Identifier: GPL-2.0-or-later

//! Shell quoting like bash's `printf %q`.

use std::borrow::Cow;

/// Quotes `s` for a shell. Control and other unprintable characters come out
/// as escapes, so names chosen by the agent cannot reach the terminal raw.
pub fn quote(s: &[u8]) -> String {
    if s.is_empty() {
        return "''".into();
    }
    if s.utf8_chunks().any(|c| !c.invalid().is_empty() || c.valid().chars().any(unprintable)) {
        return ansi_c(s);
    }
    let s = String::from_utf8_lossy(s);
    let mut r = String::new();
    let mut prev = None;
    for c in s.chars() {
        let special = match c {
            '#' => prev.is_none(),
            '~' => matches!(prev, None | Some(':' | '=')),
            _ => " '\"\\|&;()<>!{}*[]?^$`,".contains(c),
        };
        if special {
            r.push('\\');
        }
        r.push(c);
        prev = Some(c);
    }
    r
}

/// `s` as it is, or quoted if it has characters that could mess up the terminal.
pub fn printable(s: &str) -> Cow<'_, str> {
    if s.chars().any(unprintable) { quote(s.as_bytes()).into() } else { s.into() }
}

fn unprintable(c: char) -> bool {
    match c {
        ' '..='~' => false,
        // escape_debug leaves exactly the printable characters alone.
        _ => c.is_control() || c.escape_debug().count() > 1,
    }
}

fn ansi_c(s: &[u8]) -> String {
    let mut r = String::from("$'");
    let octal = |r: &mut String, bytes: &[u8]| {
        for b in bytes {
            r.push_str(&format!("\\{b:03o}"));
        }
    };
    for chunk in s.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '\x07' => r.push_str("\\a"),
                '\x08' => r.push_str("\\b"),
                '\x1b' => r.push_str("\\E"),
                '\x0c' => r.push_str("\\f"),
                '\n' => r.push_str("\\n"),
                '\r' => r.push_str("\\r"),
                '\t' => r.push_str("\\t"),
                '\x0b' => r.push_str("\\v"),
                '\\' => r.push_str("\\\\"),
                '\'' => r.push_str("\\'"),
                c if unprintable(c) => octal(&mut r, c.encode_utf8(&mut [0; 4]).as_bytes()),
                c => r.push(c),
            }
        }
        octal(&mut r, chunk.invalid());
    }
    r.push('\'');
    r
}

#[cfg(test)]
mod tests {
    use super::{printable, quote};

    #[test]
    fn plain_and_special() {
        assert_eq!(quote(b""), "''");
        assert_eq!(quote(b"a/b.c-d_e"), "a/b.c-d_e");
        assert_eq!(quote(b"my hooks"), "my\\ hooks");
        assert_eq!(quote(b"#a#"), "\\#a#");
        assert_eq!(quote(b"~a~:~"), "\\~a~:\\~");
        assert_eq!(quote("ü".as_bytes()), "ü");
    }

    #[test]
    fn only_quoted_if_needed() {
        assert_eq!(printable("[::1] ü"), "[::1] ü");
        assert_eq!(printable("a\u{1b}[2J"), "$'a\\E[2J'");
        assert_eq!(printable("a\u{9b}2J"), "$'a\\302\\2332J'");
    }

    #[test]
    fn unprintable() {
        assert_eq!(quote(b"x\r\x1b[2Ky"), "$'x\\r\\E[2Ky'");
        assert_eq!(quote(b"a'\xff"), "$'a\\'\\377'");
        assert_eq!(quote("\u{85}".as_bytes()), "$'\\302\\205'");
        assert_eq!(quote("\u{202e}".as_bytes()), "$'\\342\\200\\256'");
    }
}
