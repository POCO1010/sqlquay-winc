//! Winc SQL decorations. Scanning/typing never requests metadata or data.
use crate::{
    direct_preview::Target,
    link::{Link, alarm, error, muted},
    session,
    sql_table::{self, Table},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::Arc,
    thread,
    time::{Duration, Instant, SystemTime},
};
const GRACE: Duration = Duration::from_secs(3);
use winc_plugin::Host;

#[derive(Default)]
pub struct Document {
    revision: u64,
    text: String,
    lines: BTreeMap<usize, Vec<Table>>,
    pub result: Option<Arc<Link>>,
    caret: Option<usize>,
    visible: Option<usize>,
    hover: Option<(usize, Instant)>,
    signal: Option<PathBuf>,
    after: Option<SystemTime>,
}

fn name(table: &Table) -> String {
    match &table.schema {
        Some(db) => format!("{db}.{}", table.table),
        None => table.table.clone(),
    }
}

impl Document {
    fn update(&mut self, p: &Value) -> Option<()> {
        if let Some(s) = p["text"].as_str() {
            self.text = s.to_owned();
        } else {
            if p["baseRevision"].as_u64() != Some(self.revision) {
                return None;
            }
            for edit in p["changes"].as_array()? {
                let a = sql_table::offset(&self.text, &edit["start"])?;
                let b = sql_table::offset(&self.text, &edit["end"])?;
                if b < a {
                    return None;
                }
                self.text.replace_range(a..b, edit["text"].as_str()?);
            }
        }
        Some(())
    }

    pub fn annotate(&mut self, host: &Host, doc: u64, p: &Value) {
        self.lines.clear();
        self.visible = None;
        self.hover = None;
        self.caret = None;
        self.after = Some(SystemTime::now());
        if let Some(path) = p["path"].as_str() {
            self.signal = crate::binding::signal_path(std::path::Path::new(path));
        }
        if !p["remote"].is_null() || self.update(p).is_none() {
            self.text.clear();
            self.revision = u64::MAX;
            host.notify(
                "winc/setDecorations",
                json!({"document":doc,"revision":p["revision"],"items":[]}),
            );
            return;
        }
        self.revision = p["revision"].as_u64().unwrap_or(0);
        let (mut line, mut last) = (1, 0);
        for (a, b, t) in sql_table::tables(&self.text) {
            line += self.text[last..a].bytes().filter(|&v| v == b'\n').count();
            last = a;
            if self.text[a..b].contains('\n') {
                continue;
            }
            let list = self.lines.entry(line).or_default();
            if !list.contains(&t) && list.len() < 32 {
                list.push(t);
            }
        }
        self.publish(host, doc);
    }

    fn publish(&self, host: &Host, doc: u64) {
        let mut items = Vec::new();
        if let Some(line) = self.visible
            && let Some(refs) = self.lines.get(&line)
        {
            let mut item = json!({"line":line,"id":format!("rows-{line}"),
                "text":crate::tr("preview.action"),"color":"muted",
                "tooltip":crate::TEXT.format("preview.tip",&[("table",&refs.iter().map(name).collect::<Vec<_>>().join(" / ").to_string())])});
            if refs.len() > 1 {
                item["menu"] = Value::Array(
                    refs.iter()
                        .enumerate()
                        .map(|(n, t)| json!({"id":format!("table-{n}"),"title":name(t)}))
                        .collect(),
                );
            }
            items.push(item);
        }
        host.notify(
            "winc/setDecorations",
            json!({"document":doc,"revision":self.revision,"items":items}),
        );
    }

    fn display(&mut self, host: &Host, doc: u64, line: Option<usize>) {
        let next = line.filter(|n| self.lines.contains_key(n));
        if self.visible != next {
            self.visible = next;
            self.publish(host, doc);
        }
    }

    pub fn selection(&mut self, host: &Host, doc: u64, p: &Value) {
        let selection = &p["selections"][0];
        let caret = if p["revision"].as_u64() == Some(self.revision)
            && p["selections"].as_array().is_some_and(|s| s.len() == 1)
            && selection["start"] == selection["end"]
        {
            selection["start"]["line"].as_u64().map(|n| n as usize)
        } else {
            None
        };
        self.caret = caret;
        self.hover = None;
        self.after = Some(SystemTime::now());
        self.display(host, doc, caret);
    }

    pub fn hide(&mut self, host: &Host, doc: u64) {
        self.caret = None;
        self.hover = None;
        self.after = Some(SystemTime::now());
        self.display(host, doc, None);
    }

