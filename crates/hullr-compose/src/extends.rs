//! `extends:`: a service built on another one, from this file or another.

use crate::merge::merge;
use crate::resolve::{abs, scalar};
use crate::{read_file, Env};
use hullr_core::{Error, Result};
use serde_yaml::{Mapping, Value};
use std::path::{Path, PathBuf};

/// Replace every service that extends another by the merged result. `dir` is
/// what relative paths in this file refer to.
pub fn apply(root: &mut Value, file: &Path, dir: &Path, env: &Env) -> Result<()> {
    let Some(Value::Mapping(services)) = root.get("services").cloned() else { return Ok(()) };
    let mut out = Mapping::new();
    for (k, v) in &services {
        let extends = v.get("extends").is_some_and(|e| !e.is_null());
        let v = match scalar(k).filter(|_| extends) {
            Some(name) => flatten(&services, &name, file, dir, env, &mut Vec::new())?,
            None => v.clone(),
        };
        out.insert(k.clone(), v);
    }
    root["services"] = Value::Mapping(out);
    Ok(())
}

/// One service with its whole `extends` chain merged in.
fn flatten(services: &Mapping, name: &str, file: &Path, dir: &Path, env: &Env, chain: &mut Vec<(PathBuf, String)>) -> Result<Value> {
    let bad = |m: String| Error::Invalid(format!("{}: service '{name}': {m}", file.display()));
    let here = (file.to_path_buf(), name.to_string());
    if chain.contains(&here) {
        let names: Vec<&str> = chain.iter().map(|(_, s)| s.as_str()).chain([name]).collect();
        return Err(bad(format!("extends cycle: {}", names.join(" -> "))));
    }
    chain.push(here);
    let Some(Value::Mapping(own)) = services.get(name) else {
        return Err(Error::Invalid(format!("{}: extended service '{name}' not found", file.display())));
    };
    let mut own = own.clone();
    let base = match own.remove("extends") {
        None | Some(Value::Null) => None,
        Some(Value::Mapping(m)) => {
            let service = m.get("service").and_then(scalar).ok_or_else(|| bad("extends needs 'service'".into()))?;
            match m.get("file").and_then(scalar) {
                None => Some(flatten(services, &service, file, dir, env, chain)?),
                Some(f) => {
                    let other = abs(dir, &f);
                    let odir = other.parent().unwrap_or(dir).to_path_buf();
                    let root = read_file(&other, env)?;
                    let empty = Mapping::new();
                    let list = root.get("services").and_then(Value::as_mapping).unwrap_or(&empty);
                    let mut v = flatten(list, &service, &other, &odir, env, chain)?;
                    absolutize(&mut v, &odir);
                    Some(v)
                }
            }
        }
        Some(v) => {
            let service = scalar(&v).ok_or_else(|| bad("bad extends".into()))?;
            Some(flatten(services, &service, file, dir, env, chain)?)
        }
    };
    let own = Value::Mapping(own);
    Ok(match base {
        Some(b) => merge(b, own),
        None => own,
    })
}

/// Make a service's relative host paths absolute, so it can move to a
/// project in another directory.
pub fn absolutize(svc: &mut Value, dir: &Path) {
    let join = |s: &str| abs(dir, s).to_string_lossy().into_owned();
    let Value::Mapping(m) = svc else { return };
    match m.get_mut("build") {
        Some(Value::String(s)) => *s = join(s),
        Some(Value::Mapping(b)) => {
            // A context that is not given is the directory itself.
            let ctx = b.get("context").and_then(scalar).unwrap_or_else(|| ".".into());
            b.insert("context".into(), join(&ctx).into());
        }
        _ => {}
    }
    match m.get_mut("env_file") {
        Some(Value::String(s)) => *s = join(s),
        Some(Value::Sequence(items)) => {
            for it in items {
                match it {
                    Value::String(s) => *s = join(s),
                    Value::Mapping(e) => {
                        if let Some(p) = e.get("path").and_then(scalar) {
                            e.insert("path".into(), join(&p).into());
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    if let Some(Value::Sequence(items)) = m.get_mut("volumes") {
        for it in items {
            match it {
                Value::String(s) => {
                    if let Some((src, rest)) = s.split_once(':') {
                        if src.starts_with('.') {
                            *s = format!("{}:{rest}", join(src));
                        }
                    }
                }
                Value::Mapping(v) => {
                    let src = v.get("source").and_then(scalar).unwrap_or_default();
                    let bind = v.get("type").and_then(Value::as_str) == Some("bind");
                    if src.starts_with('.') || (bind && !src.is_empty() && !src.starts_with(['/', '~'])) {
                        v.insert("source".into(), join(&src).into());
                    }
                }
                _ => {}
            }
        }
    }
}
