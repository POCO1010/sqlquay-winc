//! Map the editor cursor to a physical table name. No SQL text leaves this parser.
use serde_json::Value;

fn hint() -> &'static str {
    crate::tr("sql.hint")
}

pub fn offset(text: &str, pos: &Value) -> Option<usize> {
    let line = pos["line"].as_u64()?.checked_sub(1)? as usize;
    let col = pos["column"].as_u64()?.checked_sub(1)? as usize;
    let mut lines = text.split_inclusive('\n');
    let start: usize = lines.by_ref().take(line).map(str::len).sum();
    let row = lines
        .next()
        .or_else(|| {
            (col == 0 && line == text.bytes().filter(|b| *b == b'\n').count()).then_some("")
        })?
        .trim_end_matches(['\n', '\r']);
    Some(
        start
            + row
                .char_indices()
                .nth(col)
                .map(|(i, _)| i)
                .unwrap_or(row.len()),
    )
}

pub fn target(doc: &Value) -> Result<(Option<String>, String), String> {
    let name = doc["name"]
        .as_str()
        .or_else(|| doc["path"].as_str())
        .unwrap_or_default();
    if !name.to_ascii_lowercase().ends_with(".sql") && doc["language"] != "sql" {
        return Err(crate::tr("sql.open").into());
    }
    let text = doc["text"].as_str().ok_or(hint())?;
    let pick = &doc["selections"][0];
    let a = offset(text, &pick["start"]).ok_or(hint())?;
    let b = offset(text, &pick["end"]).ok_or(hint())?;
    locate(text, a.min(b), a.max(b)).ok_or_else(|| hint().into())
}

fn locate(text: &str, start: usize, end: usize) -> Option<(Option<String>, String)> {
    scan(text, Some((start, end)), |_, _, _, _| {}).map(|t| (t.schema, t.table))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    pub schema: Option<String>,
    pub table: String,
}

impl Table {
    pub fn normalized(self, postgres: bool) -> Self {
        if !postgres {
            return self;
        }
        Self {
            schema: self.schema.as_deref().map(pg_name),
            table: pg_name(&self.table),
        }
    }
}

// SQL text keeps double quotes until the active PostgreSQL connection is known.
fn pg_name(name: &str) -> String {
    name.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .map(str::to_owned)
        .unwrap_or_else(|| name.to_ascii_lowercase())
}

pub fn tables(text: &str) -> Vec<(usize, usize, Table)> {
    let mut items = Vec::new();
    scan(text, None, |start, end, schema, table| {
        if items.len() < 10000 {
            items.push((
                start,
                end,
                Table {
                    schema: schema.clone(),
                    table: table.to_owned(),
                },
            ));
        }
    });
    items
}

fn scan(
    text: &str,
    cursor: Option<(usize, usize)>,
    mut emit: impl FnMut(usize, usize, &Option<String>, &str),
) -> Option<Table> {
    let (start, end) = cursor.unwrap_or((text.len(), text.len()));
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut prev = String::new();
    let mut ctes = Vec::new();
    let selected = start != end;
    let mut with = false;
    while i < bytes.len() {
        let rest = &text[i..];
        if rest.starts_with("--") || rest.starts_with('#') {
            i += rest.find('\n').unwrap_or(rest.len());
            continue;
        }
        if rest.starts_with("/*") {
            i += rest.find("*/")? + 2;
            continue;
        }
        if bytes[i] == b'\'' {
            let q = bytes[i];
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                i += 1;
                if c == b'\\' {
                    i += 1;
                }
                if c == q {
                    break;
                }
            }
            prev.clear();
            continue;
        }
        let first = rest.chars().next()?;
        if first.is_whitespace() {
            i += first.len_utf8();
            continue;
        }
        let begin = i;
        let Some(word) = identifier(text, &mut i) else {
            if first == ';' {
                ctes.clear();
                with = false;
            }
            prev = first.to_string();
            i += first.len_utf8();
            continue;
        };
        let mut schema = None;
        let mut table = word;
        let after = text[i..].trim_start();
        if let Some(right) = after.strip_prefix('.') {
            let mut j = text.len() - right.trim_start().len();
            if let Some(part) = identifier(text, &mut j) {
                schema = Some(table);
                table = part;
                i = j;
            }
        }
        let keyword = table.to_ascii_uppercase();
        if keyword == "WITH" {
            with = true;
        }
        let tail = text[i..].trim_start();
        if with
            && matches!(prev.as_str(), "WITH" | "," | "RECURSIVE")
            && tail.get(..2).is_some_and(|s| s.eq_ignore_ascii_case("as"))
            && tail[2..].trim_start().starts_with('(')
        {
            ctes.push(keyword.clone());
        }
        let hit = if selected {
            let from = begin.min(start);
            let to = i.max(end);
            let chosen = text[start..end].trim();
            !chosen.is_empty()
                && text[from..to].trim() == &text[begin..i]
                && (chosen == &text[begin..i] || chosen.trim_matches('\x60') == table)
        } else {
            begin <= start && start <= i
        };
        let eligible = !table.is_empty()
            && schema.as_ref().is_none_or(|v| !v.is_empty())
            && prev != "."
            && !tail.starts_with('.')
            && !(tail.starts_with('(') && matches!(prev.as_str(), "FROM" | "JOIN"))
            && !(schema.is_none() && ctes.contains(&keyword));
        let relation = matches!(
            prev.as_str(),
            "FROM"
                | "JOIN"
                | "UPDATE"
                | "INTO"
                | "OVERWRITE"
                | "TABLE"
                | "VIEW"
                | "EXISTS"
                | "DESC"
                | "DESCRIBE"
        );
        if cursor.is_none() {
            if eligible
                && relation
                && (text[begin..i].starts_with('\x60')
                    || !matches!(
                        keyword.as_str(),
                        "TABLE"
                            | "IF"
                            | "NOT"
                            | "SELECT"
                            | "TEMPORARY"
                            | "LATERAL"
                            | "UNNEST"
                            | "TABLES"
                            | "PARTITION"
                    ))
            {
                emit(begin, i, &schema, &table);
            }
        } else if hit {
            return (eligible && (selected || relation)).then_some(Table { schema, table });
        } else if begin > end {
            break;
        }
        prev = keyword;
    }
    None
}

