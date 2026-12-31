//! Local database bookmarks. Never persist a URL, password or arbitrary parameters.
use crate::secret_storage;
use crate::server::{Kind, Server, Tls};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Write},
    path::PathBuf,
};

pub(crate) fn path() -> io::Result<PathBuf> {
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|home| home.join("Library/Application Support"));
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(target_os = "linux")]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
    let dir = base
        .filter(|p| p.is_absolute())
        .ok_or(io::ErrorKind::NotFound)?;
    Ok(dir.join("winc/poco1010.sqlquay/connections.json"))
}

#[derive(Default)]
pub struct Book {
    pub entries: Vec<(Server, bool)>,
    pub last: Option<usize>,
    recent: Vec<usize>,
    // Public change counters, not credentials. Other processes discard stale grants.
    versions: Vec<u64>,
}

impl Book {
    pub fn index(&self, server: &Server) -> Option<usize> {
        self.entries.iter().position(|(s, _)| same(s, server))
    }

    pub fn selected(&self) -> Option<&(Server, bool)> {
        self.last.and_then(|i| self.entries.get(i))
    }

    fn connected(&mut self, i: usize) {
        self.recent.retain(|&old| old != i);
        self.recent.insert(0, i);
        self.last = Some(i);
    }

    fn remove(&mut self, i: usize) {
        self.entries.remove(i);
        self.versions.remove(i);
        self.recent.retain(|&old| old != i);
        for index in &mut self.recent {
            if *index > i {
                *index -= 1;
            }
        }
        self.last = self.recent.first().copied();
    }
}

pub fn same(a: &Server, b: &Server) -> bool {
    a.parts() == b.parts() && a.tls().ok() == b.tls().ok()
}

pub fn label(server: &Server) -> String {
    let (kind, host, port, user, db) = server.parts();
    let tls = match server.tls() {
        Ok(Tls::Prefer) => "",
        Ok(Tls::Require) => " · TLS",
        Ok(Tls::Verify) => crate::tr("tls.verified"),
        _ => crate::tr("tls.off"),
    };
    let host = host.trim_end_matches(".selectdbfe.rds.aliyuncs.com");
    let engine = if server.selectdb() {
        "SelectDB"
    } else {
        kind.spec().label
    };
    format!("{engine} · {db} · {user} · {host}:{port}{tls}")
}

fn invalid() -> &'static str {
    crate::tr("profile.invalid")
}
const LIMIT: usize = 1024 * 1024;

pub fn load() -> Result<Book, &'static str> {
    let path = path().map_err(|_| invalid())?;
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Book::default()),
        Ok(m) if m.is_file() && m.len() <= LIMIT as u64 => (),
        _ => return Err(invalid()),
    }
    let book = parse(
        serde_json::from_slice(&fs::read(path).map_err(|_| invalid())?).map_err(|_| invalid())?,
    )?;
    secret_storage::prune(&book.entries, &book.versions);
    Ok(book)
}

fn parse(v: Value) -> Result<Book, &'static str> {
    let (rows, last) = if let Some(rows) = v["connections"].as_array() {
        let last = if v["last"].is_null() {
            None
        } else {
            Some(
                v["last"]
                    .as_u64()
                    .filter(|n| *n < rows.len() as u64)
                    .ok_or(invalid())? as usize,
            )
        };
        (rows.as_slice(), last)
    } else {
        (std::slice::from_ref(&v), Some(0))
    };
    let recent = match v.get("recent") {
        None => last.into_iter().collect(),
        Some(r) => serde_json::from_value::<Vec<usize>>(r.clone()).map_err(|_| invalid())?,
    };
    if recent.first().copied() != last || recent.iter().any(|&i| i >= rows.len()) {
        return Err(invalid());
    }
    let mut book = Book {
        entries: Vec::new(),
        last,
        recent,
        versions: Vec::new(),
    };
    for row in rows {
        let server = decode(row).ok_or(invalid())?;
        let remembered = row["keychain"].as_bool().unwrap_or(false);
        if remembered && secret_storage::account(&server).is_none() {
            return Err(invalid());
        }
        book.versions.push(match row.get("credentialRevision") {
            None => 0,
            Some(value) => value.as_u64().ok_or(invalid())?,
        });
        book.entries.push((server, remembered));
    }
    Ok(book)
}

