//! Local generic password item, scoped to one exact connection identity.
use crate::server::Server;
use keyring::{Entry, Error};
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};
use zeroize::Zeroizing;

// The main plugin and SQL language server have separate address spaces.
// Do not send passwords over the document binding channel.
struct Cached {
    revision: u64,
    secret: Result<Zeroizing<Vec<u8>>, &'static str>,
}

static SESSION: LazyLock<Mutex<HashMap<String, Cached>>> = LazyLock::new(Mutex::default);

pub fn clear() {
    SESSION.lock().unwrap().clear();
}

// A different plugin window may have rotated or removed a credential.
// Never block the event loop while another request waits for OS approval.
pub fn prune(entries: &[(Server, bool)], versions: &[u64]) {
    let Ok(mut cache) = SESSION.try_lock() else {
        return;
    };
    cache.retain(|id, cached| {
        entries.iter().zip(versions).any(|((s, saved), version)| {
            *saved && *version == cached.revision && account(s).as_ref() == Some(id)
        })
    });
}

const SERVICE: &str = "io.github.poco1010.sqlquay-winc.selectdb";

fn entry(id: &str) -> Result<Entry, &'static str> {
    Entry::new(SERVICE, id).map_err(|_| crate::tr("secret.unavailable"))
}

pub fn account(server: &Server) -> Option<String> {
    let (_, host, port, user, db) = server.parts();
    if db.is_empty() || user.is_empty() || server.session_options() {
        return None;
    }
    let tls = match server.tls().ok()? {
        crate::server::Tls::Off => "disable",
        crate::server::Tls::Prefer => "prefer",
        crate::server::Tls::Require => "require",
        crate::server::Tls::Verify => "verify-full",
    };
    // Keep the original SelectDB account string so no password migration is needed.
    let id = if server.selectdb() {
        json!([host, port, user, db, tls])
    } else {
        json!([server.engine(), host, port, user, db, tls])
    };
    Some(id.to_string())
}

pub fn store(id: &str, password: &str, revision: u64) -> Result<(), &'static str> {
    let mut cache = SESSION.lock().unwrap();
    entry(id)?
        .set_secret(password.as_bytes())
        .map_err(|_| crate::tr("secret.save"))?;
    cache.insert(
        id.to_owned(),
        Cached {
            revision,
            secret: Ok(Zeroizing::new(password.as_bytes().to_vec())),
        },
    );
    Ok(())
}

pub fn remove(id: &str) -> Result<(), &'static str> {
    let mut cache = SESSION.lock().unwrap();
    match entry(id)?.delete_credential() {
        Ok(()) | Err(Error::NoEntry) => {
            cache.remove(id);
            Ok(())
        }
        Err(_) => Err(crate::tr("secret.remove")),
    }
}

pub fn apply(server: Server, id: &str, revision: u64, retry: bool) -> Result<Server, &'static str> {
    apply_with(server, id, revision, retry, || {
        entry(id)?
            .get_secret()
            .map_err(|_| crate::tr("secret.read"))
    })
}