    pub fn tick(&mut self, host: &Host, doc: u64) {
        if self.lines.is_empty() {
            return;
        }
        let now = Instant::now();
        if let Some(path) = self.signal.as_ref()
            && let Some((when, line)) = crate::binding::read_signal(path, self.after)
        {
            self.after = Some(when);
            self.hover = if self.lines.contains_key(&line) {
                Some((line, now))
            } else {
                None
            };
        }
        self.expire(host, doc, now);
    }

    fn expire(&mut self, host: &Host, doc: u64, now: Instant) {
        if self
            .hover
            .is_some_and(|(_, since)| now.duration_since(since) >= GRACE)
        {
            self.hover = None;
        }
        self.display(host, doc, self.hover.map(|(n, _)| n).or(self.caret));
    }

    pub fn click(&mut self, host: &Host, doc: u64, p: &Value) -> Option<()> {
        if p["revision"].as_u64()? != self.revision {
            alarm(host, crate::tr("preview.stale"));
            return None;
        }
        let line = usize::try_from(p["line"].as_u64()?).ok()?;
        if p["id"].as_str()? != format!("rows-{line}") {
            return None;
        }
        let tables = self.lines.get(&line)?;
        let n = if tables.len() == 1 {
            0
        } else {
            p["item"].as_str()?.strip_prefix("table-")?.parse().ok()?
        };
        let table = tables.get(n)?.clone();
        let req = match Target::new(&table, None) {
            Ok(v) => v,
            Err(e) => {
                alarm(host, &e);
                return None;
            }
        };
        let link = self
            .result
            .get_or_insert_with(|| Arc::new(Link::new(host.clone(), "sql", doc)))
            .clone();
        {
            let mut shown = link.shown();
            if shown.running {
                alarm(host, crate::tr("preview.running"));
                return None;
            }
            shown.running = true;
            shown.title = if req.schema.is_empty() {
                req.name.clone()
            } else {
                format!("{}.{}", req.schema, req.name)
            };
            shown.result = vec![muted(crate::tr("preview.checking"))];
            shown.note.clear();
            link.show_result(&shown);
        }
        link.open_result(false);
        thread::spawn(move || {
            let data = session::preview_records(&req, &link.host, None);
            let mut shown = link.shown();
            let (node, note) = data.unwrap_or_else(|e| (error(&e), String::new()));
            shown.result = vec![node];
            shown.note = note;
            shown.running = false;
            link.show_result(&shown);
        });
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (Document, Host) {
        let host = Host::new(std::io::sink(), crate::catalog());
        let mut doc = Document::default();
        doc.annotate(&host, 7, &json!({"revision":1,
            "text":"SELECT id\nFROM orders\nJOIN users ON true JOIN items ON true\n-- from ignored"}));
        (doc, host)
    }

    fn caret(line: usize) -> Value {
        let pos = json!({"line":line,"column":1});
        json!({"revision":1,"selections":[{"start":pos,"end":pos}]})
    }

    #[test]
    fn only_the_active_table_line_has_an_action() {
        let (mut doc, host) = fixture();
        assert_eq!(doc.visible, None);
        doc.selection(&host, 7, &caret(2));
        assert_eq!(doc.visible, Some(2));
        doc.selection(&host, 7, &caret(3));
        assert_eq!(doc.visible, Some(3));
        assert_eq!(doc.lines[&3].len(), 2);
        doc.selection(&host, 7, &caret(4));
        assert_eq!(doc.visible, None);
        let mut range = caret(2);
        range["selections"][0]["end"]["line"] = json!(3);
        doc.selection(&host, 7, &range);
        assert_eq!(doc.visible, None);
    }

    #[test]
    fn pointer_temporarily_overrides_caret_and_resets_on_edit_or_blur() {
        let (mut doc, host) = fixture();
        let now = Instant::now();
        doc.selection(&host, 7, &caret(2));
        doc.hover = Some((3, now));
        doc.expire(&host, 7, now + Duration::from_secs(1));
        assert_eq!(doc.visible, Some(3));
        doc.expire(&host, 7, now + GRACE);
        assert_eq!(doc.visible, Some(2));
        doc.hide(&host, 7);
        assert_eq!(doc.visible, None);
        doc.selection(&host, 7, &caret(3));
        doc.annotate(&host, 7, &json!({"revision":2,"text":"select 1"}));
        assert_eq!(doc.visible, None);
        doc.selection(&host, 7, &caret(3));
        assert_eq!(doc.visible, None);
    }
}
