//! Local generic password item, scoped to one exact SelectDB identity.
use crate::server::Server;
use keyring::{Entry, Error};
use serde_json::json;

const SERVICE: &str = "io.github.poco1010.sqlquay-winc.selectdb";

fn entry(id: &str) -> Result<Entry, &'static str> {
    Entry::new(SERVICE, id).map_err(|_| crate::tr("secret.unavailable"))
}

pub fn account(server: &Server) -> Option<String> {
    if !server.selectdb() {
        return None;
    }
    let (_, host, port, user, db) = server.parts();
    if db.is_empty() || user.is_empty() {
        return None;
    }
    let tls = match server.tls().ok()? {
        crate::server::Tls::Off => "disable",
        crate::server::Tls::Prefer => "prefer",
        crate::server::Tls::Require => "require",
        crate::server::Tls::Verify => "verify-full",
    };
    Some(json!([host, port, user, db, tls]).to_string())
}

pub fn store(id: &str, password: &str) -> Result<(), &'static str> {
    entry(id)?
        .set_secret(password.as_bytes())
        .map_err(|_| crate::tr("secret.save"))
}

pub fn remove(id: &str) -> Result<(), &'static str> {
    match entry(id)?.delete_credential() {
        Ok(()) => Ok(()),
        Err(Error::NoEntry) => Ok(()),
        Err(_) => Err(crate::tr("secret.remove")),
    }
}

pub fn apply(server: Server, id: &str) -> Result<Server, &'static str> {
    if server.has_password() || account(&server).as_deref() != Some(id) {
        return Ok(server);
    }
    let mut bytes = entry(id)?
        .get_secret()
        .map_err(|_| crate::tr("secret.read"))?;
    let result = match std::str::from_utf8(&bytes) {
        Ok(p) if !p.is_empty() => Ok(server.with_password(p)),
        _ => Err(crate::tr("secret.invalid")),
    };
    bytes.fill(0);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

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
            assert!(!apply(other, &id).unwrap().has_password());
        }
        assert!(
            apply(s.with_password("fixture"), &id)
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
