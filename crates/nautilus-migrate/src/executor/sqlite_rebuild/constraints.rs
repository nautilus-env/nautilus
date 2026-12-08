use crate::inspector::{sqlite_identifier, sqlite_sql_tokens, sqlite_table_definitions};

struct Key<'a> {
    primary: bool,
    columns: Vec<String>,
    clause: &'a str,
    conflict: &'a str,
    inline: bool,
    descending: bool,
    indexed_options: bool,
}

fn starts_with(tokens: &[&str], words: &[&str]) -> bool {
    tokens.len() >= words.len()
        && tokens
            .iter()
            .zip(words)
            .all(|(token, word)| token.eq_ignore_ascii_case(word))
}

fn offset(sql: &str, part: &str) -> usize {
    part.as_ptr() as usize - sql.as_ptr() as usize
}

fn through<'a>(sql: &'a str, first: &str, last: &str) -> &'a str {
    &sql[offset(sql, first)..offset(sql, last) + last.len()]
}

fn conflict<'a>(sql: &'a str, tokens: &[&str]) -> &'a str {
    match tokens {
        [on, conflict, policy, ..] if starts_with(tokens, &["ON", "CONFLICT"]) => {
            through(sql, on, policy).trim_end()
        }
        _ => "",
    }
}

fn table_constraint(tokens: &[&str]) -> bool {
    tokens.first().is_some_and(|token| {
        ["CONSTRAINT", "PRIMARY", "UNIQUE", "CHECK", "FOREIGN"]
            .iter()
            .any(|keyword| token.eq_ignore_ascii_case(keyword))
    })
}

#[derive(Default)]
struct Definition<'a> {
    column: Option<String>,
    collation: Option<&'a str>,
    not_null: Option<(&'a str, &'a str)>,
    keys: Vec<Key<'a>>,
}

impl<'a> Definition<'a> {
    fn parse(sql: &'a str) -> Self {
        let tokens: Vec<_> = sqlite_sql_tokens(sql).collect();
        let inline = !table_constraint(&tokens);
        let mut def = Self {
            column: tokens
                .first()
                .filter(|_| inline)
                .map(|name| sqlite_identifier(name)),
            ..Self::default()
        };
        let mut depth = 0;
        // A named constraint's name is an identifier even if it is unquoted.
        let mut skip_name = false;
        for index in usize::from(inline)..tokens.len() {
            let tail = &tokens[index..];
            match tail[0] {
                "(" => depth += 1,
                ")" => depth -= 1,
                _ if depth != 0 => continue,
                _ if std::mem::take(&mut skip_name) => continue,
                token if token.eq_ignore_ascii_case("CONSTRAINT") => skip_name = true,
                _ if inline && starts_with(tail, &["COLLATE"]) && tail.len() >= 2 => {
                    def.collation = Some(through(sql, tail[0], tail[1]));
                    skip_name = true;
                }
                _ if inline && starts_with(tail, &["NOT", "NULL"]) => {
                    def.not_null = Some((tail[1], conflict(sql, &tail[2..])));
                }
                _ => {
                    if let Some(key) = parse_key(sql, tail, def.column.as_deref()) {
                        def.keys.push(key);
                    }
                }
            }
        }
        def
    }
}

fn parse_key<'a>(sql: &'a str, tokens: &[&str], column: Option<&str>) -> Option<Key<'a>> {
    let primary = starts_with(tokens, &["PRIMARY", "KEY"]);
    if !primary && !starts_with(tokens, &["UNIQUE"]) {
        return None;
    }
    let mut end = if primary { 2 } else { 1 };
    let mut descending = false;
    let mut indexed_options = false;
    let columns = if let Some(column) = column {
        descending = starts_with(&tokens[end..], &["DESC"]);
        if descending || starts_with(&tokens[end..], &["ASC"]) {
            end += 1;
        }
        vec![column.to_ascii_lowercase()]
    } else {
        if tokens.get(end) != Some(&"(") {
            return None;
        }
        let close = tokens.iter().position(|token| *token == ")")?;
        let columns = tokens[end + 1..close]
            .split(|token| *token == ",")
            .map(|term| {
                indexed_options |= term.len() > 1;
                term.first()
                    .map(|name| sqlite_identifier(name).to_ascii_lowercase())
            })
            .collect::<Option<_>>()?;
        end = close + 1;
        columns
    };
    let policy = conflict(sql, &tokens[end..]);
    if !policy.is_empty() {
        end += 3;
    }
    Some(Key {
        primary,
        columns,
        clause: through(
            sql,
            if column.is_some() { tokens[0] } else { sql },
            tokens[end - 1],
        ),
        conflict: policy,
        inline: column.is_some(),
        descending,
        indexed_options,
    })
}

