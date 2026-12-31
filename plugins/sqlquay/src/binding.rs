//! Winc runs SQL hover in another process. An empty, locked lease associates
//! an open document with its window's connection; no paths or credentials in it.
use crate::{profile, secret_storage, server::Server};
use std::{
    collections::{HashMap, hash_map::DefaultHasher},
    fs::{self, File},
    hash::{Hash, Hasher},
    io,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};
use url::Url;

fn key(value: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

fn identity(s: &Server) -> Option<u64> {
    secret_storage::account(s).map(key)
}

fn folder() -> io::Result<PathBuf> {
    Ok(profile::path()?.with_file_name("bindings"))
}

struct Lease(PathBuf, File);
impl Drop for Lease {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        let _ = self.1.unlock();
    }
}

fn own(doc: u64, target: Option<u64>) -> io::Result<Lease> {
    let dir = folder()?;
    fs::create_dir_all(&dir)?;
    let file = dir.join(format!(
        "{doc:016x}.{}.{:016x}",
        std::process::id(),
        target.unwrap_or(0)
    ));
    let handle = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&file)?;
    handle.try_lock()?;
    Ok(Lease(file, handle))
}

#[derive(Default)]
struct Window {
    selected: Option<u64>,
    owners: Vec<(u64, Option<u64>)>,
    documents: HashMap<u64, (u64, Option<Lease>)>,
}
static WINDOW: LazyLock<Mutex<Window>> = LazyLock::new(|| {
    Mutex::new(Window {
        selected: profile::load()
            .ok()
            .and_then(|book| identity(&book.selected()?.0)),
        ..Default::default()
    })
});

impl Window {
    fn change(&mut self, next: Option<u64>) {
        if self.selected == next {
            return;
        }
        self.selected = next;
        for (doc, lease) in self.documents.values_mut() {
            *lease = own(*doc, next).ok();
        }
    }

    fn attach(&mut self, tab: u64, id: Option<u64>) {
        self.owners.retain(|(t, _)| *t != tab);
        self.owners.push((tab, id));
        self.change(id);
    }

    fn release(&mut self, tab: u64, disconnect: bool) {
        let was_current = self.owners.last().is_some_and(|(t, _)| *t == tab);
        self.owners.retain(|(t, _)| *t != tab);
        if was_current && (!self.owners.is_empty() || disconnect) {
            self.change(self.owners.last().and_then(|(_, id)| *id));
        }
    }

    fn selected_index(&self, book: &profile::Book) -> Option<usize> {
        let id = self.selected?;
        let mut indices = book
            .entries
            .iter()
            .enumerate()
            .filter(|(_, (s, _))| identity(s) == Some(id));
        let (index, _) = indices.next()?;
        indices.next().is_none().then_some(index)
    }
}

pub fn selected_index(book: &profile::Book) -> Option<usize> {
    WINDOW.lock().unwrap().selected_index(book)
}

pub fn attach(tab: u64, server: &Server) {
    WINDOW.lock().unwrap().attach(tab, identity(server));
}
pub fn release(tab: u64, disconnect: bool) {
    WINDOW.lock().unwrap().release(tab, disconnect);
}
pub fn activate(tab: u64) {
    let mut w = WINDOW.lock().unwrap();
    if let Some((_, id)) = w.owners.iter().copied().find(|(t, _)| *t == tab) {
        w.attach(tab, id);
    }
}
pub fn opened(id: u64, path: &Path) {
    if !path.is_absolute() {
        return;
    }
    let doc = key(path);
    let mut w = WINDOW.lock().unwrap();
    w.documents.remove(&id);
    let lease = own(doc, w.selected).ok();
    w.documents.insert(id, (doc, lease));
}
pub fn closed(id: u64) {
    if let Some((doc, _)) = WINDOW.lock().unwrap().documents.remove(&id)
        && let Ok(dir) = folder()
    {
        let _ = fs::remove_file(dir.join(format!("hover-{doc:016x}")));
    }
}
// The language server and Winc's document handler are separate processes.
// Signal only a line number, never SQL, a connection, or a preview request.
pub fn signal_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    Some(folder().ok()?.join(format!("hover-{:016x}", key(path))))
}

