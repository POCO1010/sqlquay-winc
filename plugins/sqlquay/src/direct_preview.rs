//! Only invoked for a Winc hover or explicit decoration click. No editor SQL is executed.
use crate::{
    binding, postgres, profile, secret_storage, selectdb,
    server::{Kind, Server},
    sql_table::{self, Table},
};
use serde_json::{Value, json};
use std::{fs::File, path::PathBuf, time::Duration};
type Result<T> = std::result::Result<T, String>;

pub struct Target {
    pub server: Server,
    pub schema: String,
    pub name: String,
    pub key: String,
    uri: Option<String>,
}

fn valid(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}
impl Target {
    pub fn new(table: &Table, uri: Option<&str>) -> Result<Self> {
        Self::resolve(binding::selected(uri)?, table, uri, false)
    }
    pub fn from_catalog(table: &Table) -> Result<Self> {
        Self::resolve(binding::selected(None)?, table, None, true)
    }
    fn resolve(server: Server, table: &Table, uri: Option<&str>, catalog: bool) -> Result<Self> {
        let (kind, _, _, _, database) = server.parts();
        let pg = kind == Kind::Postgres;
        let table = table.clone().normalized(pg && !catalog);
        let name = table.table;
        let schema = if pg {
            table.schema.clone().unwrap_or_default()
        } else {
            if table.schema.as_ref().is_some_and(|s| s != &database) {
                return Err(
                    crate::TEXT.format("preview.wrongDb", &[("schema", &database.to_string())])
                );
            }
            database
        };
        if !valid(&name)
            || (!(pg && table.schema.is_none()) && !valid(&schema))
            || (pg && (name.len() > 63 || schema.len() > 63))
        {
            return Err(crate::tr("schema.invalid").into());
        }
        let account = secret_storage::account(&server).ok_or(crate::tr("schema.account"))?;
        Ok(Self {
            key: format!("{account}/{schema}/{name}"),
            server,
            schema,
            name,
            uri: uri.map(str::to_owned),
        })
    }
    pub fn check(&self) -> Result<()> {
        if !profile::same(&binding::selected(self.uri.as_deref())?, &self.server) {
            return Err(crate::tr("schema.switched").into());
        }
        Ok(())
    }
}

pub(crate) fn sensitive(name: &str) -> bool {
    let normalized = name.to_ascii_lowercase().replace('_', "");
    sql_table::sensitive(name)
        || [
            "auth",
            "sessionid",
            "openid",
            "unionid",
            "identitycard",
            "address",
            "realname",
            "telnumber",
            "bankcard",
            "secret",
            "credential",
            "pass",
            "salt",
            "signature",
            "privatekey",
            "accesskey",
            "apikey",
        ]
        .iter()
        .any(|s| normalized.contains(s))
}

fn check_plan(lines: &[String]) -> Result<()> {
    let invalid = crate::tr("preview.unknown");
    let mut seen_scan = false;
    let mut inside_scan = false;
    let mut estimate = None;
    for raw in lines.iter().flat_map(|r| r.lines()) {
        let lower = raw.to_ascii_lowercase();
        let line = lower.trim_start_matches(|c: char| c.is_whitespace() || "|+-├└─│".contains(c));
        let node = line
            .split_once(':')
            .and_then(|(id, rest)| id.trim().parse::<u32>().ok().map(|_| rest.trim_start()));
        let heading = node.unwrap_or(line);
        let kind = heading.split([' ', '(', ':', '[']).next().unwrap_or("");
        if kind.ends_with("scannode") {
            if seen_scan || !matches!(kind, "olapscannode" | "volapscannode") {
                return Err(crate::tr("preview.internal").into());
            }
            seen_scan = true;
            inside_scan = true;
            continue;
        }
        if line.contains("joinnode") || line.contains("join node") || line.contains("unionnode") {
            return Err(crate::tr("preview.single").into());
        }
        if node.is_some()
            || kind.ends_with("node")
            || line.starts_with("plan fragment")
            || line.starts_with("fragment ")
            || line.starts_with("result sink")
            || line.starts_with("stream data sink")
            || line.starts_with("data partition:")
        {
            inside_scan = false;
        }
        if !inside_scan {
            continue;
        }
        for key in [
            "cardinality",
            "estimatedrows",
            "estimated_rows",
            "estimated rows",
        ] {
            let Some(rest) = line.strip_prefix(key) else {
                continue;
            };
            let Some(tail) = rest.trim_start().strip_prefix(['=', ':']) else {
                continue;
            };
            let value = tail
                .split_whitespace()
                .next()
                .ok_or(invalid)?
                .trim_end_matches(',');
            let mut parts = value.split(',');
            let first = parts.next().unwrap_or_default();
            if first.is_empty()
                || !first.bytes().all(|c| c.is_ascii_digit())
                || parts.any(|g| g.len() != 3 || !g.bytes().all(|c| c.is_ascii_digit()))
            {
                return Err(invalid.into());
            }
            let n = value.replace(',', "").parse::<u64>().map_err(|_| invalid)?;
            if n > 10_000_000 {
                return Err(crate::TEXT.format("preview.exceeds", &[("n", &n.to_string())]));
            }
            if estimate.replace(n).is_some_and(|prev| prev != n) {
                return Err(invalid.into());
            }
        }
    }
    estimate.map(|_| ()).ok_or_else(|| invalid.into())
}

