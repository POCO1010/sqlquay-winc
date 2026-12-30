mod annotations;
mod binding;
mod db;
mod direct_preview;
mod form;
mod hover;
mod link;
mod mysql;
mod output;
mod page;
mod postgres;
mod profile;
mod secret_storage;
mod selectdb;
mod server;
mod session;
mod sql_table;
mod sqlite;
mod tls;

use std::sync::LazyLock;
use winc_plugin::Messages;

// Page handlers use the host locale; worker threads and the standalone SQL
// language server use the same catalogs without carrying a window handle.
static TEXT: LazyLock<Messages> = LazyLock::new(catalog);
fn tr(key: &'static str) -> &'static str {
    TEXT.text(key)
}
fn catalog() -> Messages {
    Messages::new(
        &[
            ("en-US", include_str!("../locales/en-US.json")),
            ("zh-CN", include_str!("../locales/zh-CN.json")),
        ],
        page::fault_key,
    )
}
fn locale(tag: &str) {
    TEXT.select(if tag.to_ascii_lowercase().starts_with("zh") {
        "zh-CN"
    } else {
        "en-US"
    });
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--sql-hover") {
        hover::serve();
    } else {
        winc_plugin::serve(catalog(), page::Plugin::default());
    }
    secret_storage::clear();
}
