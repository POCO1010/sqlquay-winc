//! Winc SQL decorations. Scanning/typing never requests metadata or data.
use crate::{
    direct_preview::Target,
    link::{Link, alarm, error, muted},
    session,
    sql_table::{self, Table},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc, thread};
use winc_plugin::Host;

#[derive(Default)]
pub struct Document {
    revision: u64,
    text: String,
    lines: BTreeMap<usize, Vec<Table>>,
    pub result: Option<Arc<Link>>,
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
        let mut items = Vec::new();
        for (line, refs) in &self.lines {
            let mut item = json!({"line":line,"id":format!("rows-{line}"),
                "text":crate::tr("preview.action"),"color":"accent",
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
            shown.title = format!("{}.{}", req.schema, table.table);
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
