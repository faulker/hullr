//! Compares hullr's command tree with a snapshot of Docker's.
//!
//! `tests/docker-cli.txt` lists every Docker command, and `COMMAND --flag [-s]`
//! for its flags. `tests/docker-cli-missing.txt` lists what hullr lacks, one
//! `PREFIX<TAB>reason` per line; a command covers everything below it. Both
//! must stay accurate.

use super::Cli;
use clap::{Command, CommandFactory};
use std::collections::BTreeMap;

const DOCKER: &str = include_str!("../../tests/docker-cli.txt");
const MISSING: &str = include_str!("../../tests/docker-cli-missing.txt");

/// Follow `words` down the clap tree, honoring aliases.
fn find<'a>(root: &'a Command, words: &[&str]) -> Option<&'a Command> {
    words.iter().try_fold(root, |c, w| c.find_subcommand(w))
}

/// Whether hullr has a snapshot entry.
fn has(root: &Command, entry: &str) -> bool {
    let (path, flag) = match entry.split_once(" --") {
        Some((p, f)) => (p, Some(f)),
        None => (entry, None),
    };
    let Some(cmd) = find(root, &path.split(' ').collect::<Vec<_>>()) else { return false };
    let Some(flag) = flag else { return true };
    let (long, short) = match flag.split_once(" -") {
        Some((l, s)) => (l, s.chars().next()),
        None => (flag, None),
    };
    cmd.get_arguments().any(|a| {
        let long_ok = a.get_long() == Some(long) || a.get_all_aliases().is_some_and(|l| l.contains(&long));
        long_ok && (short.is_none() || a.get_short() == short || a.get_all_short_aliases().is_some_and(|l| short.is_some_and(|s| l.contains(&s))))
    })
}

/// Whether a missing-list prefix covers an entry.
fn covers(prefix: &str, entry: &str) -> bool {
    entry == prefix || (!prefix.contains(" --") && entry.strip_prefix(prefix).is_some_and(|r| r.starts_with(' ')))
}

#[test]
fn every_docker_command_is_present_or_explained() {
    let mut root = Cli::command();
    root.build();
    let mut used: BTreeMap<&str, bool> = BTreeMap::new();
    for l in MISSING.lines().filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let (prefix, reason) = l.split_once('\t').unwrap_or_else(|| panic!("no reason: {l}"));
        assert!(!reason.trim().is_empty(), "no reason: {l}");
        assert!(used.insert(prefix, false).is_none(), "listed twice: {prefix}");
    }
    let mut unexplained = vec![];
    for entry in DOCKER.lines() {
        if has(&root, entry) {
            continue;
        }
        let mut hit = false;
        for (_, u) in used.iter_mut().filter(|(p, _)| covers(p, entry)) {
            *u = true;
            hit = true;
        }
        if !hit {
            unexplained.push(entry);
        }
    }
    assert!(unexplained.is_empty(), "missing from hullr without a reason:\n{}", unexplained.join("\n"));
    let stale: Vec<_> = used.iter().filter(|(_, u)| !**u).map(|(p, _)| *p).collect();
    assert!(stale.is_empty(), "listed as missing but present (or not in Docker): {stale:?}");
}

#[test]
fn definition_is_valid() {
    Cli::command().debug_assert();
}

#[test]
fn update_flags_parse() {
    use clap::Parser;
    let cli = super::Cli::try_parse_from(["hullr", "update", "--check"]).unwrap();
    assert!(matches!(cli.command, super::Command::Update(super::UpdateArgs { check: true, yes: false })));
    let cli = super::Cli::try_parse_from(["hullr", "update", "-y"]).unwrap();
    assert!(matches!(cli.command, super::Command::Update(super::UpdateArgs { check: false, yes: true })));
}

#[test]
fn network_commands_parse() {
    use clap::Parser;
    let ok = |args: &[&str]| {
        let mut v = vec!["hullr", "network"];
        v.extend_from_slice(args);
        super::Cli::try_parse_from(v)
    };
    for good in [
        &["create", "-d", "bridge", "--subnet", "10.5.0.0/16", "--dns", "1.1.1.1", "--dns", "9.9.9.9", "--dns-search", "lan", "--internal", "--label", "a=1", "n"][..],
        &["rm", "-f", "a", "b"],
        &["remove", "a"],
        &["prune", "-f"],
        &["connect", "--alias", "x", "--alias", "y", "--ip", "10.5.0.4", "n", "c"],
        &["disconnect", "-f", "n", "c"],
        &["leases", "--format", "json", "n"],
        &["dns", "--format", "json", "n"],
        &["defaults"],
        &["defaults", "--dns", "1.1.1.1", "--dns-search", "lan", "--dns-option", "ndots:2", "--embedded-dns", "false", "--subnet-start", "20", "--reset"],
    ] {
        assert!(ok(good).is_ok(), "{good:?}");
    }
    for bad in [&["create"][..], &["rm"], &["connect", "n"], &["disconnect", "n"], &["defaults", "--subnet-start", "0"], &["defaults", "--embedded-dns", "maybe"]] {
        assert!(ok(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn vm_restart_parses() {
    use clap::Parser;
    let cli = super::Cli::try_parse_from(["hullr", "vm", "restart"]).unwrap();
    assert!(matches!(cli.command, super::Command::Vm(super::VmCmd::Restart)));
}
