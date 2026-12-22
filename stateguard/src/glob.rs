//! Exclusion patterns. `*` matches within one path component, `**` across
//! components, `?` one byte, `[a-z]` / `[!a-z]` a class.

/// `text` as a pattern that matches only itself.
pub fn escape(text: &str) -> String {
    text.chars().flat_map(|c| if "*?[\\".contains(c) { vec!['\\', c] } else { vec![c] }).collect()
}

pub fn glob_match(pat: &[u8], text: &[u8]) -> bool {
    match pat.first() {
        None => text.is_empty(),
        Some(b'*') => {
            let double = pat.get(1) == Some(&b'*');
            let rest = &pat[if double { 2 } else { 1 }..];
            // "**/" also matches no directory at all: "a/**/b" matches "a/b".
            if double && rest.first() == Some(&b'/') && glob_match(&rest[1..], text) {
                return true;
            }
            let mut i = 0;
            loop {
                if glob_match(rest, &text[i..]) {
                    return true;
                }
                if i >= text.len() || (!double && text[i] == b'/') {
                    return false;
                }
                i += 1;
            }
        }
        Some(b'?') => text.first().is_some_and(|&c| c != b'/') && glob_match(&pat[1..], &text[1..]),
        Some(b'[') => {
            let Some(&c) = text.first() else { return false };
            match class(&pat[1..], c) {
                Some((hit, used)) => hit && glob_match(&pat[1 + used..], &text[1..]),
                None => c == b'[' && glob_match(&pat[1..], &text[1..]),
            }
        }
        Some(b'\\') if pat.len() > 1 => text.first() == Some(&pat[1]) && glob_match(&pat[2..], &text[1..]),
        Some(&p) => text.first() == Some(&p) && glob_match(&pat[1..], &text[1..]),
    }
}

/// `(matched, bytes used after the opening bracket)`, or `None` if unterminated.
fn class(p: &[u8], c: u8) -> Option<(bool, usize)> {
    let mut i = 0;
    let neg = matches!(p.first(), Some(b'!') | Some(b'^'));
    if neg {
        i += 1;
    }
    let mut hit = false;
    let mut first = true;
    while i < p.len() {
        if p[i] == b']' && !first {
            return Some((hit != neg, i + 1));
        }
        first = false;
        if i + 2 < p.len() && p[i + 1] == b'-' && p[i + 2] != b']' {
            hit |= p[i] <= c && c <= p[i + 2];
            i += 3;
        } else {
            hit |= p[i] == c;
            i += 1;
        }
    }
    None
}

/// A compiled list of exclusion patterns.
pub struct Excludes {
    pats: Vec<(String, Vec<u8>, Anchor)>,
}

#[derive(Clone, Copy)]
enum Anchor {
    Absolute,
    Relative,
    Name,
}

impl Excludes {
    pub fn new(patterns: &[String]) -> Excludes {
        let pats = patterns
            .iter()
            .filter(|p| !p.is_empty())
            .map(|p| {
                let b = p.as_bytes().to_vec();
                let a = if b.first() == Some(&b'/') {
                    Anchor::Absolute
                } else if b.contains(&b'/') {
                    Anchor::Relative
                } else {
                    Anchor::Name
                };
                (p.clone(), b, a)
            })
            .collect();
        Excludes { pats }
    }

    /// The first pattern that excludes the entry `rel` (root-relative) at
    /// absolute path `abs`.
    pub fn matches(&self, abs: &[u8], rel: &[u8]) -> Option<&str> {
        let name = rel.rsplit(|&c| c == b'/').next().unwrap_or(rel);
        self.pats
            .iter()
            .find(|(_, p, a)| match a {
                Anchor::Absolute => glob_match(p, abs),
                Anchor::Relative => glob_match(p, rel),
                Anchor::Name => glob_match(p, name),
            })
            .map(|(s, _, _)| s.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(p: &str, t: &str) -> bool {
        glob_match(p.as_bytes(), t.as_bytes())
    }

    #[test]
    fn wildcards() {
        assert!(m("*.o", "a.o"));
        assert!(!m("*.o", "a/b.o"));
        assert!(m("**/*.o", "a/b/c.o"));
        assert!(m("**/*.o", "c.o"));
        assert!(m("a/**/b", "a/b"));
        assert!(m("a/**/b", "a/x/y/b"));
        assert!(m("/var/lib/docker/*", "/var/lib/docker/overlay2"));
        assert!(!m("/var/lib/docker/*", "/var/lib/docker/overlay2/x"));
        assert!(m("a?c", "abc"));
        assert!(!m("a?c", "a/c"));
        assert!(m("[a-c]x", "bx"));
        assert!(!m("[!a-c]x", "bx"));
        assert!(m("[!a-c]x", "dx"));
        assert!(m("x\\*y", "x*y"));
        assert!(!m("x\\*y", "xzy"));
    }

    #[test]
    fn excludes_by_anchor() {
        let e = Excludes::new(&[".cache".into(), "/var/tmp".into(), "build/out".into()]);
        assert_eq!(e.matches(b"/home/u/.cache", b".cache"), Some(".cache"));
        assert_eq!(e.matches(b"/home/u/p/.cache", b"p/.cache"), Some(".cache"));
        assert_eq!(e.matches(b"/var/tmp", b"tmp"), Some("/var/tmp"));
        assert_eq!(e.matches(b"/home/u/tmp", b"tmp"), None);
        assert_eq!(e.matches(b"/x/build/out", b"build/out"), Some("build/out"));
        assert_eq!(e.matches(b"/x/p/build/out", b"p/build/out"), None);
    }
}
