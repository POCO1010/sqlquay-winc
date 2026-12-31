//! SQL-only LSP, using full-document sync and the default LSP UTF-16 positions.
use crate::{
    direct_preview::{self, Target},
    sql_table,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io,
    time::{Duration, Instant},
};
use winc_plugin::wire;

fn at(text: &str, pos: &Value) -> Option<usize> {
    let row = pos["line"].as_u64()? as usize;
    let mut col = pos["character"].as_u64()? as usize;
    let mut lines = text.split_inclusive('\n');
    let start: usize = lines.by_ref().take(row).map(str::len).sum();
    let line = lines.next()?;
    for (i, c) in line.char_indices() {
        if col == 0 {
            return Some(start + i);
        }
        col = col.checked_sub(c.len_utf16())?;
    }
    (col == 0).then_some(start + line.len())
}

// Winc flattens Markdown tables into proportional text. A fenced SQL block
// preserves column positions and picks up the user's own syntax palette.
fn describe(req: &Value, response: &Value) -> Result<String, String> {
    const LIMIT: usize = 50;
    const WIDTH: usize = 78;
    let fields = response["fields"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or(crate::tr("schema.empty"))?;
    let total = response["total"].as_u64().unwrap_or(fields.len() as u64) as usize;
    let title = format!(
        "{}.{}",
        req["db"].as_str().unwrap_or_default(),
        req["table"].as_str().unwrap_or_default()
    );
    let count = if total > LIMIT {
        crate::TEXT.format(
            "hover.truncated",
            &[("total", &total.to_string()), ("LIMIT", &LIMIT.to_string())],
        )
    } else {
        crate::TEXT.format("hover.count", &[("total", &total.to_string())])
    };
    let rows: Vec<_> = fields
        .iter()
        .take(LIMIT)
        .map(|f| {
            let cell = |i: usize| {
                f[i].as_str()
                    .unwrap_or_default()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            (
                cell(0),
                cell(1).to_ascii_uppercase().replace(", ", ","),
                cell(2),
            )
        })
        .collect();
    let names = rows
        .iter()
        .map(|r| r.0.len())
        .filter(|&n| n <= 34)
        .max()
        .unwrap_or(16);
    let types = rows
        .iter()
        .map(|r| r.1.len())
        .filter(|&n| n <= 20)
        .max()
        .unwrap_or(12);
    let mut lines = vec![
        format!("\x60{title}\x60　·　{count}"),
        String::new(),
        "---".into(),
        String::new(),
        "\x60\x60\x60sql".into(),
    ];
    for (name, kind, note) in rows {
        // A single unusually wide column must not stretch every other row.
        let prefix = format!("{name:names$}   {kind}");
        let indent = (names + 3 + types + 3).max(prefix.len() + 3);
        if note.is_empty() {
            lines.push(prefix.trim_end().to_owned());
            continue;
        }
        let mut line = if indent + 19 <= WIDTH {
            format!("{prefix:indent$}-- ")
        } else {
            lines.push(prefix);
            "    -- ".to_owned()
        };
        let pad = line.len() - 3;
        let room = WIDTH - line.len();
        let mut rest = note.as_str();
        while !rest.is_empty() {
            let mut width = 0;
            let mut split = None;
            let mut end = rest.len();
            for (i, ch) in rest.char_indices() {
                width += if ch.is_ascii() { 1 } else { 2 };
                if width > room {
                    end = split.unwrap_or(i);
                    break;
                }
                if width >= room / 2 && matches!(ch, '，' | '、' | '；' | '。' | ' ' | ',' | ';')
                {
                    split = Some(i + ch.len_utf8());
                }
            }
            line.push_str(rest[..end].trim_end());
            lines.push(line);
            rest = rest[end..].trim_start();
            line = format!("{:pad$}-- ", "");
        }
    }
    lines.push("\x60\x60\x60".into());
    Ok(lines.join("\n"))
}

#[derive(Default)]
struct Service {
    docs: HashMap<String, String>,
    pointed: Option<(String, usize)>,
    cache: HashMap<String, (Instant, String)>,
}
impl Service {
    fn hover(&mut self, uri: &str, p: &Value) -> Option<Value> {
        let text = self.docs.get(uri)?;
        let cursor = at(text, &p["position"])?;
        let line = usize::try_from(p["position"]["line"].as_u64()?)
            .ok()?
            .checked_add(1)?;
        let hit = sql_table::tables(text)
            .into_iter()
            .find(|(a, b, _)| *a <= cursor && cursor < *b);
        // Winc asks about words, not pixel motion. Passing over an alias on the
        // same line should leave enough time to reach the clickable text.
        if let Some((old_uri, old_line)) = &self.pointed
            && (old_uri != uri || *old_line != line)
        {
            let _ = crate::binding::signal(old_uri, 0);
            self.pointed = None;
        }
        let (_, _, table) = hit?;
        let _ = crate::binding::signal(uri, line);
        self.pointed = Some((uri.to_owned(), line));
        let tip = Target::new(&table, Some(uri)).and_then(|req| {
            let key = req.key.clone();
            if let Some((when, msg)) = self.cache.get(&key)
                && when.elapsed() < Duration::from_secs(120)
            {
                return Ok(msg.clone());
            }
            let result = direct_preview::fetch(&req, false, None)?;
            let tip = describe(&json!({"db":result["schema"],"table":req.name}), &result)?;
            if self.cache.len() >= 128 {
                self.cache.clear();
            }
            self.cache.insert(key, (Instant::now(), tip.clone()));
            Ok(tip)
        });
        let (kind, value) = match tip {
            Ok(card) => ("markdown", card),
            Err(message) => ("plaintext", message),
        };
        Some(json!({"contents":{"kind":kind,"value":value}}))
    }
}

pub fn serve() {
    let mut state = Service::default();
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    while let Some(msg) = wire::read(&mut input) {
        let p = &msg["params"];
        let doc = &p["textDocument"];
        let uri = doc["uri"].as_str().unwrap_or("");
        let result = match msg["method"].as_str().unwrap_or("") {
            "initialize" => {
                crate::locale(p["locale"].as_str().unwrap_or("zh-CN"));
                json!({"capabilities":{"textDocumentSync":{"openClose":true,"change":1},
                "hoverProvider":true,"positionEncoding":"utf-16"},"serverInfo":{"name":"SQLQuay for Winc"}})
            }
            "textDocument/didOpen" => {
                if uri.starts_with("file:")
                    && let Some(s) = doc["text"].as_str()
                {
                    state.docs.insert(uri.to_owned(), s.to_owned());
                }
                continue;
            }
            "textDocument/didChange" => {
                if let Some(s) = state.docs.get_mut(uri)
                    && let Some(changes) = p["contentChanges"].as_array()
                {
                    for change in changes {
                        let Some(insert) = change["text"].as_str() else {
                            s.clear();
                            break;
                        };
                        if change["range"].is_null() {
                            *s = insert.to_owned();
                            continue;
                        }
                        let r = &change["range"];
                        match (at(s, &r["start"]), at(s, &r["end"])) {
                            (Some(a), Some(b)) if a <= b => s.replace_range(a..b, insert),
                            _ => {
                                s.clear();
                                break;
                            }
                        }
                    }
                }
                continue;
            }
            "textDocument/didClose" => {
                state.docs.remove(uri);
                if state.pointed.as_ref().is_some_and(|(doc, _)| doc == uri) {
                    state.pointed = None;
                }
                continue;
            }
            "textDocument/hover" => state.hover(uri, p).unwrap_or(Value::Null),
            "shutdown" => Value::Null,
            "exit" => break,
            _ if msg.get("id").is_none() => continue,
            _ => {
                let _ = wire::write(
                    &mut out,
                    &json!({"jsonrpc":"2.0","id":msg["id"],
                    "error":{"code":-32601,"message":"Unknown method"}}),
                );
                continue;
            }
        };
        if wire::write(
            &mut out,
            &json!({"jsonrpc":"2.0","id":msg["id"],"result":result}),
        )
        .is_err()
        {
            break;
        }
    }
}
