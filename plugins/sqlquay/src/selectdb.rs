//! Aliyun SelectDB FE: only text-protocol requests, never COM_STMT_PREPARE.
use crate::db::{
    self, Cell, Column, Database, Index, MAX_CELL, Object, Output, Query, Result, Stop,
};
use crate::server::{Server, TIMEOUT};
use mysql::prelude::Queryable;
use mysql::{Conn, Error, Row, Value};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub struct Db {
    conn: Conn,
    schema: String,
    cancelled: Arc<AtomicBool>,
}

fn failure(e: Error) -> String {
    match e {
        Error::MySqlError(e) => e.message,
        e => db::causes(&e),
    }
}

fn ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

fn qualified(o: &Object) -> String {
    format!("{}.{}", ident(&o.schema), ident(&o.name))
}

impl Db {
    pub fn connect(server: &Server) -> Result<Self> {
        Self::connect_timeout(server, TIMEOUT)
    }

    pub fn connect_timeout(server: &Server, timeout: std::time::Duration) -> Result<Self> {
        let (conn, opts) = crate::mysql::open(server, timeout, true)?;
        let schema = opts.get_db_name().unwrap_or_default().to_owned();
        Ok(Self {
            conn,
            schema,
            cancelled: Arc::default(),
        })
    }

    // Only the preview shares this bounded MySQL text transport. Interactive
    // MySQL/MariaDB sessions continue using their regular driver.
    pub(super) fn set_preview_deadline(&mut self) -> Result<()> {
        let maria = self
            .conn
            .query_first::<String, _>("SELECT VERSION()")
            .map_err(failure)?
            .is_some_and(|v| v.to_ascii_lowercase().contains("mariadb"));
        let setting = if maria {
            "SET SESSION max_statement_time=5"
        } else {
            "SET SESSION max_execution_time=5000"
        };
        self.conn.query_drop(setting).map_err(failure)?;
        self.conn
            .query_drop("START TRANSACTION READ ONLY")
            .map_err(failure)
    }

    pub(super) fn preview_read(&mut self, sql: &str) -> Result<Vec<Vec<Option<String>>>> {
        let read_error = |e| match e {
            Error::MySqlError(ref err) if matches!(err.code, 1969 | 3024) => "timeout".into(),
            _ => failure(e),
        };
        let result = self.conn.query_iter(sql).map_err(read_error)?;
        let result_columns: Vec<String> = result
            .columns()
            .as_ref()
            .iter()
            .map(|c| c.name_str().into_owned())
            .collect();
        let mut rows = Vec::new();
        for row in result {
            let row = row.map_err(read_error)?;
            let mut values: Vec<Option<String>> = row
                .unwrap()
                .into_iter()
                .map(|value| match value {
                    Value::NULL => None,
                    Value::Bytes(b) => Some(String::from_utf8_lossy(&b).into_owned()),
                    v => Some(v.as_sql(true)),
                })
                .collect();
            if sql.starts_with("SHOW FULL COLUMNS") {
                // Field order differs between SelectDB releases.
                let find = |label: &str| {
                    result_columns
                        .iter()
                        .position(|s| s.eq_ignore_ascii_case(label))
                        .and_then(|i| values.get(i))
                        .cloned()
                        .flatten()
                };
                values = vec![find("Field"), find("Type"), find("Comment")];
            }
            rows.push(values);
        }
        Ok(rows)
    }

    fn read(&mut self, sql: &str, limit: usize) -> Result<Output> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(crate::tr("selectdb.stopped").into());
        }
        let result = self.conn.query_iter(sql).map_err(failure)?;
        let columns = result
            .columns()
            .as_ref()
            .iter()
            .map(|c| c.name_str().into_owned())
            .collect();
        let mut rows = Vec::new();
        for row in result.take(limit) {
            if self.cancelled.load(Ordering::Relaxed) {
                return Err(crate::tr("selectdb.stopped").into());
            }
            rows.push(cells(row.map_err(failure)?));
        }
        Ok(Output { columns, rows })
    }
}

fn cells(row: Row) -> Vec<Cell> {
    row.unwrap()
        .into_iter()
        .map(|v| match v {
            Value::NULL => Cell::Null,
            Value::Bytes(b) => db::text(&b),
            other => Cell::Text(other.as_sql(true)),
        })
        .collect()
}