fn decode(v: &Value) -> Option<Server> {
    let port = v["port"].as_str()?.parse::<u16>().ok().filter(|p| *p > 0)?;
    let db = v["database"].as_str()?;
    if db.is_empty() || db.contains(['/', '?', '#', '@']) {
        return None;
    }
    // Older releases only wrote SelectDB profiles. Never reinterpret an untagged host.
    let engine = match v.get("engine") {
        None => "selectdb",
        Some(e) => e.as_str()?,
    };
    let kind = match engine {
        "mysql" | "selectdb" => Kind::Mysql,
        "postgres" => Kind::Postgres,
        _ => return None,
    };
    let s = Server::from_parts(
        kind,
        v["host"].as_str()?,
        Some(port),
        v["user"].as_str()?,
        "",
        db,
    )?;
    if s.engine() != engine {
        return None;
    }
    match v["tls"].as_str()? {
        "prefer" => Some(s),
        mode @ ("disable" | "require" | "verify-full") => {
            Server::parse(&format!("{}?sslmode={mode}", s.without_password()))
        }
        _ => None,
    }
}

pub fn connect(server: Server) -> Result<Server, &'static str> {
    resolve(server, false)
}

pub fn explicit_connect(server: Server) -> Result<Server, &'static str> {
    resolve(server, true)
}

fn resolve(server: Server, retry: bool) -> Result<Server, &'static str> {
    if server.has_password() || server.session_options() {
        return Ok(server);
    }
    let book = load()?;
    if let Some(i) = book.index(&server)
        && book.entries[i].1
    {
        let id = secret_storage::account(&server).ok_or(invalid())?;
        return secret_storage::apply(server, &id, book.versions[i], retry);
    }
    Ok(server)
}

// Serialise changes across Winc windows, always reading the latest book under lock.
fn writer() -> Result<fs::File, &'static str> {
    let path = path().map_err(|_| invalid())?;
    fs::create_dir_all(path.parent().unwrap()).map_err(|_| invalid())?;
    let file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path.with_extension("lock"))
        .map_err(|_| invalid())?;
    file.try_lock().map_err(|_| crate::tr("profile.busy"))?;
    Ok(file)
}

/// True only for a successfully connected saved database profile.
pub fn success(server: &Server) -> Result<bool, &'static str> {
    if secret_storage::account(server).is_none() {
        return Ok(false);
    }
    let _lock = writer()?;
    let mut book = load()?;
    let Some(i) = book.index(server) else {
        return Ok(false);
    };
    if book.last != Some(i) {
        book.connected(i);
        write(&book).map_err(|_| crate::tr("profile.recent"))?;
    }
    Ok(true)
}

pub fn save(server: &Server, secret: Option<&str>) -> Result<Book, &'static str> {
    let _lock = writer()?;
    let mut book = load()?;
    let clean = decode(&encode(server, false)?)
        .filter(|s| same(s, server))
        .ok_or(invalid())?;
    let i = match book.index(server) {
        Some(i) => i,
        None => {
            book.entries.push((clean, false));
            book.versions.push(0);
            book.entries.len() - 1
        }
    };
    if let Some(password) = secret {
        if password.is_empty() {
            return Err(crate::tr("profile.password"));
        }
        let id = secret_storage::account(server).ok_or(crate::tr("profile.required"))?;
        let updating = book.entries[i].1;
        let version = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| invalid())?
            .as_micros() as u64;
        book.versions[i] = version.max(book.versions[i].saturating_add(1));
        secret_storage::store(&id, password, book.versions[i])?;
        book.entries[i].1 = true;
        if write(&book).is_err() {
            if updating {
                return Err(crate::tr("secret.restart"));
            }
            secret_storage::remove(&id)?;
            return Err(crate::tr("profile.rollback"));
        }
    } else {
        write(&book).map_err(|_| crate::tr("profile.write"))?;
    }
    Ok(book)
}

pub fn forget(server: &Server) -> Result<Book, &'static str> {
    let _lock = writer()?;
    let mut book = load()?;
    let i = book.index(server).ok_or(crate::tr("profile.gone"))?;
    if book.entries[i].1 {
        secret_storage::remove(&secret_storage::account(server).ok_or(invalid())?)?;
    }
    book.remove(i);
    write(&book).map_err(|_| crate::tr("profile.remove"))?;
    Ok(book)
}

fn encode(server: &Server, remembered: bool) -> Result<Value, &'static str> {
    let (_, host, port, user, database) = server.parts();
    let tls = match server.tls().map_err(|_| invalid())? {
        Tls::Off => "disable",
        Tls::Prefer => "prefer",
        Tls::Require => "require",
        Tls::Verify => "verify-full",
    };
    Ok(
        json!({"engine":server.engine(),"host":host,"port":port,"user":user,"database":database,"tls":tls,"keychain":remembered}),
    )
}

