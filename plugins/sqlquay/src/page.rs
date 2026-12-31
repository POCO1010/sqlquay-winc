//! The pages for database files and servers. Each tab has a thread that owns its connection,
//! handles its events in order and renders it.

use crate::form::Form;
use crate::link::{Link, Size, error, lock};
use crate::output::{self, RESULT};
use crate::session::{Session, Source};
use crate::{profile, server::Server};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use winc_plugin::{Call, Fault, Handler, Host, Reply, has, number};

/// The page of a database file.
const FILE: &str = "database";
/// The page of a database server.
const SERVER: &str = "server";
pub const SCHEMA: &str = "schema";
/// Node types the page uses.
const NODES: [&str; 10] = [
    "box",
    "select",
    "input",
    "button",
    "table",
    "code",
    "svg",
    "text",
    "separator",
    "progress",
];

pub fn fault_key(_: Fault) -> &'static str {
    "failed"
}

/// What a tab shows.
enum Screen {
    Connect(Box<Form>),
    Browse(Box<Session>),
}

/// An event with its number.
type Event = (u64, String, Value);

struct Tab {
    events: Sender<Event>,
    /// The number of the last event.
    last: u64,
    link: Arc<Link>,
}

#[derive(Default)]
struct State {
    supported: bool,
    tabs: HashMap<u64, Tab>,
    from_sql: bool,
    active: Option<u64>,
    documents: HashMap<u64, crate::annotations::Document>,
}

#[derive(Default)]
pub struct Plugin {
    state: Arc<Mutex<State>>,
}

fn connect(link: &Link, url: String) -> Screen {
    let form = Form::new(url);
    form.render(link);
    Screen::Connect(Box::new(form))
}

fn browse(link: &Link, server: Server, typed: String, number: u64) -> Result<Screen, String> {
    if link.page == SCHEMA && !server.selectdb() {
        return Err(crate::tr("profile.choose").into());
    }
    let title = server.title();
    let mut session = Session::open(link, Source::Server { server, typed })
        .inspect_err(|_| *lock(&link.stop) = None)?;
    if let Source::Server { server, .. } = &session.source {
        if link.cancelled(number) {
            return Err(link.host.tr("cancelled").to_owned());
        }
        if number == 0
            && server.selectdb()
            && !crate::binding::selected(None).is_ok_and(|s| profile::same(&s, server))
        {
            *lock(&link.stop) = None;
            return Err(crate::tr("schema.changed").into());
        }
        crate::binding::attach(link.tab, server);
        // Job zero restores a tab automatically; it must not lift a timeout pause.
        if number != 0 {
            match profile::success(server) {
                Ok(true) => {
                    if let Err(e) = crate::direct_preview::resume() {
                        crate::link::alarm(&link.host, &e);
                    }
                }
                Ok(false) => {}
                Err(e) => crate::link::alarm(&link.host, e),
            }
        }
    }
    link.send("winc/setTitle", json!({"title":title}));
    link.shown().title = title;
    link.show_result(&link.shown());
    if link.page == SCHEMA {
        session.locate(link);
    }
    session.render(link, number);
    Ok(Screen::Browse(Box::new(session)))
}

// Only enter here on page open, never on disconnect or a failed attempt.
fn open_server(link: &Arc<Link>) -> Screen {
    let Some((server, true)) = profile::load()
        .ok()
        .and_then(|b| b.entries.get(crate::binding::selected_index(&b)?).cloned())
    else {
        return connect(link, String::new());
    };
    link.busy(0, false);
    let result = profile::connect(server)
        .map_err(str::to_owned)
        .and_then(|server| {
            if !server.has_password() || link.cancelled(0) {
                return Err(crate::tr("profile.failed").into());
            }
            browse(link, server, String::new(), 0)
        });
    match result {
        Ok(screen) => screen,
        Err(text) => {
            let mut form = Form::new(String::new());
            form.error = Some(text);
            form.render(link);
            Screen::Connect(Box::new(form))
        }
    }
}

/// Whether an event runs the query.
fn runs(method: &str, p: &Value) -> bool {
    let id = p["id"].as_str().unwrap_or_default();
    match method {
        "winc/click" => id == "run",
        "winc/submit" => id.starts_with("sql-"),
        _ => false,
    }
}