// Use only client-generated hexadecimal digits inside string literals.
fn source(q: &Query) -> String {
    let mut from = qualified(q.object);
    if !q.filter.is_empty() && !q.searched.is_empty() {
        use std::fmt::Write;
        let mut hex = String::new();
        for byte in q.filter.as_bytes() {
            write!(hex, "{byte:02X}").unwrap();
        }
        let terms: Vec<_> = q
            .searched
            .iter()
            .map(|c| {
                format!(
                    "INSTR(CAST({} AS STRING), UNHEX('{hex}')) > 0",
                    ident(&c.name)
                )
            })
            .collect();
        from.push_str(" WHERE ");
        from.push_str(&terms.join(" OR "));
    }
    from
}

fn preview(q: &Query, offset: u64, limit: u64) -> Result<String> {
    if q.columns.is_empty() {
        return Err(crate::tr("selectdb.noColumns").into());
    }
    let fields: Vec<_> = q
        .columns
        .iter()
        .map(|c| format!("LEFT(CAST({} AS STRING), {})", ident(&c.name), MAX_CELL + 1))
        .collect();
    let mut sql = format!("SELECT {} FROM {}", fields.join(", "), source(q));
    if let Some((c, desc)) = q.sort {
        sql.push_str(&format!(
            " ORDER BY {} {}",
            ident(&c.name),
            if desc { "DESC" } else { "ASC" }
        ));
    }
    Ok(format!("{sql} LIMIT {limit} OFFSET {offset}"))
}

// Parse one statement without changing quoted identifiers or literals. Only the
// original SQL is sent: AST re-serialization can change SelectDB dialect semantics.
fn read_only(input: &str) -> Option<(&str, bool)> {
    use sqlparser::{
        ast::Statement,
        dialect::MySqlDialect,
        parser::Parser,
        tokenizer::{Token, Tokenizer, Whitespace},
    };
    if input.contains('\0') {
        return None;
    }
    let dialect = MySqlDialect {};
    let tokens = Tokenizer::new(&dialect, input)
        .tokenize_with_location()
        .ok()?;
    let mut words = Vec::new();
    let mut end = None;
    for t in tokens {
        match &t.token {
            Token::Whitespace(Whitespace::MultiLineComment(c))
                if c.trim_start().starts_with(['!', '+'])
                    || c.to_ascii_lowercase().starts_with("m!")
                    || c.contains("/*") =>
            {
                return None;
            }
            Token::Whitespace(Whitespace::SingleLineComment { prefix, comment })
                if prefix == "--" && comment.starts_with(|c: char| !c.is_whitespace()) =>
            {
                return None;
            }
            Token::Whitespace(_) => continue,
            _ if end.is_some() => return None,
            Token::SemiColon => {
                end = Some(t.span.start);
                continue;
            }
            Token::AtSign | Token::Assignment => return None,
            Token::Word(w)
                if w.quote_style.is_none()
                    && (w.value.contains('@')
                        || matches!(
                            w.value.to_ascii_uppercase().as_str(),
                            "INTO"
                                | "OUTFILE"
                                | "DUMPFILE"
                                | "INSERT"
                                | "UPDATE"
                                | "DELETE"
                                | "MERGE"
                                | "DROP"
                                | "TRUNCATE"
                                | "ALTER"
                                | "LOAD"
                                | "EXPORT"
                                | "CALL"
                                | "GRANT"
                                | "REVOKE"
                                | "LOCK"
                                | "KILL"
                                | "SET"
                                | "SET_VAR"
                                | "SLEEP"
                                | "GET_LOCK"
                                | "RELEASE_LOCK"
                                | "LOAD_FILE"
                        )) =>
            {
                return None;
            }
            _ => {}
        }
        words.push(t.token);
    }
    for (i, t) in words.iter().enumerate() {
        if let Token::Word(w) = t
            && w.quote_style.is_none()
            && w.value.eq_ignore_ascii_case("REPLACE")
            && !matches!(words.get(i + 1), Some(Token::LParen))
        {
            return None;
        }
    }
    let Token::Word(head) = words.first()? else {
        return None;
    };
    if head.quote_style.is_some() {
        return None;
    }
    let prefix = head.value.to_ascii_uppercase();
    let query = match prefix.as_str() {
        "SELECT" | "WITH" | "EXPLAIN" => {
            let statements = Parser::new(&dialect)
                .with_recursion_limit(48)
                .with_tokens(words)
                .parse_statements()
                .ok()?;
            match statements.as_slice() {
                [Statement::Query(_)] if prefix != "EXPLAIN" => true,
                [
                    Statement::Explain {
                        statement,
                        analyze: false,
                        ..
                    },
                ] if matches!(statement.as_ref(), Statement::Query(_)) => false,
                _ => return None,
            }
        }
        // SelectDB supports SHOW/DESC variants outside the MySQL grammar.
        "SHOW" | "DESC" | "DESCRIBE" => false,
        _ => return None,
    };
    let sql = if let Some(loc) = end {
        let mut line = 1;
        let mut col = 1;
        let (idx, ch) = input.char_indices().find(|(_, c)| {
            if (line, col) == (loc.line, loc.column) {
                return true;
            }
            if *c == '\n' {
                line += 1;
                col = 1;
            } else {
                col += 1;
            }
            false
        })?;
        if ch != ';' {
            return None;
        }
        &input[..idx]
    } else {
        input
    };
    Some((sql.trim(), query))
}

