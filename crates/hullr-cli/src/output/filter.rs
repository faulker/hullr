//! `--filter KEY=VALUE` parsing and matching.

use anyhow::{bail, Result};
use std::collections::BTreeMap;

/// Parsed filters. Values of one key are alternatives; keys must all match.
#[derive(Debug, Default)]
pub struct Filters(BTreeMap<String, Vec<String>>);

impl Filters {
    /// Parse, rejecting keys not in `allowed`.
    pub fn parse(list: &[String], allowed: &[&str]) -> Result<Self> {
        let mut m: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for f in list {
            let Some((k, v)) = f.split_once('=') else { bail!("bad filter '{f}' (want KEY=VALUE)") };
            if !allowed.contains(&k) {
                bail!("unknown filter '{k}' (supported: {})", allowed.join(", "));
            }
            m.entry(k.to_string()).or_default().push(v.to_string());
        }
        Ok(Self(m))
    }

    pub fn get(&self, key: &str) -> &[String] {
        self.0.get(key).map(Vec::as_slice).unwrap_or_default()
    }

    /// True if `key` was not given or any of its values satisfies `f`.
    pub fn any(&self, key: &str, f: impl Fn(&str) -> bool) -> bool {
        self.0.get(key).is_none_or(|vs| vs.iter().any(|v| f(v)))
    }

    /// Like `any`, for a boolean property.
    pub fn flag(&self, key: &str, actual: bool) -> Result<bool> {
        for v in self.get(key) {
            match v.as_str() {
                "true" | "1" => {
                    if !actual {
                        return Ok(false);
                    }
                }
                "false" | "0" => {
                    if actual {
                        return Ok(false);
                    }
                }
                _ => bail!("filter {key} wants true or false, not '{v}'"),
            }
        }
        Ok(true)
    }

    /// Every `label=KEY[=VALUE]` must match, as in Docker.
    pub fn labels(&self, labels: &BTreeMap<String, String>) -> bool {
        self.get("label").iter().map(|l| label(l)).all(|(k, v)| labels.get(&k).is_some_and(|x| v.as_ref().is_none_or(|v| v == x)))
    }
}

/// Split `KEY[=VALUE]`.
pub fn label(s: &str) -> (String, Option<String>) {
    match s.split_once('=') {
        Some((k, v)) => (k.to_string(), Some(v.to_string())),
        None => (s.to_string(), None),
    }
}

/// Shell-style match where `*` matches any run of characters and `?` one.
pub fn glob(pattern: &str, s: &str) -> bool {
    let (p, s): (Vec<char>, Vec<char>) = (pattern.chars().collect(), s.chars().collect());
    let (mut i, mut j, mut star) = (0, 0, None);
    while j < s.len() {
        if i < p.len() && p[i] == '*' {
            star = Some((i, j));
            i += 1;
        } else if i < p.len() && (p[i] == '?' || p[i] == s[j]) {
            i += 1;
            j += 1;
        } else if let Some((si, sj)) = star {
            i = si + 1;
            j = sj + 1;
            star = Some((si, sj + 1));
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching() {
        let f = Filters::parse(&["name=a".into(), "name=b".into(), "label=x=1".into(), "label=y".into()], &["name", "label"]).unwrap();
        assert!(f.any("name", |v| v == "b") && !f.any("name", |v| v == "c") && f.any("other", |_| false));
        let l = |v: &[(&str, &str)]| v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        assert!(f.labels(&l(&[("x", "1"), ("y", "")])));
        assert!(!f.labels(&l(&[("x", "2"), ("y", "")])) && !f.labels(&l(&[("x", "1")])));
        assert!(Filters::parse(&["nope=1".into()], &["name"]).is_err());
        assert!(Filters::parse(&["name".into()], &["name"]).is_err());
        let d = Filters::parse(&["dangling=true".into()], &["dangling"]).unwrap();
        assert!(d.flag("dangling", true).unwrap() && !d.flag("dangling", false).unwrap());
    }

    #[test]
    fn globs() {
        assert!(glob("ng*x:?at*", "nginx:latest") && glob("*", "") && glob("a", "a"));
        assert!(!glob("a?", "a") && !glob("a*b", "ac"));
    }
}