/// Shows a tab and handles its events until it closes.
fn run(link: &Arc<Link>, params: Value, events: &Receiver<Event>) {
    let mut screen = if matches!(link.page, SERVER | SCHEMA) {
        open_server(link)
    } else {
        let path = params["path"]
            .as_str()
            .or(params["remote"]["path"].as_str());
        let name = path.and_then(|p| p.rsplit(['/', '\\']).next());
        link.shown().title = name.unwrap_or_default().to_owned();
        link.busy(0, false);
        match Session::open(link, Source::File(params)) {
            Ok(mut session) => {
                session.render(link, 0);
                Screen::Browse(Box::new(session))
            }
            Err(text) => return link.render(true, |_| json!([error(&text)])),
        }
    };
    let mut previous: Option<Box<Session>> = None;
    for (number, method, p) in events {
        if link.cancelled(u64::MAX - 1) {
            return;
        }
        if link.cancelled(number) && method != "winc/change" {
            continue;
        }
        if method != "winc/input" {
            link.busy(number, runs(&method, &p));
        }
        screen = match screen {
            Screen::Connect(_)
                if method == "winc/click" && p["id"] == "back" && previous.is_some() =>
            {
                let mut session = previous.take().unwrap();
                session.resume(link);
                Screen::Browse(session)
            }
            Screen::Connect(mut form) => match form.event(link, &method, &p) {
                Some(server) => {
                    let url = server.without_password();
                    match browse(link, server, url, number) {
                        Ok(screen) => {
                            if let Some(old) = previous.take() {
                                thread::spawn(move || drop(old));
                            }
                            screen
                        }
                        Err(text) => {
                            if let Some(old) = previous.as_mut() {
                                old.restore_stop(link);
                            }
                            form.error = Some(text);
                            form.render(link);
                            Screen::Connect(form)
                        }
                    }
                }
                None => {
                    if method != "winc/input" {
                        form.render(link);
                    }
                    Screen::Connect(form)
                }
            },
            Screen::Browse(mut session) => {
                if link.page == SCHEMA
                    && method == "winc/click"
                    && p["id"] == "locate"
                    && let Source::Server { server, .. } = &session.source
                    && crate::binding::selected(None).is_ok_and(|s| !profile::same(&s, server))
                {
                    open_server(link)
                } else if method == "winc/change"
                    && p["id"] == "switch-profile"
                    && let Some(n) = p["value"].as_u64().and_then(|v| v.checked_sub(1))
                    && let Source::Server { server, .. } = &session.source
                    && server.selectdb()
                {
                    let target = session.alternatives.get(n as usize).cloned();
                    if let Some((target, true)) = target {
                        let next = profile::connect(target)
                            .map_err(str::to_owned)
                            .and_then(|s| {
                                if !s.has_password() {
                                    return Err(crate::tr("profile.changed").into());
                                }
                                browse(link, s, String::new(), number)
                            });
                        match next {
                            Ok(screen) => {
                                thread::spawn(move || drop(session));
                                screen
                            }
                            Err(msg) => {
                                crate::link::alarm(
                                    &link.host,
                                    &crate::TEXT.format(
                                        "profile.switchFailed",
                                        &[("msg", &msg.to_string())],
                                    ),
                                );
                                session.resume(link);
                                Screen::Browse(session)
                            }
                        }
                    } else {
                        let url = target
                            .map(|(s, _)| s.without_password())
                            .unwrap_or_default();
                        let mut form = Form::new(url.clone());
                        if url.is_empty() {
                            form.choose(None);
                        }
                        form.back = true;
                        previous = Some(session);
                        link.shown().head.clear();
                        form.render(link);
                        Screen::Connect(Box::new(form))
                    }
                } else if method == "winc/click"
                    && p["id"] == "disconnect"
                    && let Source::Server { typed, .. } = &mut session.source
                {
                    crate::binding::release(link.tab, true);
                    let url = std::mem::take(typed);
                    // Closing a connection waits for the server, which may not answer any more.
                    thread::spawn(move || drop(session));
                    *lock(&link.stop) = None;
                    link.reset();
                    link.send("winc/setTitle", json!({"title":""}));
                    connect(link, url)
                } else {
                    session.handle(link, number, &method, &p);
                    Screen::Browse(session)
                }
            }
        };
        link.idle();
    }
    crate::binding::release(link.tab, false);
}

