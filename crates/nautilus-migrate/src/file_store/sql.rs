//! Statement boundaries for migration files, without parsing SQL expressions.

enum State<'a> {
    Sql,
    Quote { end: u8, backslash_escape: bool },
    LineComment,
    BlockComment(usize),
    DollarQuote(&'a str),
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Header {
    #[default]
    Start,
    Create,
    Routine,
    Other,
}

/// Where the current statement stands inside parentheses and routine bodies,
/// whose inner semicolons do not end it.
///
/// A body opens at `BEGIN` once the statement has named a trigger, procedure,
/// function or event, which covers SQLite and MySQL triggers, MySQL stored
/// programs and PostgreSQL `BEGIN ATOMIC`. Inside it, `BEGIN` and `CASE` open
/// and `END` or MySQL's `END CASE` closes; MySQL's `END IF`, `END LOOP`,
/// `END WHILE` and `END REPEAT` close constructs that were never counted.
#[derive(Default)]
struct Nesting {
    header: Header,
    blocks: usize,
    parens: usize,
    end_pending: bool,
}

impl Nesting {
    fn word(&mut self, word: &str) {
        let is = |keyword: &str| word.eq_ignore_ascii_case(keyword);
        if std::mem::take(&mut self.end_pending) {
            if is("IF") || is("LOOP") || is("WHILE") || is("REPEAT") {
                return;
            }
            self.blocks -= 1;
            if is("CASE") {
                return;
            }
        }
        self.header = match self.header {
            Header::Start if is("CREATE") || is("ALTER") => Header::Create,
            Header::Start => Header::Other,
            Header::Create if is("TRIGGER") || is("PROCEDURE") || is("FUNCTION") || is("EVENT") => {
                Header::Routine
            }
            Header::Create if is("TABLE") || is("VIEW") || is("INDEX") => Header::Other,
            header => header,
        };
        if self.blocks > 0 {
            if is("BEGIN") || is("CASE") {
                self.blocks += 1;
            } else if is("END") {
                self.end_pending = true;
            }
        } else if self.header == Header::Routine && is("BEGIN") {
            self.blocks = 1;
        }
    }

    fn settle(&mut self) {
        if std::mem::take(&mut self.end_pending) {
            self.blocks -= 1;
        }
    }

    fn ends_at_semicolon(&mut self) -> bool {
        self.settle();
        self.blocks == 0 && self.parens == 0
    }
}

pub(super) fn split_statements(content: &str, mysql_sql_mode: Option<&str>) -> Vec<String> {
    let is_mysql = mysql_sql_mode.is_some();
    let has_mode = |mode: &str| {
        mysql_sql_mode.is_some_and(|modes| {
            modes
                .split(',')
                .any(|value| value.eq_ignore_ascii_case(mode))
        })
    };
    let mysql_backslash_escapes = is_mysql && !has_mode("NO_BACKSLASH_ESCAPES");
    let ansi_quotes = has_mode("ANSI_QUOTES");
    let bytes = content.as_bytes();
    let mut state = State::Sql;
    let mut nesting = Nesting::default();
    let mut statements = Vec::new();
    let mut start = 0;
    let mut pos = 0;
    let mut has_sql = false;
    while pos < bytes.len() {
        let byte = bytes[pos];
        let next = bytes.get(pos + 1).copied();
        match state {
            State::Sql => match (byte, next) {
                (b'-', Some(b'-'))
                    if !is_mysql
                        || bytes.get(pos + 2).is_none_or(|byte| {
                            byte.is_ascii_whitespace() || byte.is_ascii_control()
                        }) =>
                {
                    state = State::LineComment;
                    pos += 1;
                }
                (b'#', _) if is_mysql => state = State::LineComment,
                (b'/', Some(b'*')) => {
                    state = State::BlockComment(1);
                    pos += 1;
                }
                (b'\'' | b'"' | b'`' | b'[', _) if byte != b'[' || !is_mysql => {
                    let backslash_escape = if is_mysql {
                        mysql_backslash_escapes && (byte == b'\'' || (byte == b'"' && !ansi_quotes))
                    } else {
                        byte == b'`'
                            || (byte == b'\''
                                && pos > 0
                                && matches!(bytes[pos - 1], b'e' | b'E')
                                && (pos < 2 || !is_identifier_byte(bytes[pos - 2])))
                    };
                    state = State::Quote {
                        end: if byte == b'[' { b']' } else { byte },
                        backslash_escape,
                    };
                    nesting.settle();
                    has_sql = true;
                }
                (b'$', _) if !is_mysql => {
                    if let Some(tag) = dollar_tag(content, pos) {
                        state = State::DollarQuote(tag);
                        pos += tag.len() - 1;
                    }
                    nesting.settle();
                    has_sql = true;
                }
                (b';', _) => {
                    if nesting.ends_at_semicolon() {
                        push_statement(&mut statements, &content[start..pos]);
                        start = pos + 1;
                        has_sql = false;
                        nesting = Nesting::default();
                    }
                }
                (b'\n', _) if !has_sql => {
                    let tail = content[pos + 1..].trim_start_matches([' ', '\t']);
                    if tail.starts_with('\n') {
                        push_statement(&mut statements, &content[start..pos]);
                        start = pos + 1;
                    }
                }
                (b'(', _) => {
                    nesting.settle();
                    nesting.parens += 1;
                    has_sql = true;
                }
                (b')', _) => {
                    nesting.settle();
                    nesting.parens = nesting.parens.saturating_sub(1);
                    has_sql = true;
                }
                _ if (byte.is_ascii_alphabetic() || byte == b'_')
                    && (pos == 0 || !is_identifier_byte(bytes[pos - 1])) =>
                {
                    let end = bytes[pos..]
                        .iter()
                        .position(|byte| !is_identifier_byte(*byte))
                        .map_or(bytes.len(), |len| pos + len);
                    if pos == 0 || bytes[pos - 1] != b'.' {
                        nesting.word(&content[pos..end]);
                    }
                    has_sql = true;
                    pos = end;
                    continue;
                }
                _ if !byte.is_ascii_whitespace() => {
                    nesting.settle();
                    has_sql = true;
                }
                _ => {}
            },
            State::Quote {
                end,
                backslash_escape,
            } => {
                if backslash_escape && byte == b'\\' && next.is_some() {
                    pos += 1;
                } else if byte == end {
                    if next == Some(end) {
                        pos += 1;
                    } else {
                        state = State::Sql;
                    }
                }
            }
            State::LineComment => {
                if byte == b'\n' {
                    state = State::Sql;
                    continue;
                }
            }
            State::BlockComment(depth) => match (byte, next) {
                (b'/', Some(b'*')) => {
                    state = State::BlockComment(depth + 1);
                    pos += 1;
                }
                (b'*', Some(b'/')) => {
                    state = if depth == 1 {
                        State::Sql
                    } else {
                        State::BlockComment(depth - 1)
                    };
                    pos += 1;
                }
                _ => {}
            },
            State::DollarQuote(tag) => {
                if bytes[pos..].starts_with(tag.as_bytes()) {
                    pos += tag.len() - 1;
                    state = State::Sql;
                }
            }
        }
        pos += 1;
    }
    push_statement(&mut statements, &content[start..]);
    statements
}

fn push_statement(statements: &mut Vec<String>, content: &str) {
    let trimmed = content.trim();
    if !trimmed.is_empty() {
        statements.push(trimmed.to_string());
    }
}

fn is_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || !byte.is_ascii()
}

