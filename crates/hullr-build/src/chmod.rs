//! `--chmod` values: octal (`755`) or symbolic (`u=rwX,go=rX`).

use hullr_core::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Chmod {
    Octal(u32),
    Symbolic(Vec<Clause>),
}

/// One `who op perms` step of a symbolic mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clause {
    /// Subset of `ugo`.
    who: String,
    op: char,
    /// Subset of `rwxXstugo`.
    perms: String,
}

impl Chmod {
    /// Parse an octal or symbolic mode.
    pub fn parse(s: &str) -> Result<Self> {
        let bad = || Error::Build(format!("invalid --chmod '{s}' (use octal like 755 or symbolic like u=rwX,go=rX)"));
        let oct = s.strip_prefix("0o").unwrap_or(s);
        if !oct.is_empty() && oct.chars().all(|c| c.is_ascii_digit()) {
            return match u32::from_str_radix(oct, 8) {
                Ok(m) if m <= 0o7777 => Ok(Chmod::Octal(m)),
                _ => Err(bad()),
            };
        }
        let mut out = Vec::new();
        for part in s.split(',') {
            let ops = part.find(['+', '-', '=']).ok_or_else(bad)?;
            let (who, mut rest) = part.split_at(ops);
            if !who.chars().all(|c| "ugoa".contains(c)) {
                return Err(bad());
            }
            let who = if who.is_empty() || who.contains('a') { "ugo" } else { who };
            // `u+r-w` holds several operations for the same `who`.
            while let Some(op) = rest.chars().next() {
                rest = &rest[1..];
                let end = rest.find(['+', '-', '=']).unwrap_or(rest.len());
                let perms = &rest[..end];
                if !perms.chars().all(|c| "rwxXstugo".contains(c)) {
                    return Err(bad());
                }
                out.push(Clause { who: who.into(), op, perms: perms.into() });
                rest = &rest[end..];
            }
        }
        Ok(Chmod::Symbolic(out))
    }

    /// The mode a file with permission bits `mode` ends up with.
    pub fn apply(&self, mode: u32, is_dir: bool) -> u32 {
        let clauses = match self {
            Chmod::Octal(m) => return *m,
            Chmod::Symbolic(c) => c,
        };
        let mut m = mode & 0o7777;
        for c in clauses {
            let before = m;
            let (mut set, mut mask) = (0u32, 0u32);
            for w in c.who.chars() {
                let (shift, special) = match w {
                    'u' => (6, 0o4000),
                    'g' => (3, 0o2000),
                    _ => (0, 0),
                };
                mask |= (0o7 << shift) | if is_dir { 0 } else { special };
                for p in c.perms.chars() {
                    set |= match p {
                        'r' => 4 << shift,
                        'w' => 2 << shift,
                        'x' => 1 << shift,
                        'X' if is_dir || before & 0o111 != 0 => 1 << shift,
                        's' => special,
                        't' => 0o1000,
                        'u' => ((before >> 6) & 7) << shift,
                        'g' => ((before >> 3) & 7) << shift,
                        'o' => (before & 7) << shift,
                        _ => 0,
                    };
                }
            }
            m = match c.op {
                '+' => m | set,
                '-' => m & !set,
                _ => (m & !mask) | set,
            };
        }
        m
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn octal_and_symbolic() {
        let f = |s: &str, m, d| Chmod::parse(s).unwrap().apply(m, d);
        assert_eq!(f("755", 0o600, false), 0o755);
        assert_eq!(f("0644", 0o777, true), 0o644);
        assert_eq!(f("u=rwX,go=rX", 0o600, false), 0o644);
        assert_eq!(f("u=rwX,go=rX", 0o700, false), 0o755);
        assert_eq!(f("u=rwX,go=rX", 0o600, true), 0o755);
        assert_eq!(f("+x", 0o644, false), 0o755);
        assert_eq!(f("a-w", 0o666, false), 0o444);
        assert_eq!(f("u+s,g+s,+t", 0o755, false), 0o7755);
        assert_eq!(f("g=u", 0o640, false), 0o660);
        assert_eq!(f("u+x-w", 0o600, false), 0o500);
        for bad in ["", "9", "77777", "rw", "z+x", "u+q", "u"] {
            assert!(Chmod::parse(bad).is_err(), "{bad}");
        }
    }
}
