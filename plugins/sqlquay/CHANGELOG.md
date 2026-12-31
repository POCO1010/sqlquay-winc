# Changelog

## 0.2.0

- Save, remember, restore and switch MySQL, MariaDB and PostgreSQL connections alongside existing SelectDB profiles.
- Inspect schemas on hover and request bounded samples from the editor or Structure page. Source database samples require a single scan of at most 100,000 estimated rows.
- Keep PostgreSQL URL password parameters out of reconnect text.

## 0.1.2

- Resume previews after a successful manual connection to a saved SelectDB profile. Explain recovery in timeout and pause messages. Never retry the failed request.
- On Linux, coordinate previews across users with an abstract Unix socket instead of a persistent lock file in /tmp.

## 0.1.1

- Reuse authorized credentials in memory per connection and process. Do not prompt again on automatic previews after a refusal.

- Show one inline preview action on the hovered table or caret line rather than labeling every table in a file.

## 0.1.0

- Introduce SQLQuay for Winc with a separate plugin ID, profile store, OS credential service and result tabs.
- Support SelectDB over the MySQL text protocol, including servers without prepared statements.
- Add connection switching, SQL hover and explicit table previews with scan checks.
- Retain the upstream SQLite, PostgreSQL, MySQL and MariaDB readers. Remove automatic environment-file discovery.
