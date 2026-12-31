//! Explicit connection form. No workspace environment discovery.
use crate::link::{Link, column, error, muted, row};
use crate::profile;
use crate::server::{ENGINES, EngineSpec, SELECTDB, Server};
use serde_json::{Value, json};
const MODE_PARAMS: usize = 0;
const MODE_URL: usize = 1;

pub struct Form {
    mode: usize,
    engine: usize,
    host: String,
    port: String,
    user: String,
    database: String,
    pub url: String,
    password: String,
    pub error: Option<String>,
    book: profile::Book,
    selected: Option<usize>,
    pub back: bool,
    notice: Option<String>,
    /// Incremented whenever programmatic fill updates fields so Winc replaces controlled values.
    revision: u64,
}

impl Default for Form {
    fn default() -> Self {
        let spec = &ENGINES[SELECTDB];
        Self {
            mode: MODE_PARAMS,
            engine: SELECTDB,
            host: String::new(),
            port: spec.default_port.to_string(),
            user: spec.default_user.to_owned(),
            database: spec.default_db.to_owned(),
            url: String::new(),
            password: String::new(),
            error: None,
            book: profile::Book::default(),
            selected: None,
            back: false,
            notice: None,
            revision: 0,
        }
    }
}

impl Form {
    pub fn new(url: String) -> Self {
        let mut form = Self::default();
        match profile::load() {
            Ok(book) => {
                form.book = book;
                if url.is_empty()
                    && let Some(i) = crate::binding::selected_index(&form.book)
                {
                    form.choose(Some(i));
                }
            }
            Err(msg) => form.error = Some(msg.into()),
        }
        if let Some(server) = Server::parse(&url) {
            form.selected = form.book.index(&server);
            form.apply_server(&server);
            if url.contains('?') {
                form.mode = MODE_URL;
            }
        } else if !url.is_empty() {
            form.mode = MODE_URL;
            form.url = url;
        }
        form
    }

    pub fn choose(&mut self, selected: Option<usize>) {
        self.password.clear();
        self.url.clear();
        self.selected = selected;
        self.error = None;
        self.notice = None;
        if let Some(i) = selected {
            let (server, remembered) = self.book.entries[i].clone();
            self.apply_server(&server);
            if self.url.contains('?') {
                self.mode = MODE_URL;
            }
            self.notice = Some(
                if remembered {
                    crate::tr("profile.saved")
                } else {
                    crate::tr("profile.enter")
                }
                .into(),
            );
        } else {
            self.mode = MODE_PARAMS;
            self.engine = SELECTDB;
            self.host.clear();
            self.port = ENGINES[SELECTDB].default_port.to_string();
            self.user.clear();
            self.database.clear();
            self.revision += 1;
        }
    }