fn identifier(text: &str, i: &mut usize) -> Option<String> {
    let s = &text[*i..];
    if let Some(quote @ ('"' | '\x60')) = s.chars().next() {
        let mut end = 1;
        loop {
            let Some(offset) = s[end..].find(quote) else {
                // Never interpret the contents of an unfinished quote as SQL.
                *i = text.len();
                return Some(String::new());
            };
            end += offset + 1;
            if !s[end..].starts_with(quote) {
                break;
            }
            end += 1;
        }
        *i += end;
        let inner = &s[1..end - 1];
        if inner.is_empty() || inner.contains([quote, '\r', '\n']) {
            return Some(String::new());
        }
        return Some(if quote == '"' { &s[..end] } else { inner }.to_owned());
    }
    let n = s
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .unwrap_or(s.len());
    if n == 0 {
        return None;
    }
    *i += n;
    Some(s[..n].to_owned())
}

pub fn private_ddl(sql: &str) -> bool {
    let s = sql.to_lowercase().replace(['_', '-', ' '], "");
    [
        "password",
        "passwd",
        "pwd",
        "token",
        "secret",
        "accesskey",
        "privatekey",
        "apikey",
        "cookie",
        "credential",
        "webhook",
        "密码",
        "密钥",
        "external",
        "engine=mysql",
        "engine=jdbc",
        "://",
    ]
    .iter()
    .any(|key| s.contains(key))
}

pub fn sensitive(name: &str) -> bool {
    let s = name.to_lowercase().replace(['_', '-', ' '], "");
    [
        "password",
        "passwd",
        "pwd",
        "token",
        "secret",
        "accesskey",
        "privatekey",
        "apikey",
        "cookie",
        "credential",
        "webhook",
        "手机号",
        "电话",
        "密码",
        "密钥",
        "phone",
        "mobile",
        "idcard",
        "身份证",
        "email",
        "邮箱",
    ]
    .iter()
    .any(|key| s.contains(key))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn escaped_quotes_never_target_a_prefix() {
        for sql in [r#"FROM "orders""archive""#, "FROM `orders``archive`"] {
            assert!(tables(sql).is_empty());
            assert_eq!(locate(sql, 8, 8), None);
        }
    }
    #[test]
    fn physical_table_only() {
        for sql in [
            "select * from db.t",
            "join /* hint */ db.t",
            "INSERT OVERWRITE TABLE db.t",
            "CREATE TABLE IF NOT EXISTS db.t (a int)",
            "desc db.t",
        ] {
            let at = sql.find("db.t").unwrap() + 3;
            assert_eq!(locate(sql, at, at), Some((Some("db".into()), "t".into())));
            assert_eq!(
                locate(sql, at, at + 1),
                Some((Some("db".into()), "t".into()))
            );
        }
        for sql in [
            "select 'from tbl'",
            "select 1 -- join tbl",
            "/* from tbl */",
            "select tbl.id from x tbl",
            "with tbl as (select 1) select * from tbl",
            "select * from catalog.db.tbl",
        ] {
            let at = sql.rfind("tbl").unwrap();
            assert_eq!(locate(sql, at, at), None, "{sql}");
        }
    }

    #[test]
    fn multiple_refs_skip_comments_and_ctes() {
        let sql = "WITH x AS (SELECT * FROM db.left_table) SELECT 'join ignored' FROM x JOIN right_table r ON 1=1 -- join other";
        let refs = tables(sql);
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].2.schema.as_deref(), Some("db"));
        assert_eq!(refs[0].2.table, "left_table");
        assert_eq!(refs[1].2.table, "right_table");
        assert!(tables("SELECT * FROM catalog.db.name").is_empty());
    }

    #[test]
    fn quoted_unicode() {
        let doc = serde_json::json!({"name":"demo.sql","text":"-- 说明\r\nFROM \u{60}db\u{60}.\u{60}表名\u{60} t",
            "selections":[{"start":{"line":2,"column":13},"end":{"line":2,"column":13}}]});
        assert_eq!(target(&doc).unwrap(), (Some("db".into()), "表名".into()));
    }
}