type Rows = Vec<Vec<Option<String>>>;

#[derive(Clone, Copy, PartialEq)]
enum Engine {
    SelectDb,
    Mysql,
    Postgres,
}

fn selectdb_fields(object: &str, query: &mut impl FnMut(&str) -> Result<Rows>) -> Result<Rows> {
    let meta = query(&format!("SHOW CREATE TABLE {object}"))?;
    let ddl = meta
        .first()
        .and_then(|r| r.get(1))
        .and_then(Option::as_deref)
        .unwrap_or("");
    let upper = ddl.trim_start().to_ascii_uppercase();
    if !upper.starts_with("CREATE TABLE ")
        || !upper.lines().any(|line| {
            let text = line
                .trim()
                .trim_start_matches(')')
                .trim_start()
                .replace(' ', "");
            text == "ENGINE=OLAP"
        })
    {
        return Err(crate::tr("preview.olap").into());
    }
    query(&format!("SHOW FULL COLUMNS FROM {object}"))
}

fn check_source_plan(engine: Engine, schema: &str, table: &str, plan: Rows) -> Result<()> {
    let unknown = crate::tr("preview.unknown");
    let [row] = plan.as_slice() else {
        return Err(unknown.into());
    };
    let [Some(raw)] = row.as_slice() else {
        return Err(unknown.into());
    };
    let doc: Value = serde_json::from_str(raw).map_err(|_| unknown)?;
    let n = if engine == Engine::Postgres {
        let [root] = doc.as_array().ok_or(unknown)?.as_slice() else {
            return Err(unknown.into());
        };
        let scan = &root["Plan"];
        if !matches!(
            scan["Node Type"].as_str(),
            Some("Seq Scan" | "Index Scan" | "Index Only Scan")
        ) || scan["Schema"] != schema
            || scan["Relation Name"] != table
            || scan["Parallel Aware"] != false
            || scan.get("Plans").is_some()
            || scan.get("Filter").is_some()
            || scan.get("Index Cond").is_some()
        {
            return Err(unknown.into());
        }
        scan["Plan Rows"].as_u64()
    } else {
        let block = &doc["query_block"];
        let scan = if let Some(nested) = block.get("nested_loop") {
            let [node] = nested.as_array().ok_or(unknown)?.as_slice() else {
                return Err(unknown.into());
            };
            if block.get("table").is_some() {
                return Err(unknown.into());
            }
            &node["table"]
        } else {
            &block["table"]
        };
        if scan["table_name"] != table
            || !matches!(scan["access_type"].as_str(), Some("ALL" | "index"))
            || scan.get("attached_condition").is_some()
            || scan.get("materialized").is_some()
            || block.get("subqueries").is_some()
            || block.get("select_list_subqueries").is_some()
        {
            return Err(unknown.into());
        }
        scan.get("rows_examined_per_scan")
            .or_else(|| scan.get("rows"))
            .and_then(Value::as_u64)
    }
    .filter(|&n| n > 0)
    .ok_or(unknown)?;
    if n > 100_000 {
        return Err(crate::TEXT.format("preview.sourceLimit", &[("n", &n.to_string())]));
    }
    Ok(())
}

