const ALLOWED_LEADS: &[&str] = &["SELECT", "WITH", "VALUES", "TABLE"];
const FORBIDDEN: &[&str] = &[
    "INSERT",
    "UPDATE",
    "DELETE",
    "MERGE",
    "CREATE",
    "ALTER",
    "DROP",
    "TRUNCATE",
    "GRANT",
    "REVOKE",
    "COPY",
    "CALL",
    "DO",
    "SET",
    "RESET",
    "LOCK",
    "VACUUM",
    "CLUSTER",
    "REINDEX",
    "LISTEN",
    "NOTIFY",
    "PREPARE",
    "EXECUTE",
    "DEALLOCATE",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "SAVEPOINT",
    "RELEASE",
    "ABORT",
    "START",
    "END",
    "DISCARD",
    "LOAD",
    "IMPORT",
    "SECURITY",
    "ROLE",
];
const BLOCKED_IDENTIFIERS: &[&str] = &[
    "set_config",
    "current_setting",
    "query_to_xml",
    "query_to_xmlschema",
    "query_to_xml_and_xmlschema",
    "cursor_to_xml",
    "cursor_to_xmlschema",
    "cursor_to_xml_and_xmlschema",
    "table_to_xml",
    "table_to_xmlschema",
    "table_to_xml_and_xmlschema",
    "schema_to_xml",
    "schema_to_xmlschema",
    "schema_to_xml_and_xmlschema",
    "database_to_xml",
    "database_to_xmlschema",
    "database_to_xml_and_xmlschema",
    // These run a query given as text, which check can't see into.
    "ts_stat",
    "ts_rewrite",
    "pg_advisory_lock",
    "pg_try_advisory_lock",
    "pg_advisory_lock_shared",
    "pg_try_advisory_lock_shared",
    "pg_advisory_xact_lock",
    "pg_try_advisory_xact_lock",
    "pg_advisory_xact_lock_shared",
    "pg_try_advisory_xact_lock_shared",
    "pg_advisory_unlock",
    "pg_advisory_unlock_shared",
    "pg_advisory_unlock_all",
    "pg_sleep",
    "pg_sleep_for",
    "pg_sleep_until",
    "pg_notify",
    "pg_export_snapshot",
    "pg_read_file",
    "pg_read_binary_file",
    "pg_ls_dir",
    "pg_stat_file",
    "lo_import",
    "lo_export",
    "dblink",
    "dblink_exec",
];

