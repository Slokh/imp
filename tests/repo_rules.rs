//! Repository rules, checked instead of written down.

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

/// The workspace is virtual and nanocode's executor does all I/O: no `std` processes,
/// sockets or files.
#[test]
fn no_host_programs_sockets_or_files() {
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
            if module == "fs" || module.starts_with("fs::") {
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

/// Tools read messages only through lookups that take a Readable (discord/cache.rs), so none can
/// return one from a channel some reader of the current channel can't see.
#[test]
fn tools_read_messages_only_from_readable_channels() {
    for (path, source) in rust_sources().into_iter().filter(|(path, _)| path.starts_with("src/tools") || path == "src/mercator.rs") {
        let source: String = source.split("#[cfg(test)]").next().unwrap_or_default().split_whitespace().collect();
        for (raw, instead) in [
            (".message(", "message_in, or author for who wrote it"),
            (".recent(", "recent_in"),
            (".ancestors(", "message_in"),
            (".guild_memories(", "memories"),
        ] {
            for (at, _) in source.match_indices(raw) {
                assert!(source[..at].ends_with("app.rest"), "{path} calls {raw}…) on the archive, which ignores who can read the channel; use {instead}");
            }
        }
    }
}

/// Server and member ids stay out of tracked text: an example id is an obvious placeholder.
#[test]
fn no_real_discord_ids() {
    let mut found = Vec::new();
    files(&root(), &mut found);
    for path in found {
        let relative = path.strip_prefix(root()).unwrap().display().to_string();
        if relative.ends_with(".lock") || relative.ends_with("package-lock.json") || relative == ".env" {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else { continue };
        for digits in text.split(|char: char| !char.is_ascii_digit()).filter(|digits| (17..=20).contains(&digits.len())) {
            let mut distinct: Vec<u8> = digits.bytes().collect();
            distinct.sort_unstable();
            distinct.dedup();
            let placeholder = distinct.len() <= 2 || digits.contains("23456789") || digits.parse() == Ok(i64::MAX);
            assert!(placeholder, "{relative} holds {digits}, which looks like a real Discord id; use a placeholder such as 123456789012345678");
        }
    }
}

/// The columns a query sorts by while also returning them cast to text under the same name.
fn sorts_as_text(source: &str) -> Vec<String> {
    let macro_columns = source.split("concat!(\"SELECT ").nth(1).and_then(|rest| rest.split('"').next()).unwrap_or_default();
    let mut found = Vec::new();
    for (at, order) in source.match_indices("ORDER BY ") {
        // Back to the SELECT this ORDER BY belongs to, past any subquery in between.
        let (mut depth, mut columns) = (0, None);
        for (start, char) in source[..at].char_indices().rev() {
            match char {
                ')' => depth += 1,
                '(' if depth == 0 => {
                    columns = source[..start].ends_with("select!").then_some(macro_columns);
                    break;
                }
                '(' => depth -= 1,
                'S' if depth == 0 && source[start..].starts_with("SELECT ") => {
                    columns = Some(&source[start..at]);
                    break;
                }
                _ => {}
            }
        }
        let Some(columns) = columns else { continue };
        let keys = source[at + order.len()..].split(['"', ';']).next().unwrap_or_default().split(" LIMIT ").next().unwrap_or_default();
        for key in keys.split(',').filter_map(|key| key.split_whitespace().next()) {
            let cast = |(at, _): (usize, &str)| !columns[..at].ends_with(|char: char| char.is_ascii_alphanumeric() || char == '_' || char == '.');
            if columns.match_indices(&format!("{key}::text")).any(cast) {
                found.push(key.to_owned());
            }
        }
    }
    found
}

/// "SELECT id::text ... ORDER BY id" sorts the text, so 10 comes before 9 and no index helps.
#[test]
fn queries_sort_by_the_column_not_its_text() {
    for (path, source) in rust_sources() {
        let found = sorts_as_text(&source);
        assert!(found.is_empty(), "{path} sorts by the text of {found:?}; name the table, as in ORDER BY memories.id");
    }
}

#[test]
fn text_sorts_are_found() {
    let select = "concat!(\"SELECT id, created_at::text \", $rest)";
    let query = |rest: &str| sorts_as_text(&format!("{select} {rest}"));
    assert_eq!(query("\"SELECT id::text FROM a WHERE b = ANY($1) ORDER BY id LIMIT 2\""), ["id"]);
    assert_eq!(query("\"SELECT a_id::text FROM a ORDER BY rank(x, y) DESC, a_id\""), ["a_id"]);
    assert_eq!(query("select!(\"FROM (SELECT * FROM a ORDER BY created_at DESC) recent ORDER BY created_at\")"), ["created_at"]);
    for fine in
        ["\"SELECT id::text FROM a ORDER BY a.id\"", "\"SELECT memory_id::text FROM a ORDER BY id\"", "\"SELECT string_agg(x, ' ' ORDER BY at) FROM a\""]
    {
        assert!(query(fine).is_empty(), "{fine}");
    }
}

/// The names config.rs reads from the environment.
fn configured() -> Vec<String> {
    let source = fs::read_to_string(root().join("src/config.rs")).unwrap();
    let source = source.split("#[cfg(test)]").next().unwrap();
    let mut names: Vec<String> = ["env(\"", "required(\"", "number(\"", "dollars(\""]
        .iter()
        .flat_map(|call| source.split(call).skip(1).filter_map(|rest| rest.split('"').next()).map(str::to_owned).collect::<Vec<_>>())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Every setting is in .env.example, unless only the smoke run sets it, and .env.example has no dead ones.
#[test]
fn env_example_matches_the_config() {
    let example = fs::read_to_string(root().join(".env.example")).unwrap();
    let mut smoke = Vec::new();
    files(&root().join("tests/smoke"), &mut smoke);
    let smoke: String = smoke.iter().filter_map(|path| fs::read_to_string(path).ok()).collect();
    let names = configured();
    assert!(names.len() > 10, "found only {names:?} in config.rs");
    for name in &names {
        assert!(example.contains(&format!("{name}=")) || smoke.contains(name), ".env.example is missing {name}");
    }
    for line in example.lines() {
        let Some((name, _)) = line.trim_start_matches("# ").split_once('=') else { continue };
        let setting = name.bytes().all(|byte| byte.is_ascii_uppercase() || byte == b'_');
        // Docker compose reads the password.
        assert!(!setting || name == "POSTGRES_PASSWORD" || names.iter().any(|known| known == name), ".env.example sets {name}, which config.rs doesn't read");
    }
}

/// The README's invite link asks for exactly the permissions it names.
#[test]
fn the_invite_link_matches_its_permissions() {
    use twilight_model::guild::Permissions;
    let readme = fs::read_to_string(root().join("README.md")).unwrap();
    let step = readme.split("and these permissions: ").nth(1).expect("the invite step");
    let named = step.split(':').next().unwrap().replace(" and ", ", ");
    let wanted = named.split(", ").fold(Permissions::empty(), |all, name| {
        all | match name {
            "View Channels" => Permissions::VIEW_CHANNEL,
            "Read Message History" => Permissions::READ_MESSAGE_HISTORY,
            "Send Messages" => Permissions::SEND_MESSAGES,
            "Send Messages in Threads" => Permissions::SEND_MESSAGES_IN_THREADS,
            "Add Reactions" => Permissions::ADD_REACTIONS,
            "Attach Files" => Permissions::ATTACH_FILES,
            "Embed Links" => Permissions::EMBED_LINKS,
            // Send Polls and Create Events, by bit: twilight may not name them.
            "Create Polls" => Permissions::from_bits_retain(1 << 49),
            "Create Events" => Permissions::from_bits_retain(1 << 44),
            "Change Nickname" => Permissions::CHANGE_NICKNAME,
            other => panic!("README.md's invite step names {other}; add its permission here"),
        }
    });
    let link: u64 = step.split("permissions=").nth(1).unwrap().chars().take_while(char::is_ascii_digit).collect::<String>().parse().unwrap();
    assert_eq!(link, wanted.bits(), "README.md's invite link doesn't match the permissions it names");
}

fn twelve_digits_before(text: &str, at: usize) -> bool {
    at >= 12 && text[..at].bytes().rev().take(12).all(|byte| byte.is_ascii_digit()) && (at == 12 || !text.as_bytes()[at - 13].is_ascii_digit())
}

/// Production account and host ids stay out of tracked text.
#[test]
fn no_cloud_account_or_host_ids() {
    let mut found = Vec::new();
    files(&root(), &mut found);
    for path in found {
        let relative = path.strip_prefix(root()).unwrap().display().to_string();
        let Ok(text) = fs::read_to_string(&path) else { continue };
        if relative == "Cargo.lock" || relative.ends_with("package-lock.json") || relative == "tests/repo_rules.rs" {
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

/// The string literals of a source, comments left out.
fn literals(source: &str) -> Vec<String> {
    let code: String = source.lines().filter(|line| !line.trim_start().starts_with("//")).flat_map(|line| [line, "\n"]).collect();
    let (mut found, mut open, mut escaped) = (Vec::new(), None::<String>, false);
    for char in code.replace("'\"'", "''").chars() {
        match &mut open {
            Some(_) if char == '"' && !escaped => found.extend(open.take()),
            Some(text) => {
                text.push(char);
                escaped = char == '\\' && !escaped;
            }
            None if char == '"' => (open, escaped) = (Some(String::new()), false),
            None => {}
        }
    }
    found
}

/// The tables a query touches.
fn tables(sql: &str) -> Vec<&str> {
    let words: Vec<&str> = sql.split(|char: char| !(char.is_ascii_alphanumeric() || matches!(char, '_' | '.'))).filter(|word| !word.is_empty()).collect();
    words.windows(2).filter(|pair| matches!(pair[0], "FROM" | "INTO" | "UPDATE" | "JOIN")).map(|pair| pair[1]).collect()
}

/// Everything imp keeps belongs to one server, so each query over a table with a guild_id says whose rows it means.
#[test]
fn queries_name_their_server() {
    // The start-up loads, the servers imp knows, those whose data is due for deletion, and the spend cap all servers share.
    let every_server = [
        "SELECT guild_id FROM servers",
        "SELECT thread, generation::text FROM generations",
        "SELECT guild_id FROM servers WHERE removed_at < $1::bigint",
        "SELECT coalesce(sum(usd), 0)::text FROM spend WHERE kind = 'mercator' AND at > $1::bigint",
    ];
    let schema = fs::read_to_string(root().join("src/db/schema.rs")).unwrap();
    let owned: Vec<String> = literals(&schema)
        .iter()
        .filter(|text| text.contains("guild_id"))
        .filter_map(|text| text.strip_prefix("CREATE TABLE IF NOT EXISTS ")?.split_whitespace().next().map(str::to_owned))
        .collect();
    assert!(owned.len() > 10, "only found {owned:?}");
    let mut checked = 0;
    let queries = |path: &str| path == "src/db.rs" || path.starts_with("src/db/") && !matches!(path, "src/db/schema.rs" | "src/db/tests.rs");
    for (path, source) in rust_sources().into_iter().filter(|(path, _)| queries(path)) {
        for sql in literals(source.split("#[cfg(test)]").next().unwrap()) {
            // select_schedule! and select_memory! name the table, and what they are given names the server.
            let names_table = tables(&sql).iter().any(|table| owned.iter().any(|name| name == table)) && !sql.ends_with(' ');
            if (names_table || sql.starts_with("WHERE ")) && !every_server.contains(&sql.as_str()) {
                let inserts =
                    sql.split_once("INSERT INTO ").and_then(|(_, rest)| rest.split_once(')')).is_some_and(|(columns, _)| columns.contains("guild_id"));
                assert!(inserts || sql.replace(' ', "").contains("guild_id="), "{path} has a query that doesn't name its server: {sql}");
                checked += 1;
            }
        }
    }
    assert!(checked > 50, "only {checked} queries checked");
}