/// Keep SQLite-specific options on columns and keys that the replacement
/// still declares. The replacement controls defaults, column types and
/// constraint membership.
pub(super) fn preserve(source: &str, replacement: &str) -> String {
    let existing: Vec<_> = sqlite_table_definitions(source)
        .into_iter()
        .map(Definition::parse)
        .collect();
    let definitions = sqlite_table_definitions(replacement);
    let (Some(first), Some(last)) = (
        definitions.first().filter(|sql| !sql.is_empty()),
        definitions.last().filter(|sql| !sql.is_empty()),
    ) else {
        return replacement.to_owned();
    };
    let mut result = replacement[..offset(replacement, first)].to_owned();
    let target: Vec<_> = definitions
        .iter()
        .map(|sql| Definition::parse(sql))
        .collect();
    let previous_key = |key: &Key<'_>| {
        existing
            .iter()
            .flat_map(|def| &def.keys)
            .find(|old| old.primary == key.primary && old.columns == key.columns)
    };

    let can_preserve_table_key = |key: &Key<'_>| key.conflict.is_empty() && !key.indexed_options;
    let mut rendered = Vec::new();
    for (&definition, def) in definitions.iter().zip(&target) {
        let mut sql = definition.to_owned();
        let last_token = sqlite_sql_tokens(definition).last().unwrap_or(definition);
        let end = offset(definition, last_token) + last_token.len();
        if let Some(name) = &def.column {
            let prior = existing.iter().find(|old| {
                old.column
                    .as_ref()
                    .is_some_and(|old| old.eq_ignore_ascii_case(name))
            });
            let mut inserts = Vec::new();
            if let Some(previous) = prior {
                if let (Some((null, "")), Some((_, policy))) = (def.not_null, previous.not_null)
                    && !policy.is_empty()
                {
                    inserts.push((offset(definition, null) + null.len(), policy));
                }
                if def.collation.is_none()
                    && let Some(collation) = previous.collation
                {
                    inserts.push((end, collation));
                }
            }
            for key in &def.keys {
                if key.conflict.is_empty()
                    && let Some(previous) = previous_key(key)
                    && !previous.conflict.is_empty()
                {
                    // The generated inline key has AUTOINCREMENT after this clause.
                    inserts.push((
                        offset(definition, key.clause) + key.clause.len(),
                        previous.conflict,
                    ));
                }
            }
            for key in target
                .iter()
                .filter(|def| def.column.is_none())
                .flat_map(|def| &def.keys)
                .filter(|key| can_preserve_table_key(key))
            {
                if let Some(previous) = previous_key(key)
                    // INTEGER PRIMARY KEY DESC is special only when inline.
                    && previous.primary && previous.inline && previous.descending
                    && previous.columns[0].eq_ignore_ascii_case(name)
                {
                    inserts.push((end, previous.clause));
                }
            }
            inserts.sort_by_key(|(at, _)| *at);
            for (at, clause) in inserts.into_iter().rev() {
                sql.insert_str(at, &format!(" {clause}"));
            }
        } else if let Some(key) = def.keys.first()
            && can_preserve_table_key(key)
            && let Some(previous) = previous_key(key)
        {
            if !previous.inline {
                sql = previous.clause.to_owned();
            } else if previous.primary && previous.descending {
                continue; // Preserved inline with its column.
            } else if !previous.conflict.is_empty() {
                sql.insert_str(end, &format!(" {}", previous.conflict));
            }
        }
        if end < definition.len() && sql.ends_with(&definition[end..]) {
            sql.push('\n');
        }
        rendered.push(sql);
    }
    result.push_str(&rendered.join(",\n  "));
    result.push_str(&replacement[offset(replacement, last) + last.len()..]);
    result
}