fn preview(
    engine: Engine,
    schema: &str,
    table: &str,
    rows: bool,
    mut query: impl FnMut(&str) -> Result<Rows>,
) -> Result<Value> {
    let pg = engine == Engine::Postgres;
    if !valid(table) || !(valid(schema) || pg && schema.is_empty()) {
        return Err(crate::tr("schema.invalid").into());
    }
    let quote = if pg { '"' } else { '`' };
    let physical = crate::tr("preview.physical");
    let mut schema = schema.to_owned();
    if pg && schema.is_empty() {
        let resolved = query(&format!(
            "SELECT n.nspname FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace WHERE c.relname='{table}' AND pg_catalog.pg_table_is_visible(c.oid)"
        ))?;
        let [r] = resolved.as_slice() else {
            return Err(physical.into());
        };
        schema = r
            .first()
            .and_then(Option::as_ref)
            .filter(|s| valid(s))
            .ok_or(physical)?
            .clone();
    }
    let object = format!("{quote}{schema}{quote}.{quote}{table}{quote}");
    let fields = match engine {
        Engine::SelectDb => selectdb_fields(&object, &mut query)?,
        Engine::Mysql => {
            if ["mysql", "sys", "information_schema", "performance_schema"]
                .contains(&schema.to_ascii_lowercase().as_str())
            {
                return Err(physical.into());
            }
            let base = query(&format!(
                "SELECT TABLE_NAME FROM information_schema.tables WHERE TABLE_SCHEMA='{schema}' AND TABLE_NAME='{table}' AND TABLE_TYPE='BASE TABLE' AND ENGINE='InnoDB'"
            ))?;
            if base.len() != 1 || base[0].first().and_then(Option::as_deref) != Some(table) {
                return Err(physical.into());
            }
            query(&format!(
                "SELECT COLUMN_NAME, COLUMN_TYPE, COLUMN_COMMENT FROM information_schema.columns WHERE TABLE_SCHEMA='{schema}' AND TABLE_NAME='{table}' ORDER BY ORDINAL_POSITION"
            ))?
        }
        Engine::Postgres => {
            if schema.starts_with("pg_") || schema == "information_schema" {
                return Err(physical.into());
            }
            let stats = if rows {
                "AND NOT c.relhassubclass AND c.reltuples >= 0 AND NOT c.relrowsecurity"
            } else {
                ""
            };
            let fields = query(&format!(
                "SELECT a.attname, pg_catalog.format_type(a.atttypid,a.atttypmod), pg_catalog.col_description(c.oid,a.attnum) \
            FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace \
            JOIN pg_catalog.pg_attribute a ON a.attrelid=c.oid \
            WHERE n.nspname='{schema}' AND c.relname='{table}' AND c.relkind='r' {stats} \
            AND a.attnum>0 AND NOT a.attisdropped AND pg_catalog.has_column_privilege(c.oid,a.attnum,'SELECT') ORDER BY a.attnum"
            ))?;
            if fields.is_empty() {
                return Err(physical.into());
            }
            fields
        }
    };
    let mut metadata = Vec::new();
    let mut names = Vec::new();
    for field in &fields {
        let Some(name) = field.first().and_then(Option::as_deref) else {
            continue;
        };
        let kind = field.get(1).and_then(Option::as_deref).unwrap_or("");
        let comment = field.last().and_then(Option::as_deref).unwrap_or("");
        let comment = if sensitive(name) || sql_table::private_ddl(comment) {
            ""
        } else {
            comment
        };
        if metadata.len() < 50 {
            metadata.push(json!([
                name,
                kind,
                comment.chars().take(110).collect::<String>()
            ]));
        }
        if valid(name) && !sensitive(name) && names.len() < 8 {
            names.push(name.to_owned());
        }
    }
    if metadata.is_empty() {
        return Err(crate::tr("preview.metadata").into());
    }
    if !rows {
        return Ok(json!({"schema":schema,"fields":metadata,"total":fields.len()}));
    }
    if names.is_empty() {
        return Err(crate::tr("preview.columns").into());
    }
    let projection = names
        .iter()
        .map(|s| format!("{quote}{s}{quote}"))
        .collect::<Vec<_>>()
        .join(", ");
    let (explain, select) = match engine {
        Engine::SelectDb => ("EXPLAIN", "SELECT /*+ SET_VAR(query_timeout=5) */"),
        Engine::Mysql => ("EXPLAIN FORMAT=JSON", "SELECT"),
        Engine::Postgres => ("EXPLAIN (VERBOSE, FORMAT JSON)", "SELECT"),
    };
    let full = format!("{select} {projection} FROM {object}");
    let plan = query(&format!("{explain} {full}"))?;
    if engine == Engine::SelectDb {
        check_plan(&plan.into_iter().flatten().flatten().collect::<Vec<_>>())?;
    } else {
        check_source_plan(engine, &schema, table, plan)?;
    }
    let samples = query(&format!("{full} LIMIT 100"))?;
    if samples.len() > 100 || samples.iter().any(|r| r.len() != names.len()) {
        return Err(crate::tr("preview.mismatch").into());
    }
    Ok(json!({"columns":names,"rows":samples}))
}

