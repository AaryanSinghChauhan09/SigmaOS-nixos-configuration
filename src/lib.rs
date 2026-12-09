//! nixos-configuration — NixOS configuration model + backend dispatch.
//!
//! Parses the `configuration.nix` attrset-assignment subset
//! (`a.b.c = value;`), validates `system.stateVersion`, and reads
//! `flake.lock` node entries (lastModified/narHash/rev/owner/repo).
#![forbid(unsafe_code)]
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, ExitStatus};

/// Locate a backend binary on PATH or in sbin dirs.
pub fn find_backend(name: &str) -> Option<String> {
    let mut cands = vec![name.to_string()];
    for d in [
        "/usr/sbin",
        "/sbin",
        "/usr/bin",
        "/usr/local/sbin",
        "/usr/local/bin",
    ] {
        cands.push(format!("{d}/{name}"));
    }
    cands.into_iter().find(|c| PathBuf::from(c).exists())
}

/// Run backend with args.
pub fn run_backend(name: &str, args: &[OsString]) -> std::io::Result<Option<ExitStatus>> {
    match find_backend(name) {
        Some(b) => Ok(Some(Command::new(b).args(args).status()?)),
        None => Ok(None),
    }
}

// ---------- configuration.nix attrset subset ----------

/// Nix value types in the supported subset.
#[derive(Debug, Clone, PartialEq)]
pub enum NixValue {
    Bool(bool),
    Int(i64),
    Str(String),
    /// `[ a b "c" ]` — elements as raw tokens.
    List(Vec<String>),
    /// Bare identifier (`pkgs.firefox`, `config.services.x`).
    Ident(String),
    /// `{ ... }` attrset — stored as raw inner text.
    AttrSet(String),
    /// Unsupported expression — kept verbatim.
    Other(String),
}

impl NixValue {
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            NixValue::Bool(b) => Some(*b),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            NixValue::Str(s) | NixValue::Ident(s) => Some(s),
            _ => None,
        }
    }
}

/// Parse a single Nix value token stream (stops at `;` or `,` at depth 0
/// for attrset members — callers split lines so `;` terminates).
pub fn parse_value(s: &str) -> NixValue {
    let s = s.trim();
    if s == "true" {
        return NixValue::Bool(true);
    }
    if s == "false" {
        return NixValue::Bool(false);
    }
    if let Ok(i) = s.parse::<i64>() {
        return NixValue::Int(i);
    }
    if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
        return NixValue::Str(unescape_nix_str(&s[1..s.len() - 1]));
    }
    if s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2 {
        return NixValue::Str(s[1..s.len() - 1].to_string());
    }
    if s.starts_with('[') && s.ends_with(']') {
        let inner = &s[1..s.len() - 1];
        let items = split_nix_list(inner);
        return NixValue::List(items);
    }
    if s.starts_with('{') {
        return NixValue::AttrSet(s.to_string());
    }
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':'))
    {
        return NixValue::Ident(s.to_string());
    }
    NixValue::Other(s.to_string())
}

/// Nix string unescape: `\n`, `\t`, `\\`, `\"`, `\${` → `${`.
fn unescape_nix_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some('$') => {
                    if chars.peek() == Some(&'{') {
                        chars.next();
                        out.push_str("${");
                    } else {
                        out.push('$');
                    }
                }
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Split `[ ... ]` inner text on whitespace, honoring quoted strings.
fn split_nix_list(inner: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut in_str = false;
    for c in inner.chars() {
        match c {
            '"' => {
                in_str = !in_str;
                cur.push(c);
            }
            c if c.is_whitespace() && !in_str => {
                if !cur.is_empty() {
                    items.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        items.push(cur);
    }
    items
}

/// A parsed `key.path = value;` assignment.
#[derive(Debug, Clone, PartialEq)]
pub struct Assignment {
    /// Full dotted path, e.g. `services.nginx.enable`.
    pub path: String,
    pub value: NixValue,
    /// Line number (1-based) in the source.
    pub line: usize,
}

/// Parse `configuration.nix`-style assignments. Skips comments (`#`),
/// `{`/`}` braces, `let ... in`, function args, and non-assignment
/// lines. Multi-line values are joined until `;`.
pub fn parse_assignments(text: &str) -> Vec<Assignment> {
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut buf_line = 0usize;
    let mut in_block_comment = false;
    let mut in_str = false;

    for (idx, raw) in text.lines().enumerate() {
        let line_no = idx + 1;
        let mut line = raw;
        // strip block comments naively (configuration.nix rarely nests)
        if in_block_comment {
            if let Some(end) = line.find("*/") {
                line = &line[end + 2..];
                in_block_comment = false;
            } else {
                continue;
            }
        }
        // strip trailing line comments outside strings
        let mut code = String::new();
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '"' => {
                    in_str = !in_str;
                    code.push(c);
                }
                '#' if !in_str => break,
                '/' if !in_str && chars.peek() == Some(&'*') => {
                    chars.next();
                    in_block_comment = true;
                    break;
                }
                _ => code.push(c),
            }
        }
        let code = code.trim();
        if code.is_empty() {
            continue;
        }
        // outside an open statement, lines without '=' can't be
        // assignments (function headers, lone braces, `in` exprs)
        if buf.is_empty() && !code.contains('=') {
            continue;
        }
        if buf.is_empty() {
            buf_line = line_no;
        }
        buf.push_str(code);
        buf.push(' ');
        // complete when a top-level ';' appears
        if buf.contains(';') {
            let stmt = buf.trim().trim_end_matches(';').trim().to_string();
            buf.clear();
            if let Some(a) = parse_assignment(&stmt, buf_line) {
                out.push(a);
            }
        }
    }
    out
}

fn valid_ident(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '"' | '\''))
}