fn apply_with(
    server: Server,
    id: &str,
    revision: u64,
    retry: bool,
    read: impl FnOnce() -> Result<Vec<u8>, &'static str>,
) -> Result<Server, &'static str> {
    if server.has_password() || account(&server).as_deref() != Some(id) {
        return Ok(server);
    }
    // Single flight: concurrent requests share either the grant or the refusal.
    // Only an explicit Connect action may retry a refused read.
    let mut cache = SESSION.lock().unwrap();
    if cache
        .get(id)
        .is_none_or(|old| old.revision != revision || (retry && old.secret.is_err()))
    {
        let secret = read().map(Zeroizing::new).and_then(|bytes| {
            if bytes.is_empty() || std::str::from_utf8(&bytes).is_err() {
                Err(crate::tr("secret.invalid"))
            } else {
                Ok(bytes)
            }
        });
        cache.insert(id.to_owned(), Cached { revision, secret });
    }
    let secret = cache[id].secret.as_ref().map_err(|e| *e)?;
    let password = std::str::from_utf8(secret).map_err(|_| crate::tr("secret.invalid"))?;
    Ok(server.with_password(password))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_previews_read_the_keyring_once() {
        let server =
            Server::parse("mysql://preview@sample.selectdbfe.rds.aliyuncs.com:9030/test").unwrap();
        let id = account(&server).unwrap();
        let mut reads = 0;
        for _ in 0..10 {
            assert!(
                apply_with(server.clone(), &id, 0, false, || {
                    reads += 1;
                    Ok(b"synthetic".to_vec())
                })
                .unwrap()
                .has_password()
            );
        }
        assert_eq!(reads, 1);
    }

    #[test]
    fn rejected_grant_is_not_requested_by_every_hover() {
        let s =
            Server::parse("mysql://denied@sample.selectdbfe.rds.aliyuncs.com:9030/test").unwrap();
        let id = account(&s).unwrap();
        assert!(apply_with(s.clone(), &id, 1, false, || Err("denied")).is_err());
        assert!(apply_with(s.clone(), &id, 1, false, || panic!("duplicate grant")).is_err());
        assert!(
            apply_with(s.clone(), &id, 1, true, || Ok(b"new".to_vec()))
                .unwrap()
                .has_password()
        );
        assert!(
            apply_with(s.clone(), &id, 1, true, || panic!("cached"))
                .unwrap()
                .has_password()
        );
        assert!(apply_with(s.clone(), &id, 2, false, || Err("rotated")).is_err());
        SESSION.lock().unwrap().remove(&id);
        assert!(
            apply_with(s, &id, 2, false, || Ok(b"new".to_vec()))
                .unwrap()
                .has_password()
        );
    }

    #[test]
    fn simultaneous_previews_share_one_prompt() {
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let s = Server::parse("mysql://concurrent@sample.selectdbfe.rds.aliyuncs.com:9030/test")
            .unwrap();
        let id = account(&s).unwrap();
        std::thread::scope(|scope| {
            for _ in 0..6 {
                scope.spawn(|| {
                    assert!(
                        apply_with(s.clone(), &id, 1, false, || {
                            reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            Ok(b"fake".to_vec())
                        })
                        .unwrap()
                        .has_password()
                    )
                });
            }
        });
        assert_eq!(reads.into_inner(), 1);
    }

    #[test]
    fn exact_identity_only() {
        let s =
            Server::parse("mysql://demo@sample.selectdbfe.rds.aliyuncs.com:9030/example").unwrap();
        let id = account(&s).unwrap();
        assert_eq!(account(&s.clone().with_password("fixture")).unwrap(), id);
        for addr in [
            "mysql://demo@other.selectdbfe.rds.aliyuncs.com:9030/example",
            "mysql://demo@sample.selectdbfe.rds.aliyuncs.com:9031/example",
            "mysql://else@sample.selectdbfe.rds.aliyuncs.com:9030/example",
            "mysql://demo@sample.selectdbfe.rds.aliyuncs.com:9030/other",
            "mysql://demo@sample.selectdbfe.rds.aliyuncs.com:9030/example?sslmode=disable",
            "mysql://demo@localhost:9030/example",
        ] {
            let other = Server::parse(addr).unwrap();
            assert_ne!(account(&other).as_ref(), Some(&id));
            assert!(!apply(other, &id, 0, false).unwrap().has_password());
        }
        assert!(
            apply(s.with_password("fixture"), &id, 0, false)
                .unwrap()
                .has_password()
        );
    }

    #[test]
    fn mock_store_lifecycle() {
        let entry = Entry::new_with_credential(Box::new(keyring::mock::MockCredential::default()));
        entry.set_secret(b"fixture").unwrap();
        assert!(entry.get_secret().is_ok_and(|v| v == b"fixture"));
        entry.set_secret(b"changed").unwrap();
        assert!(entry.get_secret().is_ok_and(|v| v == b"changed"));
        entry.delete_credential().unwrap();
        assert!(matches!(entry.get_secret(), Err(Error::NoEntry)));
    }

    #[test]
    #[ignore = "requires an interactive OS credential store"]
    fn isolated_item_lifecycle() {
        // Synthetic test data only. Never query the plugin service or any user item.
        let service = format!(
            "sqlquay.test.{}.{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let test = Entry::new(&service, "synthetic").unwrap();
        test.set_secret(b"fixture").unwrap();
        let result = (|| -> keyring::Result<bool> {
            let first = test.get_secret()?;
            test.set_secret(b"changed")?;
            Ok(first == b"fixture" && test.get_secret()? == b"changed")
        })();
        test.delete_credential().unwrap();
        assert!(result.unwrap());
        assert!(matches!(test.get_secret(), Err(Error::NoEntry)));
    }
}