pub fn signal(uri: &str, line: usize) -> io::Result<()> {
    use std::io::Write;
    let Some(path) = Url::parse(uri)
        .ok()
        .and_then(|u| u.to_file_path().ok())
        .and_then(|p| signal_path(&p))
    else {
        return Ok(());
    };
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut f = File::options().create_new(true).write(true).open(&temp)?;
    let result = f
        .write_all(&(line as u64).to_le_bytes())
        .and_then(|_| fs::rename(&temp, &path));
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

pub fn read_signal(
    path: &Path,
    after: Option<std::time::SystemTime>,
) -> Option<(std::time::SystemTime, usize)> {
    use std::io::Read;
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() != 8 {
        return None;
    }
    let when = meta.modified().ok()?;
    if after.is_some_and(|t| t >= when) {
        return None;
    }
    let mut buf = [0u8; 8];
    File::open(path).ok()?.read_exact(&mut buf).ok()?;
    Some((when, u64::from_le_bytes(buf) as usize))
}

fn for_file(path: &Path) -> Result<u64, String> {
    let prefix = format!("{:016x}.", key(path));
    let mut active = None;
    let dir = folder().map_err(|_| crate::tr("binding.path"))?;
    for item in fs::read_dir(dir)
        .map_err(|_| crate::tr("binding.open"))?
        .flatten()
    {
        let name = item.file_name();
        let Some(name) = name.to_str().filter(|n| n.starts_with(&prefix)) else {
            continue;
        };
        if !item.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let Ok(f) = File::open(item.path()) else {
            continue;
        };
        if !matches!(f.try_lock(), Err(fs::TryLockError::WouldBlock)) {
            continue;
        }
        let selected = name
            .rsplit('.')
            .next()
            .and_then(|id| u64::from_str_radix(id, 16).ok());
        if active.is_some() && active != selected {
            return Err(crate::tr("binding.conflict").into());
        }
        active = selected;
    }
    active
        .filter(|id| *id != 0)
        .ok_or_else(|| crate::tr("binding.select").into())
}

pub fn selected(uri: Option<&str>) -> Result<Server, String> {
    let id = if let Some(uri) = uri {
        let path = Url::parse(uri)
            .ok()
            .and_then(|u| u.to_file_path().ok())
            .ok_or(crate::tr("binding.local"))?;
        for_file(&path)?
    } else {
        WINDOW
            .lock()
            .unwrap()
            .selected
            .ok_or(crate::tr("binding.select"))?
    };
    let book = profile::load()?;
    let mut matches = book
        .entries
        .into_iter()
        .filter(|(s, _)| identity(s) == Some(id));
    let Some((s, true)) = matches.next() else {
        return Err(crate::tr("binding.remember").into());
    };
    if matches.next().is_some() {
        return Err(crate::tr("binding.duplicate").into());
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn window_keeps_its_choice_when_other_windows_change_the_default() {
        let a = Server::parse("mysql://user@sample.selectdbfe.rds.aliyuncs.com:9030/a").unwrap();
        let b = Server::parse("mysql://user@sample.selectdbfe.rds.aliyuncs.com:9030/b").unwrap();
        let mut history = profile::Book::default();
        history.entries = vec![(a.clone(), true), (b.clone(), true)];
        history.last = Some(1);
        let mut window = Window::default();
        window.attach(10, identity(&a));
        assert_eq!(window.selected_index(&history), Some(0));
        window.attach(20, identity(&a));
        window.release(20, true);
        assert_eq!(window.selected_index(&history), Some(0));
        window.attach(20, identity(&b));
        window.release(10, true);
        assert_eq!(window.selected_index(&history), Some(1));
        window.release(20, false);
        assert_eq!(window.selected_index(&history), Some(1));
        window.attach(10, identity(&b));
        window.release(10, true);
        assert_eq!(window.selected_index(&history), None);
    }
}