    fn spec(&self) -> &'static EngineSpec {
        ENGINES.get(self.engine).unwrap_or(&ENGINES[0])
    }

    fn apply_server(&mut self, server: &Server) {
        let (kind, host, port, user, database) = server.parts();
        self.mode = MODE_PARAMS;
        self.engine = if server.selectdb() {
            SELECTDB
        } else {
            ENGINES.iter().position(|e| e.kind == kind).unwrap_or(0)
        };
        self.host = host;
        self.port = port;
        self.user = user;
        self.database = database;
        if self.password.is_empty()
            && let Some(password) = server.password()
        {
            self.password = password;
        }
        self.url = server.without_password();
        self.revision += 1;
    }

    fn parse_port(&self) -> Option<Option<u16>> {
        match self.port.trim() {
            "" => Some(None),
            raw => raw.parse::<u16>().ok().filter(|p| *p > 0).map(Some),
        }
    }

    fn switch_mode(&mut self, next: usize) {
        if next == self.mode || next > MODE_URL {
            return;
        }
        if next == MODE_URL {
            if let Some(port) = self.parse_port()
                && let Some(server) = Server::from_parts(
                    self.spec().kind,
                    &self.host,
                    port,
                    &self.user,
                    "",
                    &self.database,
                )
            {
                self.url = server.without_password();
            }
        } else if let Some(server) = Server::parse(&self.url) {
            self.apply_server(&server);
        }
        self.mode = next;
        self.error = None;
        self.revision += 1;
    }

    fn switch_engine(&mut self, next: usize) {
        if next == self.engine || next >= ENGINES.len() {
            return;
        }
        let prev = self.spec();
        let target = &ENGINES[next];
        if self.port == prev.default_port.to_string() {
            self.port = target.default_port.to_string();
        }
        if self.user == prev.default_user {
            self.user = target.default_user.to_owned();
        }
        if self.database == prev.default_db {
            self.database = target.default_db.to_owned();
        }
        self.password.clear();
        self.selected = None;
        self.engine = next;
        self.error = None;
        self.revision += 1;
    }

    /// Renders a clean, card-less server connection form with scalable engine dropdown.
    pub fn render(&self, link: &Link) {
        let tr = |key| link.host.tr(key);
        let id = |name: &str| format!("{name}-{}", self.revision);
        let field = |label: &str, input: Value| column(4, json!([muted(label), input]));

        let switcher = json!({
            "type": "select",
            "kind": "buttons",
            "id": "mode",
            "options": [tr("mode.params"), tr("mode.url")],
            "value": self.mode
        });
        let mut head = vec![switcher];
        if self.mode == MODE_PARAMS {
            let engines: Vec<&str> = ENGINES.iter().map(|e| e.label).collect();
            head.push(json!({
                "type": "select",
                "id": "engine",
                "compact": true,
                "icon": "winc:database",
                "tooltip": tr("engine"),
                "options": engines,
                "value": self.engine
            }));
        }

        let form_body = if self.mode == MODE_URL {
            vec![
                field(
                    tr("address"),
                    json!({
                        "type": "input",
                        "id": id("url"),
                        "value": self.url,
                        "placeholder": tr("address.placeholder")
                    }),
                ),
                field(
                    tr("password"),
                    json!({
                        "type": "input",
                        "id": id("password"),
                        "kind": "password",
                        "value": self.password,
                        "placeholder": tr("optional")
                    }),
                ),
            ]
        } else {
            let spec = self.spec();
            let port_ph = spec.default_port.to_string();
            let db_ph = if spec.default_db.is_empty() {
                tr("optional")
            } else {
                spec.default_db
            };
            vec![
                row(
                    12,
                    json!([
                        field(
                            tr("host"),
                            json!({
                                "type": "input",
                                "id": id("host"),
                                "value": self.host,
                                "placeholder": if self.engine==SELECTDB {"SelectDB FE"} else {"127.0.0.1"}
                            }),
                        ),
                        field(
                            tr("port"),
                            json!({
                                "type": "input",
                                "id": id("port"),
                                "value": self.port,
                                "placeholder": port_ph
                            }),
                        ),
                    ]),
                ),
                row(
                    12,
                    json!([
                        field(
                            tr("user"),
                            json!({
                                "type": "input",
                                "id": id("user"),
                                "value": self.user,
                                "placeholder": spec.default_user
                            }),
                        ),
                        field(
                            tr("password"),
                            json!({
                                "type": "input",
                                "id": id("password"),
                                "kind": "password",
                                "value": self.password,
                                "placeholder": tr("optional")
                            }),
                        ),
                    ]),
                ),
                field(
                    tr("database"),
                    json!({
                        "type": "input",
                        "id": id("database"),
                        "value": self.database,
                        "placeholder": db_ph
                    }),
                ),
            ]
        };

        head.push(json!({"type":"button","id":"save-profile",
            "text":crate::tr("profile.save"),
            "tooltip":crate::tr("profile.save.tip")}));
        link.render(false, |shown| {
            let mut nodes = Vec::new();
            if !self.book.entries.is_empty() || self.back {
                let mut names = vec![crate::tr("profile.new").to_owned()];
                names.extend(self.book.entries.iter().map(|(s,_)| profile::label(s)));
                let mut bar = vec![json!({"type":"select","id":"profiles","options":names,
                    "value":self.selected.map_or(0, |i| i+1),"tooltip":crate::tr("profile.list")})];
                if self.selected.is_some() {
                    bar.push(json!({"type":"button","id":"forget-profile","text":crate::tr("profile.forget"),
                        "tooltip":crate::tr("profile.forget.tip")}));
                }
                if self.back {
                    bar.push(json!({"type":"button","id":"back","text":crate::tr("profile.back")}));
                }
                nodes.push(row(8,json!(bar)));
            }
            nodes.push(column(8, json!([row(8, json!(head)), shown.divider()])));
            nodes.extend(form_body.iter().cloned());
            let mut actions = vec![shown.status(link, "")];
            actions.push(json!({"type":"button","id":"save-keychain",
                "text":crate::tr("profile.remember"),"tooltip":crate::tr("profile.remember.tip")}));
            actions.push(json!({"type":"button","id":"connect","text":tr("connect"),"primary":true}));
            nodes.push(row(8, json!(actions)));
            if let Some(msg) = &self.notice { nodes.push(muted(msg)); }
            if let Some(err) = self.error.as_deref() {
                nodes.push(error(err));
            }
            json!([column(12, json!(nodes))])
        });
    }

    fn build_server(&mut self, link: &Link) -> Option<Server> {
        if self.mode == MODE_URL {
            let server = Server::parse(&self.url).map(|s| s.with_password(&self.password));
            if server.is_none() {
                self.error = Some(link.host.tr("badurl").to_owned());
            }
            return server;
        }
        let Some(port) = self.parse_port() else {
            self.error = Some(link.host.tr("badhost").to_owned());
            return None;
        };
        let server = Server::from_parts(
            self.spec().kind,
            &self.host,
            port,
            &self.user,
            &self.password,
            &self.database,
        );
        match server {
            Some(server)
                if self.engine == SELECTDB
                    && (!server.selectdb() || self.database.trim().is_empty()) =>
            {
                self.error = Some(crate::tr("profile.endpoint").into());
                None
            }
            Some(server) => {
                self.url = server.without_password();
                Some(server)
            }
            None => {
                self.error = Some(link.host.tr("badhost").to_owned());
                None
            }
        }
    }

    /// Applies an event to the form. Returns the explicit target when connecting.
    pub fn event(&mut self, link: &Link, method: &str, p: &Value) -> Option<Server> {
        let id = p["id"].as_str().unwrap_or_default();
        if let Some(value) = p["value"].as_str() {
            let base = id.split('-').next().unwrap_or(id);
            match base {
                "host" => self.host = value.to_owned(),
                "port" => self.port = value.to_owned(),
                "user" => self.user = value.to_owned(),
                "database" => self.database = value.to_owned(),
                "url" => self.url = value.to_owned(),
                "password" => self.password = value.to_owned(),
                _ => {}
            }
        }
        self.notice = None;
        match (method, id) {
            ("winc/change", "profiles") => {
                let n = p["value"].as_u64()? as usize;
                if n <= self.book.entries.len() {
                    self.choose(n.checked_sub(1));
                }
                None
            }
            ("winc/click", "save-profile" | "save-keychain") => {
                self.error = None;
                let server = self.build_server(link)?;
                if server.session_options() {
                    self.error = Some(crate::tr("profile.options").into());
                    return None;
                }
                if crate::secret_storage::account(&server).is_none() {
                    self.error = Some(crate::tr("profile.required").into());
                    return None;
                }
                let secret = (id == "save-keychain").then_some(self.password.as_str());
                match profile::save(&server, secret) {
                    Ok(book) => {
                        self.selected = book.index(&server);
                        let remembered = self.selected.is_some_and(|i| book.entries[i].1);
                        self.book = book;
                        if secret.is_some() {
                            self.password.clear();
                            self.url = server.without_password();
                            self.revision += 1;
                        }
                        self.notice = Some(
                            if remembered {
                                crate::tr("profile.saved.secret")
                            } else {
                                crate::tr("profile.saved.only")
                            }
                            .into(),
                        );
                    }
                    Err(msg) => self.error = Some(msg.into()),
                }
                None
            }
            ("winc/click", "forget-profile") => {
                self.error = None;
                match profile::forget(&self.book.entries[self.selected?].0) {
                    Ok(book) => {
                        self.book = book;
                        self.choose(self.book.last);
                        self.notice = Some(crate::tr("profile.removed").into());
                    }
                    Err(msg) => self.error = Some(msg.into()),
                }
                None
            }
            ("winc/change", "mode") => {
                if let Some(next) = p["value"].as_u64() {
                    self.switch_mode(next as usize);
                }
                None
            }
            ("winc/change", "engine") => {
                if let Some(next) = p["value"].as_u64() {
                    self.switch_engine(next as usize);
                }
                None
            }
            ("winc/submit", _) | ("winc/click", "connect") => {
                self.error = None;
                let server = self.build_server(link)?;
                match profile::explicit_connect(server) {
                    Ok(s) => Some(s),
                    Err(msg) => {
                        self.error = Some(msg.into());
                        None
                    }
                }
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choose_saved_profile_resets_engine_and_password() {
        let mut form = Form::default();
        for (url, label, port) in [
            ("postgres://demo@localhost/db", "PostgreSQL", "5432"),
            ("mariadb://demo@localhost/db", "MySQL · MariaDB", "3306"),
            (
                "mysql://demo@x.selectdbfe.rds.aliyuncs.com:9030/db",
                "SelectDB",
                "9030",
            ),
        ] {
            let server = Server::parse(url).unwrap();
            form.book.entries.push((server, true));
            form.password = "fixture".into();
            form.choose(Some(form.book.entries.len() - 1));
            assert_eq!(form.spec().label, label);
            assert_eq!(form.port, port);
            assert!(form.password.is_empty());
            assert!(!form.url.contains("fixture"));
        }
    }
}