fn gate() -> Result<PathBuf> {
    profile::path()
        .map(|p| p.with_file_name("preview.stopped"))
        .map_err(|_| crate::tr("preview.path").to_owned())
}

fn timeout(err: &str) -> bool {
    let e = err.to_ascii_lowercase();
    [
        "timeout",
        "timed out",
        "超时",
        "would block",
        "temporarily unavailable",
        "connection reset",
        "broken pipe",
        "unexpected eof",
        "disconnected",
    ]
    .iter()
    .any(|w| e.contains(w))
}

// A manual connection may release the pause, never replay the failed request.
pub fn resume() -> Result<()> {
    let stop = gate()?;
    if !stop
        .try_exists()
        .map_err(|_| crate::tr("preview.resumeFailed"))?
    {
        return Ok(());
    }
    let _lock = lock()?;
    resume_at(&stop)
}

fn resume_at(stop: &std::path::Path) -> Result<()> {
    match std::fs::remove_file(stop) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(crate::tr("preview.resumeFailed").into()),
    }
}

const CUSTOM_LOCK: Option<&str> = option_env!("SQLQUAY_PREVIEW_LOCK_NAME");

#[cfg(target_os = "linux")]
fn lock() -> Result<std::os::fd::OwnedFd> {
    // Explicit lock files coordinate with external tools. Otherwise reserve a
    // kernel name across users, without leaving a first-owner file in /tmp.
    if let Some(name) = CUSTOM_LOCK {
        return file_lock(name).map(Into::into);
    }
    abstract_lock(b"poco1010.sqlquay.preview")
}

#[cfg(target_os = "linux")]
fn abstract_lock(name: &[u8]) -> Result<std::os::fd::OwnedFd> {
    use std::os::{
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixDatagram},
    };
    let addr = SocketAddr::from_abstract_name(name).map_err(|_| crate::tr("preview.badLock"))?;
    UnixDatagram::bind_addr(&addr).map(Into::into).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AddrInUse {
            crate::tr("preview.busy")
        } else {
            crate::tr("preview.lock")
        }
        .to_owned()
    })
}

#[cfg(not(target_os = "linux"))]
fn lock() -> Result<File> {
    file_lock(CUSTOM_LOCK.unwrap_or("sqlquay-preview.lock"))
}

fn file_lock(name: &str) -> Result<File> {
    let root = if cfg!(windows) {
        std::env::temp_dir()
    } else {
        PathBuf::from("/tmp")
    };
    let path = root.join(name);
    let mut opts = File::options();
    opts.read(true).append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    if path.symlink_metadata().is_ok_and(|m| !m.is_file()) {
        return Err(crate::tr("preview.badLock").into());
    }
    let file = opts.open(path).map_err(|_| crate::tr("preview.lock"))?;
    file.try_lock().map_err(|_| crate::tr("preview.busy"))?;
    Ok(file)
}