fn dollar_tag(content: &str, pos: usize) -> Option<&str> {
    let bytes = content.as_bytes();
    if pos > 0 && is_identifier_byte(bytes[pos - 1]) {
        return None;
    }
    let end = pos + 1 + bytes[pos + 1..].iter().position(|byte| *byte == b'$')?;
    let tag = &bytes[pos + 1..end];
    if !tag.is_empty()
        && (!(tag[0].is_ascii_alphabetic() || tag[0] == b'_')
            || !tag
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_'))
    {
        return None;
    }
    Some(&content[pos..=end])
}

#[cfg(test)]
mod tests {
    use super::split_statements;

    #[test]
    fn blank_lines_are_allowed_inside_sql_and_statements_need_no_blank_separator() {
        assert_eq!(
            split_statements(
                "CREATE TABLE t (\n  id INTEGER,\n\n  label TEXT\n);INSERT INTO t VALUES (1, 'a');\nSELECT 1",
                None,
            ),
            vec![
                "CREATE TABLE t (\n  id INTEGER,\n\n  label TEXT\n)",
                "INSERT INTO t VALUES (1, 'a')",
                "SELECT 1"
            ]
        );
    }

    #[test]
    fn quoted_semicolons_and_escaped_delimiters_do_not_split_statements() {
        let sql = r#"SELECT 'a;''b', "a;""b", `a;``b`, [a;b], E'a\';b', 'c\';SELECT 'é;日';"#;
        assert_eq!(
            split_statements(sql, None),
            vec![
                r#"SELECT 'a;''b', "a;""b", `a;``b`, [a;b], E'a\';b', 'c\'"#,
                "SELECT 'é;日'",
            ]
        );
    }

    #[test]
    fn comments_and_dollar_quoted_bodies_keep_internal_semicolons() {
        let sql = "-- leading; comment\nDO $body$ BEGIN\n\n PERFORM ';'; END $body$;\n/* outer; /* inner; */ */ SELECT $$a;b$$;-- trailing; comment";
        assert_eq!(
            split_statements(sql, None),
            vec![
                "-- leading; comment\nDO $body$ BEGIN\n\n PERFORM ';'; END $body$",
                "/* outer; /* inner; */ */ SELECT $$a;b$$",
                "-- trailing; comment",
            ]
        );
    }

    #[test]
    fn mysql_respects_the_session_quoting_mode() {
        assert_eq!(
            split_statements(
                r#"SELECT 'It\'s; fine', "say \"hi\"; ok";SELECT 2;"#,
                Some("")
            ),
            [r#"SELECT 'It\'s; fine', "say \"hi\"; ok""#, "SELECT 2"]
        );
        assert_eq!(
            split_statements(r#"SELECT 'a\';SELECT 2;"#, Some("NO_BACKSLASH_ESCAPES")),
            [r#"SELECT 'a\'"#, "SELECT 2"]
        );
        assert_eq!(
            split_statements(r#"SELECT "identifier\";SELECT 2;"#, Some("ANSI_QUOTES")),
            [r#"SELECT "identifier\""#, "SELECT 2"]
        );
    }

    #[test]
    fn sqlite_trigger_bodies_stay_whole() {
        let trigger = "CREATE TEMP TRIGGER IF NOT EXISTS audit_note AFTER UPDATE ON \"Note\"\n\
            WHEN CASE WHEN NEW.body = '' THEN 0 ELSE 1 END\n\
            BEGIN\n  \
              INSERT INTO audit(body, kind) VALUES (NEW.body, CASE WHEN OLD.end IS NULL THEN 'new' ELSE 'old' END);\n  \
              UPDATE \"Note\" SET seen = 1 WHERE id = NEW.id;\n\
            END";
        let sql = format!(
            "CREATE TABLE audit (body TEXT, kind TEXT);\n\n{trigger};\n\nINSERT INTO audit VALUES ('x', 'y');"
        );
        assert_eq!(
            split_statements(&sql, None),
            [
                "CREATE TABLE audit (body TEXT, kind TEXT)",
                trigger,
                "INSERT INTO audit VALUES ('x', 'y')",
            ]
        );
    }

    #[test]
    fn mysql_stored_program_bodies_stay_whole() {
        let procedure = "CREATE DEFINER=`root`@`%` PROCEDURE fill(IN n INT)\n\
            outer_block: BEGIN\n  \
              DECLARE i INT DEFAULT 0;\n  \
              DECLARE EXIT HANDLER FOR SQLEXCEPTION BEGIN ROLLBACK; RESIGNAL; END;\n  \
              DROP TEMPORARY TABLE IF EXISTS scratch;\n  \
              IF n < 0 THEN LEAVE outer_block; ELSEIF n = 0 THEN SET n = IF(n = 0, 1, n); END IF;\n  \
              fill_loop: LOOP\n    \
                SET i = i + 1;\n    \
                IF i > n THEN LEAVE fill_loop; END IF;\n  \
              END LOOP fill_loop;\n  \
              WHILE i > 0 DO SET i = i - 1; END WHILE;\n  \
              REPEAT SET i = i + 1; UNTIL i >= n END REPEAT;\n  \
              CASE n WHEN 1 THEN SELECT 'one'; ELSE SELECT CASE WHEN n > 9 THEN 'many' ELSE 'few' END, REPEAT('-', n); END CASE;\n\
            END outer_block";
        let trigger = "CREATE TRIGGER note_audit AFTER INSERT ON `Note` FOR EACH ROW\n\
            BEGIN\n  \
              INSERT INTO audit(body) VALUES (NEW.body);\n  \
              INSERT INTO audit(body) VALUES ('second;');\n\
            END";
        let event = "CREATE EVENT purge ON SCHEDULE EVERY 1 DAY DO BEGIN DELETE FROM audit; END";
        let sql = format!("{procedure};\n{trigger};\n{event};\nCALL fill(3);");
        assert_eq!(
            split_statements(&sql, Some("")),
            [procedure, trigger, event, "CALL fill(3)"]
        );
    }

    #[test]
    fn postgresql_begin_atomic_bodies_and_rule_actions_stay_whole() {
        let function = "CREATE OR REPLACE FUNCTION note_count() RETURNS TABLE (n bigint) LANGUAGE SQL\n\
            BEGIN ATOMIC\n  \
              SELECT CASE WHEN count(*) > 0 THEN count(*) END FROM \"Note\";\n  \
              SELECT 1;\n\
            END";
        let rule = "CREATE RULE log_note AS ON INSERT TO \"Note\" DO ALSO (INSERT INTO audit VALUES (NEW.id); NOTIFY note)";
        let sql = format!("{function};\n{rule};\nDROP FUNCTION note_count();");
        assert_eq!(
            split_statements(&sql, None),
            [function, rule, "DROP FUNCTION note_count()"]
        );
    }

    #[test]
    fn transaction_control_and_columns_named_like_keywords_still_split() {
        assert_eq!(
            split_statements(
                "BEGIN;\nCREATE TABLE ranges (begin INTEGER, end INTEGER);\nCREATE INDEX r ON ranges (begin);\nEND TRANSACTION;\nSELECT CASE WHEN 1 THEN 2 END;\nSELECT 3",
                None,
            ),
            [
                "BEGIN",
                "CREATE TABLE ranges (begin INTEGER, end INTEGER)",
                "CREATE INDEX r ON ranges (begin)",
                "END TRANSACTION",
                "SELECT CASE WHEN 1 THEN 2 END",
                "SELECT 3",
            ]
        );
        assert_eq!(
            split_statements("BEGIN WORK;\nCREATE TABLE t (id INT);\nCOMMIT;", Some("")),
            ["BEGIN WORK", "CREATE TABLE t (id INT)", "COMMIT"]
        );
    }
}