fn write(book: &Book) -> io::Result<()> {
    let rows = book
        .entries
        .iter()
        .enumerate()
        .map(|(i, (s, p))| {
            let mut row = encode(s, *p)?;
            if *p {
                row["credentialRevision"] = json!(book.versions[i]);
            }
            Ok::<Value, &'static str>(row)
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(io::Error::other)?;
    let v = json!({"connections":rows,"last":book.last,"recent":book.recent});
    if v.to_string().len() > LIMIT {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let path = path()?;
    fs::create_dir_all(path.parent().unwrap())?;
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.write(true).create_new(true).open(&temp)?;
    let result = file
        .write_all(v.to_string().as_bytes())
        .and_then(|_| file.sync_all())
        .and_then(|_| fs::rename(&temp, &path));
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(db: &str) -> Value {
        json!({"host":"sample.selectdbfe.rds.aliyuncs.com","port":"9030",
               "user":"demo","database":db,"tls":"prefer","keychain":true})
    }

    #[test]
    fn mixed_profile_history_and_session_only_parameters() {
        let pg = Server::parse("postgres://demo@localhost/demo").unwrap();
        let maria = Server::parse("mariadb://demo@localhost/demo").unwrap();
        let rows = vec![
            sample("legacy"),
            encode(&pg, true).unwrap(),
            encode(&maria, true).unwrap(),
        ];
        let mut book = parse(json!({"connections":rows,"last":1,"recent":[1,0]})).unwrap();
        assert_eq!(book.index(&pg), Some(1));
        book.connected(2);
        assert!(same(&book.selected().unwrap().0, &maria));
        book.remove(2);
        assert!(same(&book.selected().unwrap().0, &pg));
        book.remove(1);
        assert!(book.selected().unwrap().0.selectdb());
        let session =
            Server::parse("postgres://demo@localhost/demo?options=-csearch_path%3Dother").unwrap();
        assert!(secret_storage::account(&session).is_none());
    }

    #[test]
    fn saved_engines_are_distinct_and_legacy_key_is_unchanged() {
        let old = decode(&sample("demo")).unwrap();
        assert_eq!(
            secret_storage::account(&old).unwrap(),
            json!([
                "sample.selectdbfe.rds.aliyuncs.com",
                "9030",
                "demo",
                "demo",
                "prefer"
            ])
            .to_string()
        );
        let mut rows = vec![sample("demo")];
        for url in [
            "mysql://demo@localhost:5555/demo?sslmode=require",
            "postgres://demo@localhost:5555/demo?sslmode=require",
        ] {
            let server = Server::parse(url).unwrap();
            let row = encode(&server.clone().with_password("fixture"), true).unwrap();
            assert!(!row.to_string().contains("fixture"));
            assert!(same(&server, &decode(&row).unwrap()));
            rows.push(row);
        }
        let book = parse(json!({"connections":rows,"last":2})).unwrap();
        assert_eq!(book.selected().unwrap().0.parts().0, Kind::Postgres);
        assert_ne!(
            secret_storage::account(&book.entries[1].0),
            secret_storage::account(&book.entries[2].0)
        );
        for bad in [json!(null), json!("oracle"), json!("selectdb")] {
            let mut row = rows[1].clone();
            row["engine"] = bad;
            assert!(decode(&row).is_none());
        }
    }

    #[test]
    fn saved_is_not_connected_and_deletion_restores_history() {
        let mut book =
            parse(json!({"connections":[sample("a"),sample("b"),sample("c")],"last":null}))
                .unwrap();
        assert!(book.selected().is_none());
        book.connected(0);
        book.connected(2);
        book.connected(1);
        book.connected(2);
        book.remove(0);
        assert_eq!(book.selected().unwrap().0.parts().4, "c");
        book.remove(1);
        assert_eq!(book.selected().unwrap().0.parts().4, "b");
        book.remove(0);
        assert!(book.selected().is_none());
    }
    #[test]
    fn credential_versions_follow_identity_not_selection_order() {
        let mut second = sample("b");
        second["credentialRevision"] = json!(42);
        let mut book = parse(json!({"connections":[sample("a"),second],"last":0})).unwrap();
        assert_eq!(book.versions, [0, 42]);
        book.connected(1);
        book.connected(0);
        assert_eq!(book.versions, [0, 42]);
        book.remove(0);
        assert_eq!(book.versions, [42]);
        let mut invalid = sample("c");
        invalid["credentialRevision"] = json!("bad");
        assert!(parse(invalid).is_err());
    }

    #[test]
    fn legacy_and_invalid_indexes() {
        assert_eq!(parse(sample("a")).unwrap().last, Some(0));
        let legacy = json!({"connections":[sample("a"),sample("b")],"last":1});
        assert_eq!(parse(legacy).unwrap().recent, [1]);
        assert!(parse(json!({"connections":[sample("a")],"last":0,"recent":[0,4]})).is_err());
    }
}
