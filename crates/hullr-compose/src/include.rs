//! `include:`: other compose projects loaded with their own directory and
//! environment, then added to this one.

use crate::extends::absolutize;
use crate::resolve::{abs, scalar};
use crate::{interpolate, load_files, Env, Model};
use hullr_core::{Error, Result};
use serde_yaml::{Mapping, Value};
use std::path::{Path, PathBuf};

const SECTIONS: &[&str] = &["services", "volumes", "networks", "secrets", "configs"];

/// Text or a list of text.
fn texts(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Sequence(s)) => s.iter().filter_map(scalar).collect(),
        Some(v) => scalar(v).into_iter().collect(),
        None => vec![],
    }
}

/// Load one `include` entry found in a project at `dir`.
fn load(entry: &Value, dir: &Path, env: &Env, stack: &[PathBuf]) -> Result<(Model, PathBuf)> {
    let (paths, pdir, env_files) = match entry {
        Value::Mapping(m) => (texts(m.get("path")), m.get("project_directory").and_then(scalar), texts(m.get("env_file"))),
        other => (texts(Some(other)), None, vec![]),
    };
    let files: Vec<PathBuf> = paths.iter().map(|p| abs(dir, p)).collect();
    let Some(first) = files.first() else {
        return Err(Error::Invalid("include needs a path".into()));
    };
    if let Some(f) = files.iter().find(|f| stack.contains(f)) {
        let chain: Vec<String> = stack.iter().chain([f]).map(|p| p.display().to_string()).collect();
        return Err(Error::Invalid(format!("include cycle: {}", chain.join(" -> "))));
    }
    let idir = match pdir {
        Some(d) => abs(dir, &d),
        None => first.parent().unwrap_or(dir).to_path_buf(),
    };
    // Its own variables are defaults; the including project's win.
    let mut own = Env::new();
    if env_files.is_empty() {
        if let Ok(t) = std::fs::read_to_string(idir.join(".env")) {
            own.extend(interpolate::parse_dotenv(&t));
        }
    }
    for f in env_files {
        let p = abs(dir, &f);
        let t = std::fs::read_to_string(&p).map_err(|e| Error::Invalid(format!("include env_file {}: {e}", p.display())))?;
        own.extend(interpolate::parse_dotenv(&t));
    }
    own.extend(env.clone());
    Ok((load_files(&files, &idir, &own, stack)?, idir))
}

/// Add every included project to `model`.
pub fn apply(model: &mut Model, entries: Vec<Value>, dir: &Path, env: &Env, stack: &[PathBuf]) -> Result<()> {
    for entry in entries {
        let (inc, idir) = load(&entry, dir, env, stack)?;
        for section in SECTIONS {
            let Some(Value::Mapping(items)) = inc.root.get(*section).cloned() else { continue };
            let Value::Mapping(root) = &mut model.root else { continue };
            let target = root.entry((*section).into()).or_insert_with(|| Value::Mapping(Mapping::new()));
            if target.is_null() {
                *target = Value::Mapping(Mapping::new());
            }
            let Value::Mapping(target) = target else {
                return Err(Error::Invalid(format!("'{section}' must be a mapping")));
            };
            for (k, mut v) in items {
                match *section {
                    "services" => absolutize(&mut v, &idir),
                    "secrets" => {
                        if let Some(f) = v.get("file").and_then(scalar) {
                            v["file"] = abs(&idir, &f).to_string_lossy().into_owned().into();
                        }
                    }
                    _ => {}
                }
                let name = scalar(&k).unwrap_or_default();
                match target.get(&k) {
                    Some(have) if *have != v => {
                        return Err(Error::Invalid(format!("include: {section} '{name}' is already defined differently")));
                    }
                    _ => {}
                }
                if *section == "services" {
                    let e = inc.envs.get(&name).cloned().unwrap_or_else(|| inc.env.clone());
                    model.envs.insert(name, e);
                }
                target.insert(k, v);
            }
        }
    }
    Ok(())
}
