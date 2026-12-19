// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]
//! nixos-configuration — multicall CLI over system backend(s).
use std::env;
use std::ffi::OsString;
use std::process::ExitCode;

const B0: &[&str] = &["nix", "nix-instantiate"];
const B1: &[&str] = &["nixos-rebuild", "nix-build"];
const B2: &[&str] = &["nix", "nixos-rebuild", "nix-build", "nix-instantiate"];
const MAP: &[(&str, &[&str])] = &[("eval", B0), ("build", B1), ("*", B2)];

fn try_run(backends: &[&str], args: &[OsString]) -> ExitCode {
    for b in backends {
        match nixos_configuration::run_backend(b, args) {
            Ok(Some(st)) => return ExitCode::from(if st.success() { 0 } else { 1 }),
            Ok(None) => continue,
            Err(e) => {
                eprintln!("nixos-configuration: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    eprintln!(
        "nixos-configuration: no backend found (tried: {})",
        backends.join(", ")
    );
    ExitCode::FAILURE
}

fn main() -> ExitCode {
    let argv0 = env::args().next().unwrap_or_default();
    let base = std::path::Path::new(&argv0)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let mut args: Vec<OsString> = env::args_os().skip(1).collect();
    if MAP.iter().any(|(c, _)| *c == base) {
        let backends: &[&str] = MAP
            .iter()
            .find(|(c, _)| *c == base)
            .map(|(_, b)| *b)
            .unwrap_or(&[]);
        return try_run(backends, &args);
    }
    if !args.is_empty() {
        let first = args[0].to_string_lossy().to_string();
        if let Some((_, backends)) = MAP.iter().find(|(c, _)| *c == first) {
            args.remove(0);
            return try_run(backends, &args);
        }
    }
    let backends: &[&str] = MAP
        .iter()
        .find(|(c, _)| *c == "*")
        .map(|(_, b)| *b)
        .unwrap_or(&[]);
    if backends.is_empty() {
        eprintln!("usage: nixos-configuration <command> [args]");
        return ExitCode::from(2);
    }
    try_run(backends, &args)
}