pub fn check(sql: &str) -> Result<String, String> {
    if sql.contains('\0') {
        return Err("the query contains a NUL byte".into());
    }
    let bytes = sql.as_bytes();
    let mut i = 0;
    let mut end = bytes.len();
    let mut saw_semicolon = false;
    let mut tokens: Vec<(String, bool)> = Vec::new();

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            let mut depth = 1_usize;
            while i < bytes.len() && depth > 0 {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if depth > 0 {
                return Err("unterminated block comment".into());
            }
            continue;
        }
        if saw_semicolon {
            return Err("only one SQL statement is allowed".into());
        }
        if b == b';' {
            saw_semicolon = true;
            end = i;
            i += 1;
            continue;
        }
        if (b == b'u' || b == b'U') && bytes.get(i + 1) == Some(&b'&') {
            return Err("U& literals are not allowed".into());
        }
        if matches!(b, b'b' | b'B' | b'x' | b'X' | b'n' | b'N') && bytes.get(i + 1) == Some(&b'\'') {
            i = quoted(bytes, i + 2, false)?;
            continue;
        }
        if (b == b'e' || b == b'E') && bytes.get(i + 1) == Some(&b'\'') {
            i = quoted(bytes, i + 2, true)?;
            continue;
        }
        if b == b'\'' {
            i = quoted(bytes, i + 1, false)?;
            continue;
        }
        if b == b'$' {
            let tag_end = if bytes.get(i + 1) == Some(&b'$') {
                Some(i + 1)
            } else if bytes.get(i + 1).is_some_and(|next| next.is_ascii_alphabetic() || *next == b'_' || *next >= 0x80) {
                let mut j = i + 2;
                while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_' || bytes[j] >= 0x80) {
                    j += 1;
                }
                (j < bytes.len() && bytes[j] == b'$').then_some(j)
            } else {
                None
            };
            if let Some(tag_end) = tag_end {
                let tag = &bytes[i..=tag_end];
                i = tag_end + 1;
                let mut closed = false;
                while i + tag.len() <= bytes.len() {
                    if &bytes[i..i + tag.len()] == tag {
                        i += tag.len();
                        closed = true;
                        break;
                    }
                    i += 1;
                }
                if !closed {
                    return Err("unterminated dollar-quoted literal".into());
                }
                continue;
            }
        }
        if b == b'"' {
            i += 1;
            let mut ident = String::new();
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'"' {
                    i += 1;
                    if bytes.get(i) == Some(&b'"') {
                        ident.push('"');
                        i += 1;
                    } else {
                        closed = true;
                        break;
                    }
                } else {
                    ident.push(char::from(bytes[i]));
                    i += 1;
                }
            }
            if !closed {
                return Err("unterminated quoted identifier".into());
            }
            tokens.push((ident, true));
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$') {
                i += 1;
            }
            tokens.push((sql[start..i].to_owned(), false));
            continue;
        }
        i += 1;
    }

    let Some((first, first_quoted)) = tokens.first() else {
        return Err("the query is empty".into());
    };
    let lead = first.to_ascii_uppercase();
    if *first_quoted || !ALLOWED_LEADS.contains(&lead.as_str()) {
        return Err(format!("a query must start with SELECT, WITH, VALUES or TABLE, not {lead}"));
    }
    for (token, quoted) in &tokens {
        let lower = token.to_ascii_lowercase();
        if BLOCKED_IDENTIFIERS.contains(&lower.as_str()) {
            return Err(format!("{lower} is not allowed"));
        }
        if !*quoted && FORBIDDEN.contains(&token.to_ascii_uppercase().as_str()) {
            return Err(format!("{} is not allowed in a read-only query", token.to_ascii_uppercase()));
        }
    }
    Ok(sql[..end].trim().to_owned())
}

fn quoted(bytes: &[u8], mut i: usize, backslashes: bool) -> Result<usize, String> {
    while i < bytes.len() {
        if backslashes && bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
        } else if bytes[i] == b'\'' {
            i += 1;
            if bytes.get(i) == Some(&b'\'') {
                i += 1;
            } else {
                return Ok(i);
            }
        } else {
            i += 1;
        }
    }
    Err("unterminated quoted literal".into())
}

#[cfg(test)]
mod tests {
    use super::check;

    #[test]
    fn allows_one_read_only_statement() {
        assert_eq!(check("SELECT channel, count(*) FROM messages GROUP BY 1;").unwrap(), "SELECT channel, count(*) FROM messages GROUP BY 1");
        assert!(check("WITH x AS (SELECT 1) SELECT * FROM x -- trailing comment").is_ok());
        assert!(check("SELECT 'set role; reset' AS text, $$drop$$ AS other").is_ok());
    }

    #[test]
    fn rejects_writes_session_changes_and_extra_statements() {
        for sql in [
            "SELECT 1; RESET ROLE",
            "RESET ROLE",
            "SET ROLE imp",
            "SELECT set_config('imp.channels', '1', true)",
            "SELECT pg_catalog.set_config('imp.channels', '1', true)",
            "SELECT current_setting('imp.channels')",
            "SELECT * FROM messages; DELETE FROM messages",
            "DELETE FROM messages",
            "WITH gone AS (DELETE FROM messages RETURNING 1) SELECT * FROM gone",
            "SELECT \"set_config\"('a', 'b', true)",
            "SELECT U&\"set_config\"('a', 'b', true)",
            "EXPLAIN SELECT 1",
            "SELECT pg_sleep(10)",
            "SELECT 1 /* unterminated",
            "",
        ] {
            assert!(check(sql).is_err(), "{sql} should be rejected");
        }
    }
}