#[cfg(unix)]
fn socket_stop(conn: &impl std::os::fd::AsRawFd, cancelled: Arc<AtomicBool>) -> Stop {
    use std::os::fd::BorrowedFd;
    // SAFETY: the caller owns a live TCP connection throughout this borrow.
    // Only an owned duplicate is kept; a delayed stop cannot hit a reused fd.
    let fd = unsafe { BorrowedFd::borrow_raw(conn.as_raw_fd()) };
    let socket = fd.try_clone_to_owned().ok().map(std::net::TcpStream::from);
    Arc::new(move || {
        cancelled.store(true, Ordering::Release);
        if let Some(s) = &socket {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    })
}

impl Database for Db {
    fn objects(&mut self, max: usize) -> Result<(Vec<Object>, usize)> {
        let mut rows: Vec<Row> = self.conn.query("SHOW FULL TABLES").map_err(failure)?;
        let total = rows.len();
        rows.truncate(max);
        let list = rows
            .iter()
            .map(|row| {
                Ok(Object {
                    visible: true,
                    schema: self.schema.clone(),
                    name: row.get(0).ok_or(crate::tr("selectdb.noTable"))?,
                    view: row.get::<String, _>(1).is_some_and(|s| s.contains("VIEW")),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok((list, total))
    }

    fn columns(&mut self, o: &Object) -> Result<Vec<Column>> {
        let rows: Vec<Row> = self
            .conn
            .query(format!("DESC {}", qualified(o)))
            .map_err(failure)?;
        rows.iter()
            .map(|r| {
                Ok(Column {
                    name: r.get(0).ok_or(crate::tr("selectdb.missingField"))?,
                    kind: r.get(1).ok_or(crate::tr("selectdb.missingType"))?,
                    not_null: r
                        .get::<String, _>(2)
                        .is_some_and(|s| s.eq_ignore_ascii_case("NO")),
                    // A Doris sort key is not necessarily a unique key.
                    key: 0,
                    default: r.get::<Option<String>, _>(4).flatten(),
                })
            })
            .collect()
    }

    fn indexes(&mut self, _: &Object, _: usize) -> Result<(Vec<Index>, usize)> {
        // Index definitions and the key model are in SHOW CREATE TABLE.
        Ok((vec![], 0))
    }

    fn sql(&mut self, o: &Object) -> Result<Vec<String>> {
        let kind = if o.view { "VIEW" } else { "TABLE" };
        let rows: Vec<Row> = self
            .conn
            .query(format!("SHOW CREATE {kind} {}", qualified(o)))
            .map_err(failure)?;
        Ok(rows.iter().filter_map(|r| r.get(1)).collect())
    }

    fn rows(&mut self, q: &Query, offset: u64, limit: u64) -> Result<Vec<Vec<Cell>>> {
        Ok(self.read(&preview(q, offset, limit)?, limit as usize)?.rows)
    }

    fn count(&mut self, _: &Query) -> Result<u64> {
        // Session supports next/previous without an automatic warehouse count.
        Err(crate::tr("selectdb.noCount").into())
    }

    fn run(&mut self, sql: &str, limit: usize) -> Result<Option<Output>> {
        let Some((sql, query)) = read_only(sql) else {
            return Ok(None);
        };
        if query {
            let bounded = format!(
                "SELECT /*+ SET_VAR(query_timeout=15) */ * FROM (\n{sql}\n) AS winc_read LIMIT {limit}"
            );
            self.read(&bounded, limit).map(Some)
        } else {
            self.read(sql, limit).map(Some)
        }
    }

    fn stop(&self) -> Stop {
        #[cfg(unix)]
        {
            socket_stop(&self.conn, self.cancelled.clone())
        }
        #[cfg(not(unix))]
        {
            let cancelled = self.cancelled.clone();
            Arc::new(move || cancelled.store(true, Ordering::Release))
        }
    }

    fn alive(&mut self) -> bool {
        !self.cancelled.load(Ordering::Acquire)
    }

    fn name(&self, o: &Object) -> String {
        qualified(o)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn stop_wakes_a_blocked_read_and_only_closes_its_own_socket() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};
        use std::time::Duration;
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut first = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let _peer = listener.accept().unwrap();
        first
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let flag = Arc::new(AtomicBool::new(false));
        let stop = socket_stop(&first, flag.clone());
        let blocked = std::thread::spawn(move || first.read(&mut [0]));
        stop();
        assert!(flag.load(Ordering::Acquire));
        assert_eq!(blocked.join().unwrap().unwrap(), 0);
        let mut second = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        stop();
        peer.write_all(b"x").unwrap();
        second.read_exact(&mut [0]).unwrap();
    }

    #[test]
    fn route_only_selectdb_fe() {
        let db = Server::parse("mysql://sample.selectdbfe.rds.aliyuncs.com:9030/demo").unwrap();
        assert!(db.selectdb());
        assert!(db.title().starts_with("SelectDB · "));
        for url in [
            "mysql://localhost:9030/demo",
            "mariadb://localhost:3306/demo",
            "postgres://sample.selectdbfe.rds.aliyuncs.com/demo",
            "mysql://sample.selectdbfe.rds.aliyuncs.com.example.org/demo",
            "mysql://localhost/sample.selectdbfe.rds.aliyuncs.com",
        ] {
            assert!(!Server::parse(url).unwrap().selectdb());
        }
    }

    #[test]
    fn ordinary_read_sql() {
        for sql in [
            "SELECT 'update' AS event_type",
            "SELECT REPLACE('x','x','y')",
            "SELECT 1 AS value -- note",
            "/* note */ SELECT 1; -- end",
            "select 'a;b' AS text",
            "WITH t AS (SELECT 1 AS id) SELECT id FROM t",
            "SELECT 1 /* note */",
        ] {
            assert!(read_only(sql).is_some(), "{sql}");
        }
    }

    #[test]
    fn read_only_statements() {
        for q in [
            "SELECT 1;",
            " WITH t AS (SELECT 1) SELECT * FROM t",
            "show tables",
            "DESC t",
            "explain select 1",
            "SHOW CREATE TABLE demo",
        ] {
            assert!(read_only(q).is_some(), "{q}");
        }
        for q in [
            "",
            " ;",
            "SET x=1",
            "SELECT 1; DELETE FROM t",
            "WITH t AS (SELECT 1) INSERT INTO u SELECT * FROM t",
            "SELECT 1 INTO OUTFILE 'x'",
            "SELECT /*! SET */ 1",
            "SELECT @n:=1",
            "KILL QUERY 1",
            "SHOW TABLES; DROP TABLE t",
            "SELECT 1 /*+ SET_VAR(query_timeout=99) */",
            "/*M!100000 DELETE FROM t */ SELECT 1",
            "EXPLAIN DELETE FROM t",
            "SELECT 1; /* note */ SELECT 2",
            "SELECT 1 FOR UPDATE",
            "WITH t AS (SELECT 1) DELETE FROM u",
            "SELECT 1\0;",
        ] {
            assert!(read_only(q).is_none(), "{q}");
        }
    }

    #[test]
    fn preview_escapes_names_and_filter() {
        let object = Object {
            visible: true,
            schema: "demo".into(),
            name: "a`b".into(),
            view: false,
        };
        let c = Column {
            name: "word".into(),
            kind: "string".into(),
            default: None,
            key: 0,
            not_null: false,
        };
        let q = Query {
            object: &object,
            columns: &[&c],
            searched: &[&c],
            filter: "中';--",
            sort: Some((&c, true)),
            keys: &[],
        };
        let sql = preview(&q, 100, 101).unwrap();
        assert!(sql.contains("`demo`.`a``b`"));
        assert!(sql.contains("UNHEX('E4B8AD273B2D2D')"));
        assert!(!sql.contains(q.filter));
        assert!(sql.ends_with("ORDER BY `word` DESC LIMIT 101 OFFSET 100"));
    }
}
