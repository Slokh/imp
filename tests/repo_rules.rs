//! Repository rules that used to live as prose in AGENTS.md, checked instead.

use std::{
    fs,
    path::{Path, PathBuf},
};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn files(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("dir entry").path();
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        if path.is_dir() {
            if !matches!(name, ".git" | "target" | "node_modules" | "data") {
                files(&path, found);
            }
        } else {
            found.push(path);
        }
    }
}

fn rust_sources() -> Vec<(String, String)> {
    let mut found = Vec::new();
    files(&root().join("src"), &mut found);
    found
        .into_iter()
        .filter(|path| path.extension().is_some_and(|extension| extension == "rs"))
        .map(|path| (path.strip_prefix(root()).unwrap().display().to_string(), fs::read_to_string(&path).unwrap()))
        .collect()
}

/// Everything runs on nanocode's executor and its one TLS stack.
#[test]
fn one_executor_and_one_tls_stack() {
    let lock = fs::read_to_string(root().join("Cargo.lock")).unwrap();
    let names: Vec<&str> = lock.lines().filter_map(|line| line.strip_prefix("name = \"")?.strip_suffix('"')).collect();
    for banned in ["tokio", "async-std", "smol", "openssl", "openssl-sys", "native-tls"] {
        assert!(!names.contains(&banned), "{banned} is in Cargo.lock: imp runs on nanocode's executor and TLS");
    }
    let rustls = names.iter().filter(|name| **name == "rustls").count();
    assert!(rustls <= 1, "Cargo.lock has {rustls} versions of rustls; build the one nanocode uses");
}

/// Every `std` path a source names, with `use std::{a, b::{c, d}}` trees spelled out.
fn std_paths(source: &str) -> Vec<String> {
    fn expand(prefix: &str, tree: &str, out: &mut Vec<String>) {
        let (mut depth, mut start) = (0, 0);
        let mut items = Vec::new();
        for (at, char) in tree.char_indices() {
            match char {
                '{' => depth += 1,
                '}' => depth -= 1,
                ',' if depth == 0 => {
                    items.push(&tree[start..at]);
                    start = at + 1;
                }
                _ => {}
            }
        }
        items.push(&tree[start..]);
        for item in items.into_iter().map(str::trim).filter(|item| !item.is_empty()) {
            match item.find('{') {
                Some(open) => expand(&format!("{prefix}{}", &item[..open]), &item[open + 1..item.len() - 1], out),
                // `TcpStream as Tcp` names TcpStream.
                None => match item.split(" as ").next().unwrap_or_default().trim() {
                    "self" => out.push(prefix.trim_end_matches("::").to_owned()),
                    name => out.push(format!("{prefix}{name}")),
                },
            }
        }
    }
    let mut paths = Vec::new();
    for (at, _) in source.match_indices("std::") {
        let before = source[..at].trim_end();
        if before.ends_with("use") {
            let tree: String = source[at + 5..].split(';').next().unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
            expand("std::", &tree.replace(" ::", "::").replace(":: ", "::").replace("{ ", "{").replace(" }", "}"), &mut paths);
        } else if !before.ends_with(':') {
            let path: String = source[at..].chars().take_while(|char| char.is_ascii_alphanumeric() || *char == '_' || *char == ':').collect();
            paths.push(path.trim_end_matches(':').to_owned());
        }
    }
    paths
}

/// The workspace is virtual and nanocode's executor does all I/O: no `std` processes or sockets,
/// and host files only where a command-line flag names one.
#[test]
fn no_host_programs_sockets_or_files() {
    // replay.rs reads the candidate instructions file named by --instructions.
    let host_files = ["src/replay.rs"];
    // Address types only, as fetch.rs uses to refuse private addresses; sockets come from nanocode_executor.
    let addresses = ["IpAddr", "Ipv4Addr", "Ipv6Addr", "SocketAddr", "SocketAddrV4", "SocketAddrV6"];
    for (path, source) in rust_sources() {
        for used in std_paths(&source) {
            let module = used.trim_start_matches("std::");
            let spawns = ["process::Command", "process::Child", "process::Stdio"].iter().any(|banned| module.starts_with(banned));
            assert!(!spawns && !module.starts_with("os::unix::net"), "{path} uses {used}");
            if let Some(rest) = module.strip_prefix("net") {
                let name = rest.trim_start_matches("::").split("::").next().unwrap_or_default();
                assert!(addresses.contains(&name), "{path} uses {used}; open sockets through nanocode_executor");
            }
            if (module == "fs" || module.starts_with("fs::")) && !host_files.contains(&path.as_str()) {
                panic!("{path} uses {used}; the workspace is virtual");
            }
        }
    }
}

#[test]
fn std_paths_spell_out_use_trees() {
    let source = "use std::{\n    fs,\n    net::{IpAddr, TcpStream as Tcp},\n    io::{self, Read},\n};\nfn f() { std::process::Command::new(\"sh\") }";
    assert_eq!(std_paths(source), ["std::fs", "std::net::IpAddr", "std::net::TcpStream", "std::io", "std::io::Read", "std::process::Command::new"]);
}

/// A message imp posts pings no one it wasn't asked to: every allowed_mentions turns off parsing.
#[test]
fn allowed_mentions_never_parse() {
    let mut seen = 0;
    for (path, source) in rust_sources() {
        for (at, _) in source.match_indices("\"allowed_mentions\"") {
            seen += 1;
            let rest = &source[at..source.len().min(at + 120)];
            assert!(rest.contains("\"parse\": []"), "{path}: allowed_mentions without \"parse\": [] near {:?}", &rest[..rest.len().min(80)]);
        }
    }
    assert!(seen > 0, "found no allowed_mentions at all");
}

fn twelve_digits_before(text: &str, at: usize) -> bool {
    at >= 12 && text[..at].bytes().rev().take(12).all(|byte| byte.is_ascii_digit()) && (at == 12 || !text.as_bytes()[at - 13].is_ascii_digit())
}

/// Production account and host ids stay out of tracked text.
#[test]
fn no_cloud_account_or_host_ids() {
    // Deploy plumbing that still names the account; move these to repository variables.
    let known = [".github/workflows/ci.yml", "scripts/debug.sh"];
    let mut found = Vec::new();
    files(&root(), &mut found);
    for path in found {
        let relative = path.strip_prefix(root()).unwrap().display().to_string();
        let Ok(text) = fs::read_to_string(&path) else { continue };
        if known.contains(&relative.as_str()) || relative == "Cargo.lock" || relative.ends_with("package-lock.json") || relative == "tests/repo_rules.rs" {
            continue;
        }
        for (at, _) in text.match_indices(".dkr.ecr.") {
            assert!(!twelve_digits_before(&text, at), "{relative} names an AWS account (ECR registry)");
        }
        for (at, _) in text.match_indices("arn:aws:") {
            let rest = &text[at..];
            let account = rest.find("::").map_or("", |colons| &rest[colons + 2..]);
            assert!(!(account.len() >= 12 && account.as_bytes()[..12].iter().all(u8::is_ascii_digit)), "{relative} names an AWS account (ARN)");
        }
        for (at, _) in text.match_indices("i-0") {
            let hex = text[at + 3..].bytes().take_while(u8::is_ascii_hexdigit).count();
            let starts_word = at == 0 || !text.as_bytes()[at - 1].is_ascii_alphanumeric();
            assert!(!(starts_word && hex >= 8), "{relative} names an EC2 instance");
        }
    }
}
