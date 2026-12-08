CREATE TABLE IF NOT EXISTS vaults (
    vault_id TEXT PRIMARY KEY,
    auth_hash TEXT NOT NULL,
    rev INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    blob TEXT NOT NULL
);