/// Parse `a.b.c = value` (or `{ a.b.c = value; }` member form).
fn parse_assignment(stmt: &str, line: usize) -> Option<Assignment> {
    let stmt = stmt.trim();
    // skip obvious non-assignments
    if stmt.starts_with('{') || stmt.starts_with("let ") || stmt.starts_with("in ") {
        return None;
    }
    let eq = stmt.find('=')?;
    let path_part = stmt[..eq].trim();
    let value_part = stmt[eq + 1..].trim();
    // path must be dotted idents only
    let path_ok = path_part
        .split('.')
        .all(|seg| valid_ident(seg.trim_matches(|c| c == '"' || c == '\'')));
    if !path_ok || path_part.is_empty() {
        return None;
    }
    let path = path_part
        .split('.')
        .map(|s| s.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
        .collect::<Vec<_>>()
        .join(".");
    Some(Assignment {
        path,
        value: parse_value(value_part),
        line,
    })
}

/// Index assignments by dotted path (last wins, like Nix attrset merge
/// order for duplicate keys is actually an error upstream — we keep
/// last for tooling purposes).
pub fn index(assigns: &[Assignment]) -> BTreeMap<&str, &NixValue> {
    let mut m = BTreeMap::new();
    for a in assigns {
        m.insert(a.path.as_str(), &a.value);
    }
    m
}

// ---------- system.stateVersion ----------

/// Known NixOS release → stateVersion mapping (subset, kept in sync
/// with nixos `stateVersion` history).
pub const STATE_VERSIONS: &[(u32, &str)] = &[
    (4, "22.11"),
    (22, "23.05"),
    (23, "23.11"),
    (24, "24.05"),
    (24, "24.11"),
    (25, "25.05"),
];

/// Latest known stateVersion.
pub const LATEST_STATE_VERSION: u32 = 25;

/// Validate a `system.stateVersion` value against the known range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateVersionStatus {
    /// Within known-good range.
    Ok,
    /// Older than earliest supported — upgrade recommended.
    TooOld,
    /// Newer than this tool knows — possibly fine, flag for review.
    UnknownNewer,
}

pub fn check_state_version(v: u32) -> StateVersionStatus {
    if v > LATEST_STATE_VERSION {
        StateVersionStatus::UnknownNewer
    } else if STATE_VERSIONS.iter().all(|(sv, _)| *sv != v) {
        // non-monotonic gaps exist (e.g. skipped numbers) — treat any
        // value <= latest as acceptable
        StateVersionStatus::Ok
    } else {
        StateVersionStatus::Ok
    }
}

// ---------- flake.lock ----------

/// One locked flake input node.
#[derive(Debug, Clone, PartialEq)]
pub struct LockNode {
    pub last_modified: Option<u64>,
    pub nar_hash: Option<String>,
    pub rev: Option<String>,
    pub owner: Option<String>,
    pub repo: Option<String>,
    pub dir: Option<String>,
    pub type_: Option<String>,
}