impl Plugin {
    fn opened(&self, host: &Host, page: &'static str, p: Value) {
        let Ok(tab) = number(&p["tab"]) else { return };
        let link = Arc::new(Link::new(host.clone(), page, tab));
        link.shown().size = Size::opened(&p);
        let mut state = lock(&self.state);
        if !state.supported {
            return link.render(true, |_| json!([error(host.tr("upgrade"))]));
        }
        let (events, received) = channel();
        let entry = Tab {
            events,
            last: 0,
            link: link.clone(),
        };
        state.tabs.insert(tab, entry);
        thread::spawn(move || run(&link, p, &received));
    }
}

impl State {
    fn focus(&mut self, host: &Host, next: Option<u64>) {
        if self.active == next {
            return;
        }
        if let Some(id) = self.active
            && let Some(doc) = self.documents.get_mut(&id)
        {
            doc.hide(host, id);
        }
        self.active = next;
    }
}

impl Handler for Plugin {
    fn notify(&self, host: &Host, method: &str, p: Value) {
        match method {
            "winc/initialize" => {
                let init = host.init();
                crate::locale(init.locale());
                let nodes = &init.capabilities()["nodes"];
                let mut state = lock(&self.state);
                state.supported = NODES.iter().all(|n| has(nodes, n));
                host.notify("winc/watchSelection", json!({"enabled":true}));
                let window = Arc::downgrade(&self.state);
                let host = host.clone();
                thread::spawn(move || {
                    loop {
                        thread::sleep(std::time::Duration::from_millis(120));
                        let Some(window) = window.upgrade() else {
                            break;
                        };
                        let mut state = lock(&window);
                        if let Some(id) = state.active
                            && let Some(doc) = state.documents.get_mut(&id)
                        {
                            doc.tick(&host, id);
                        }
                    }
                });
            }
            "winc/selectionChanged" => {
                let mut state = lock(&self.state);
                let id = p["document"].as_u64();
                state.focus(host, id);
                if let Some(id) = id
                    && let Some(doc) = state.documents.get_mut(&id)
                {
                    doc.selection(host, id, &p);
                }
            }
            "winc/documentOpened" | "winc/documentChanged" => {
                let Some(id) = p["document"].as_u64() else {
                    return;
                };
                let mut state = lock(&self.state);
                if method == "winc/documentOpened"
                    && (!p["remote"].is_null() || p["language"] != "sql")
                {
                    state.documents.remove(&id);
                    return;
                }
                if method == "winc/documentChanged" && !state.documents.contains_key(&id) {
                    return;
                }
                if method == "winc/documentOpened"
                    && let Some(path) = p["path"].as_str()
                {
                    crate::binding::opened(id, Path::new(path));
                }
                state
                    .documents
                    .entry(id)
                    .or_default()
                    .annotate(host, id, &p);
            }
            "winc/documentClosed" => {
                if let Some(id) = p["document"].as_u64() {
                    crate::binding::closed(id);
                }
                if let Some(id) = p["document"].as_u64()
                    && let Some(doc) = lock(&self.state).documents.remove(&id)
                    && let Some(link) = doc.result
                {
                    link.forget_result();
                }
            }
            "winc/decorationClicked" => {
                if let Some(id) = p["document"].as_u64()
                    && let Some(doc) = lock(&self.state).documents.get_mut(&id)
                {
                    doc.click(host, id, &p);
                }
            }
            "winc/pageOpened" => match p["page"].as_str() {
                Some(FILE) => self.opened(host, FILE, p),
                Some(SERVER) => self.opened(host, SERVER, p),
                Some(SCHEMA) => {
                    lock(&self.state).from_sql = false;
                    self.opened(host, SCHEMA, p)
                }
                Some(RESULT) => {
                    let Ok(tab) = number(&p["tab"]) else { return };
                    let state = lock(&self.state);
                    match output::source(&p["path"]).and_then(|t| {
                        state
                            .tabs
                            .get(&t)
                            .map(|s| &s.link)
                            .or_else(|| state.documents.get(&t)?.result.as_ref())
                    }) {
                        Some(link) => link.result_opened(tab, &p),
                        None => output::blank(host, tab),
                    }
                }
                _ => {}
            },
            // Winc reuses a page tab; a second click only activates it.
            "winc/activeEditorChanged" => {
                let mut state = lock(&self.state);
                state.focus(host, p["document"].as_u64());
                if p["page"] == SERVER
                    && let Some(tab) = p["tab"].as_u64()
                    && state.tabs.contains_key(&tab)
                {
                    crate::binding::activate(tab);
                }
                let from_sql = state.from_sql;
                state.from_sql = p["language"] == "sql"
                    || p["name"]
                        .as_str()
                        .is_some_and(|n| n.to_ascii_lowercase().ends_with(".sql"));
                if from_sql
                    && p["page"] == SCHEMA
                    && let Some(tab) = p["tab"].as_u64().and_then(|n| state.tabs.get_mut(&n))
                    && tab.link.page == SCHEMA
                {
                    tab.last += 1;
                    let _ =
                        tab.events
                            .send((tab.last, "winc/click".into(), json!({"id":"locate"})));
                }
            }
            "winc/pageResized" => {
                let Ok(resized) = number(&p["tab"]) else {
                    return;
                };
                let state = lock(&self.state);
                if let Some(tab) = state.tabs.get(&resized) {
                    tab.link.resized(&p);
                }
                for link in state.documents.values().filter_map(|d| d.result.as_ref()) {
                    if *lock(&link.output) == Some(resized) {
                        link.result_resized(&p);
                    }
                }
                for tab in state.tabs.values() {
                    if *lock(&tab.link.output) == Some(resized) {
                        tab.link.result_resized(&p);
                    }
                }
            }
            "winc/pageClosed" => {
                let Ok(closed) = number(&p["tab"]) else {
                    return;
                };
                let mut state = lock(&self.state);
                if let Some(tab) = state.tabs.remove(&closed) {
                    tab.link.cancel(u64::MAX);
                    crate::binding::release(closed, false);
                    tab.link.forget_result();
                }
                for doc in state.documents.values_mut() {
                    if doc
                        .result
                        .as_ref()
                        .is_some_and(|l| *lock(&l.output) == Some(closed))
                    {
                        doc.result = None;
                    }
                }
                for tab in state.tabs.values() {
                    let mut output = lock(&tab.link.output);
                    *output = output.filter(|t| *t != closed);
                }
            }
            "winc/change" | "winc/input" | "winc/submit" | "winc/click" | "winc/activate" => {
                let Ok(tab) = number(&p["tab"]) else { return };
                let mut state = lock(&self.state);
                let Some(tab) = state.tabs.get_mut(&tab) else {
                    return;
                };
                let id = p["id"].as_str().unwrap_or_default();
                match (method, id) {
                    ("winc/click", "cancel") => return tab.link.cancel(tab.last),
                    ("winc/click", "disconnect") => tab.link.cancel(tab.last),
                    ("winc/click", "below") => return tab.link.focus(),
                    ("winc/change", "view") if tab.link.page != SCHEMA => {
                        tab.link.switch(&p["value"])
                    }
                    ("winc/input", _) if tab.link.typed(id, &p["value"]) => return,
                    ("winc/submit", _) => {
                        tab.link.typed(id, &p["value"]);
                    }
                    _ => {}
                }
                if runs(method, &p) {
                    if tab.link.shown().sql.trim().is_empty() {
                        return;
                    }
                    tab.link.open_result(method == "winc/submit");
                }
                // Enter on a focused card opens it like a click.
                let method = match method {
                    "winc/activate" => "winc/click",
                    method => method,
                };
                tab.last += 1;
                let _ = tab.events.send((tab.last, method.to_owned(), p));
            }
            _ => {}
        }
    }

    fn close(&self) {
        for &doc in lock(&self.state).documents.keys() {
            crate::binding::closed(doc);
        }
    }

    fn request(&self, _: &Host, _: &mut Call) -> Reply {
        Err(Fault::Method.into())
    }
}