pub fn fetch(target: &Target, rows: bool, job: Option<(&crate::link::Link, u64)>) -> Result<Value> {
    use crate::db::Database;
    let _lock = lock()?;
    let stop = gate()?;
    if stop.try_exists().unwrap_or(true)
        || option_env!("SQLQUAY_PREVIOUS_STOP")
            .is_some_and(|old| stop.with_file_name(old).try_exists().unwrap_or(true))
    {
        return Err(crate::tr("preview.blocked").into());
    }
    target.check()?;
    let server = profile::connect(target.server.clone())?;
    if !server.has_password() {
        return Err(crate::tr("preview.password").into());
    }
    let sanitized = |s: String| {
        if timeout(&s) {
            "timeout"
        } else {
            crate::tr("preview.access")
        }
        .to_owned()
    };
    let check = || {
        if job.is_some_and(|(link, number)| link.cancelled(number)) {
            return Err(crate::tr("selectdb.interrupted").to_owned());
        }
        target.check()
    };
    let result = guarded(&stop, || {
        if server.parts().0 == Kind::Postgres {
            let mut db = postgres::Db::preview_connect(&server).map_err(sanitized)?;
            if let Some((link, _)) = job {
                *crate::link::lock(&link.stop) = Some(db.stop());
            }
            preview(
                Engine::Postgres,
                &target.schema,
                &target.name,
                rows,
                |sql| {
                    check()?;
                    db.preview_read(sql).map_err(sanitized)
                },
            )
        } else {
            let mut db = selectdb::Db::connect_timeout(&server, Duration::from_secs(10))
                .map_err(sanitized)?;
            if let Some((link, _)) = job {
                *crate::link::lock(&link.stop) = Some(db.stop());
            }
            let engine = if server.selectdb() {
                Engine::SelectDb
            } else {
                db.set_preview_deadline().map_err(sanitized)?;
                Engine::Mysql
            };
            preview(engine, &target.schema, &target.name, rows, |sql| {
                check()?;
                db.preview_read(sql).map_err(sanitized)
            })
        }
    });
    target.check()?;
    result
}