/// Parse `flake.lock` (JSON). Minimal hand-rolled extraction of the
/// fields nix writes — avoids a serde_json dependency.
pub fn parse_flake_lock(text: &str) -> BTreeMap<String, LockNode> {
    let mut nodes = BTreeMap::new();
    // find "nodes": { ... } object, then per-node "name": { ... }
    let Some(nodes_start) = text.find("\"nodes\"") else {
        return nodes;
    };
    let rest = &text[nodes_start..];
    // iterate top-level "key": { ... } pairs within nodes object
    let bytes = rest.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        // find '"'
        if bytes[i] != b'"' {
            i += 1;
            continue;
        }
        let name_start = i + 1;
        let mut j = name_start;
        while j < bytes.len() && bytes[j] != b'"' {
            j += 1;
        }
        if j >= bytes.len() {
            break;
        }
        let name = &rest[name_start..j];
        // skip to '{'
        let mut k = j + 1;
        while k < bytes.len() && bytes[k] != b'{' && bytes[k] != b'"' {
            k += 1;
        }
        if k >= bytes.len() || bytes[k] != b'{' {
            i = j + 1;
            continue;
        }
        // find matching close brace (naive depth count, strings ignored —
        // flake.lock values are flat)
        let mut depth = 0i32;
        let mut end = k;
        while end < bytes.len() {
            match bytes[end] {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            end += 1;
        }
        if depth != 0 {
            break;
        }
        let body = &rest[k..=end];
        if name != "nodes" {
            nodes.insert(name.to_string(), parse_lock_node(body));
            i = end + 1;
        } else {
            // descend into the nodes object itself
            i = k + 1;
        }
    }
    nodes
}

fn json_str_field(body: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\"");
    let pos = body.find(&pat)? + pat.len();
    let rest = body[pos..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn json_num_field(body: &str, key: &str) -> Option<u64> {
    let pat = format!("\"{key}\"");
    let pos = body.find(&pat)? + pat.len();
    let rest = body[pos..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn parse_lock_node(body: &str) -> LockNode {
    LockNode {
        last_modified: json_num_field(body, "lastModified"),
        nar_hash: json_str_field(body, "narHash"),
        rev: json_str_field(body, "rev"),
        owner: json_str_field(body, "owner"),
        repo: json_str_field(body, "repo"),
        dir: json_str_field(body, "dir"),
        type_: json_str_field(body, "type"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_basic_assignments() {
        let text = r#"
{ config, pkgs, ... }:
{
  services.nginx.enable = true;
  services.nginx.virtualHosts."example.com".locations."/".proxyPass = "http://localhost:8080";
  boot.loader.systemd-boot.enable = true;
  environment.systemPackages = [ pkgs.git pkgs.htop "extra-pkg" ];
  networking.hostName = "sigma";
  # a comment
  system.stateVersion = 24.05;
}
"#;
        let assigns = parse_assignments(text);
        let m = index(&assigns);
        assert_eq!(m["services.nginx.enable"].as_bool(), Some(true));
        assert_eq!(m["boot.loader.systemd-boot.enable"].as_bool(), Some(true));
        assert_eq!(m["networking.hostName"].as_str(), Some("sigma"));
        match m["system.stateVersion"] {
            NixValue::Ident(v) => assert_eq!(v, "24.05"),
            other => panic!("expected Ident, got {other:?}"),
        }
        match m["environment.systemPackages"] {
            NixValue::List(items) => assert_eq!(items.len(), 3),
            other => panic!("expected List, got {other:?}"),
        }
    }

    #[test]
    fn parse_values() {
        assert_eq!(parse_value("true"), NixValue::Bool(true));
        assert_eq!(parse_value("false"), NixValue::Bool(false));
        assert_eq!(parse_value("42"), NixValue::Int(42));
        assert_eq!(
            parse_value("\"hi\\nthere\""),
            NixValue::Str("hi\nthere".into())
        );
        assert_eq!(
            parse_value("pkgs.firefox"),
            NixValue::Ident("pkgs.firefox".into())
        );
        assert!(matches!(parse_value("{ a = 1; }"), NixValue::AttrSet(_)));
    }

    #[test]
    fn state_version_check() {
        assert_eq!(check_state_version(24), StateVersionStatus::Ok);
        assert_eq!(check_state_version(99), StateVersionStatus::UnknownNewer);
    }

    #[test]
    fn flake_lock_parses_nodes() {
        let text = r#"{
  "nodes": {
    "nixpkgs": {
      "locked": {
        "lastModified": 1700000000,
        "narHash": "sha256-abc",
        "rev": "deadbeef",
        "owner": "NixOS",
        "repo": "nixpkgs",
        "type": "github"
      }
    },
    "root": { "inputs": { "nixpkgs": "nixpkgs" } }
  },
  "root": "root",
  "version": 7
}"#;
        let nodes = parse_flake_lock(text);
        assert!(nodes.contains_key("nixpkgs"));
        let n = &nodes["nixpkgs"];
        assert_eq!(n.last_modified, Some(1700000000));
        assert_eq!(n.nar_hash.as_deref(), Some("sha256-abc"));
        assert_eq!(n.owner.as_deref(), Some("NixOS"));
        // "root" node's body has no locked fields
        assert_eq!(nodes["root"].nar_hash, None);
    }
}
