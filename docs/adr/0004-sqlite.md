# 4. SQLite for sessions and notes

Status: accepted.

Decision: one database file, messages and events stored as JSON rows.

Consequences: simple and portable. No schema versioning yet, which must be added
before the first incompatible change.