fn guarded(stop: &std::path::Path, run: impl FnOnce() -> Result<Value>) -> Result<Value> {
    // Arm before opening the database. A timeout or crash leaves a durable
    // pause; an unwritable profile must not let another hover retry.
    File::create_new(stop).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            crate::tr("preview.blocked")
        } else {
            crate::tr("preview.guard")
        }
    })?;
    let result = run();
    if let Err(msg) = &result
        && timeout(msg)
    {
        return Err(crate::tr("preview.timeout").into());
    }
    std::fs::remove_file(stop).map_err(|_| crate::tr("preview.guard"))?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(items: &[&str]) -> Vec<Option<String>> {
        items.iter().map(|x| Some(x.to_string())).collect()
    }

    #[test]
    fn gate_must_be_writable_before_any_request() {
        let dir = std::env::temp_dir().join(format!("sqlquay-guard-{}", std::process::id()));
        let stop = dir.join("preview.stopped");
        assert!(guarded(&stop, || Ok(Value::Null)).is_err());
        std::fs::create_dir(&dir).unwrap();
        assert!(guarded(&stop, || Err("timeout".into())).is_err());
        assert!(stop.exists());
        assert!(guarded(&stop, || panic!()).is_err());
        resume_at(&stop).unwrap();
        assert!(guarded(&stop, || Ok(Value::Null)).is_ok());
        assert!(!stop.exists());
        std::fs::remove_dir(dir).unwrap();
    }
    #[test]
    fn postgres_target_uses_schema_not_database() {
        let pg = Server::parse("postgres://reader@localhost/app").unwrap();
        let table = sql_table::tables(r#"SELECT * FROM Sales."Orders""#)
            .remove(0)
            .2;
        let target = Target::resolve(pg.clone(), &table, None, false).unwrap();
        assert_eq!((&*target.schema, &*target.name), ("sales", "Orders"));
        let second = Target::resolve(
            pg,
            &Table {
                schema: Some("other".into()),
                table: table.table.clone(),
            },
            None,
            false,
        )
        .unwrap();
        assert_ne!(target.key, second.key);
        let mysql = Server::parse("mysql://reader@localhost/app").unwrap();
        assert!(Target::resolve(mysql, &table, None, false).is_err());
    }

    #[test]
    fn source_preview_only_samples_after_an_approved_full_plan() {
        for engine in [Engine::Mysql, Engine::Postgres] {
            let pg = engine == Engine::Postgres;
            for (sample, estimate) in [(false, 0), (true, 100_000), (true, 100_001), (true, 0)] {
                let mut log = vec![];
                let out = preview(
                    engine,
                    if pg { "" } else { "app" },
                    "orders",
                    sample,
                    |sql| {
                        log.push(sql.to_string());
                        if sql.starts_with("SELECT n.nspname") {
                            return Ok(vec![row(&["sales"])]);
                        }
                        if sql.starts_with("SELECT TABLE_NAME") {
                            return Ok(vec![row(&["orders"])]);
                        }
                        if sql.starts_with("SELECT COLUMN_NAME")
                            || sql.starts_with("SELECT a.attname")
                        {
                            return Ok(vec![
                                row(&["id", "int", "number"]),
                                row(&["password", "text", "hidden"]),
                            ]);
                        }
                        if sql.starts_with("EXPLAIN") {
                            assert!(!sql.contains("LIMIT"));
                            let plan = if pg {
                                json!([{"Plan":{"Node Type":"Seq Scan","Parallel Aware":false,"Relation Name":"orders","Schema":"sales","Plan Rows":estimate}}])
                            } else {
                                json!({"query_block":{"table":{"table_name":"orders","access_type":"ALL","rows_examined_per_scan":estimate}}})
                            };
                            return Ok(vec![row(&[&plan.to_string()])]);
                        }
                        Ok(vec![row(&["42"])])
                    },
                );
                if !sample {
                    assert_eq!(out.unwrap()["fields"][1][2], "");
                    assert_eq!(log.len(), 2);
                } else if estimate == 100_000 {
                    assert_eq!(out.unwrap()["columns"], json!(["id"]));
                    assert_eq!(log.len(), 4);
                    let expected = if pg {
                        r#"SELECT "id" FROM "sales"."orders""#
                    } else {
                        "SELECT `id` FROM `app`.`orders`"
                    };
                    assert!(log[2].ends_with(expected), "{}", log[2]);
                    assert_eq!(log[3], format!("{expected} LIMIT 100"));
                } else {
                    assert!(out.is_err());
                    assert_eq!(log.len(), 3);
                }
            }
        }
    }
    #[test]
    fn reject_unverified_or_parallel_postgres_scans() {
        let scan = json!({"Node Type":"Seq Scan","Parallel Aware":false,"Relation Name":"orders","Schema":"sales","Plan Rows":10});
        for (key, bad) in [
            ("Parallel Aware", json!(true)),
            ("Schema", json!("other")),
            ("Plan Rows", Value::Null),
            ("Plans", json!([scan])),
            ("Node Type", json!("Foreign Scan")),
            ("Filter", json!("test")),
        ] {
            let mut plan = scan.clone();
            plan[key] = bad;
            let response = json!([{"Plan":plan}]).to_string();
            assert!(
                check_source_plan(Engine::Postgres, "sales", "orders", vec![row(&[&response])])
                    .is_err()
            );
        }
    }

    #[test]
    fn mariadb_and_invalid_plans() {
        let scan = json!({"table":{"table_name":"t","access_type":"ALL","rows":12}});
        let validate =
            |v: Value| check_source_plan(Engine::Mysql, "app", "t", vec![row(&[&v.to_string()])]);
        assert!(validate(json!({"query_block":{"nested_loop":[scan]}})).is_ok());
        for bad in [
            json!({"query_block":{"nested_loop":[scan,scan]}}),
            json!({"query_block":{"table":{"table_name":"t","access_type":"ALL"}}}),
            json!({"query_block":{"table":{"table_name":"t","access_type":"ALL","rows":100001}}}),
            json!({}),
        ] {
            assert!(validate(bad).is_err());
        }
        for invalid in ["bad.name", "a;drop", "", "x'"] {
            assert!(preview(Engine::Postgres, "public", invalid, true, |_| panic!()).is_err());
        }
    }
    #[test]
    fn reconnect_clears_pause_without_retrying() {
        let dir = std::env::temp_dir().join(format!("sqlquay-test-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let stop = dir.join("preview.stopped");
        File::create_new(&stop).unwrap();
        resume_at(&stop).unwrap();
        assert!(!stop.exists());
        resume_at(&stop).unwrap();
        std::fs::create_dir(&stop).unwrap();
        assert!(resume_at(&stop).is_err());
        std::fs::remove_dir(&stop).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_default_avoids_first_user_owned_lock() {
        use std::os::linux::net::SocketAddrExt;
        let guard = lock().unwrap();
        let socket = std::os::unix::net::UnixDatagram::from(guard);
        assert_eq!(
            socket.local_addr().unwrap().as_abstract_name(),
            Some(b"poco1010.sqlquay.preview".as_slice())
        );
        assert_eq!(lock().unwrap_err(), crate::tr("preview.busy"));
        drop(socket);
        assert!(lock().is_ok());
    }

    #[test]
    fn unrelated_cardinality_is_not_a_scan_estimate() {
        for boundary in [
            "PLAN FRAGMENT 1",
            "1:VAGGREGATE",
            "|----2:VEXCHANGE",
            "1:RESULT SINK",
        ] {
            let plan = [
                "0:VOlapScanNode".into(),
                boundary.into(),
                "cardinality=1".into(),
            ];
            assert!(check_plan(&plan).is_err(), "{boundary}");
        }
    }

    #[test]
    fn single_scan_required() {
        for bad in [
            "",
            "cardinality=1",
            "VOlapScanNode\n cardinality=-1",
            "VOlapScanNode\n cardinality=10000001",
            "VOlapScanNode\n cardinality=1\n0:VOlapScanNode",
            "VJdbcScanNode\n cardinality=2",
            "VOlapScanNode\n cardinality=1.2e8",
        ] {
            assert!(check_plan(&bad.lines().map(str::to_owned).collect::<Vec<_>>()).is_err());
        }
        assert!(
            check_plan(&[
                "0:VOlapScanNode".into(),
                "cardinality=10000000, avgRowSize=12".into()
            ])
            .is_ok()
        );
    }

    #[test]
    fn direct_read_policy() {
        let mut log = Vec::new();
        let run = |rows, estimate: &str, log: &mut Vec<String>| {
            preview(Engine::SelectDb, "demo", "orders", rows, |sql| {
                log.push(sql.into());
                let r = |v: &[&str]| v.iter().map(|s| Some(s.to_string())).collect::<Vec<_>>();
                if sql.starts_with("SHOW CREATE TABLE") {
                    Ok(vec![r(&[
                        "orders",
                        "CREATE TABLE orders (\n id int\n) ENGINE=OLAP\n",
                    ])])
                } else if sql.starts_with("SHOW FULL COLUMNS") {
                    Ok(vec![
                        r(&["id", "bigint", "编号"]),
                        r(&["mobile", "string", ""]),
                        r(&["access_token", "string", ""]),
                        r(&["password", "string", ""]),
                    ])
                } else if sql.starts_with("EXPLAIN") {
                    Ok(vec![r(&["0:VOlapScanNode"]), r(&[estimate])])
                } else {
                    Ok(vec![r(&["1"])])
                }
            })
        };
        let hover = run(false, "", &mut log).unwrap();
        assert_eq!(hover["fields"][0][2], "编号");
        assert_eq!(log.len(), 2);
        assert!(log.iter().all(|s| s.starts_with("SHOW ")));
        for plan in ["unknown", "cardinality=10000001"] {
            log.clear();
            assert!(run(true, plan, &mut log).is_err());
            assert_eq!(log.len(), 3);
            assert!(!log[2].contains("LIMIT"));
        }
        log.clear();
        let data = run(true, "cardinality=3, avgRowSize=12", &mut log).unwrap();
        assert_eq!(data["columns"], json!(["id"]));
        assert_eq!(
            log[3],
            format!("{} LIMIT 100", log[2].strip_prefix("EXPLAIN ").unwrap())
        );
        assert!(log[3].contains("query_timeout=5"));
        assert!(preview(Engine::SelectDb, "demo", "a; drop", true, |_| panic!()).is_err());
        assert!(timeout("IO Error: Operation timed out"));
    }
}
