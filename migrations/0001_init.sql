-- 0001_init.sql
-- KalGateway control-plane schema. Applied by kalgateway-store; tracked in meta.schema_version.
-- Every statement is safe to replay.

CREATE TABLE IF NOT EXISTS meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

INSERT INTO meta (key, value) VALUES ('schema_version', '0') ON CONFLICT (key) DO NOTHING;
INSERT INTO meta (key, value) VALUES ('revision', '0') ON CONFLICT (key) DO NOTHING;

-- Every resource kind lives here; spec is a JSON document validated per kind in kalgateway-core.
-- Secrets never appear in this table.
CREATE TABLE IF NOT EXISTS resources (
  id         TEXT PRIMARY KEY,
  kind       TEXT NOT NULL,
  name       TEXT NOT NULL,
  spec       TEXT NOT NULL,
  revision   INTEGER NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  deleted_at TEXT
);

CREATE UNIQUE INDEX IF NOT EXISTS resources_kind_name
  ON resources (kind, name) WHERE deleted_at IS NULL;

-- Drives hot reload and audit history. Every write bumps the revision.
CREATE TABLE IF NOT EXISTS changelog (
  revision    INTEGER PRIMARY KEY,
  resource_id TEXT NOT NULL,
  kind        TEXT NOT NULL,
  op          TEXT NOT NULL,
  actor       TEXT NOT NULL,
  at          TEXT NOT NULL
);

-- Caller credentials: only the SHA-256 hash of the key is stored.
CREATE TABLE IF NOT EXISTS api_keys (
  id             TEXT PRIMARY KEY,
  name           TEXT NOT NULL,
  key_hash       TEXT NOT NULL UNIQUE,
  key_prefix     TEXT NOT NULL,
  allowed_models TEXT NOT NULL,
  expires_at     TEXT,
  rotated_at     TEXT,
  revoked_at     TEXT,
  created_at     TEXT NOT NULL
);

-- Upstream credentials, sealed with AES-256-GCM under the master key.
CREATE TABLE IF NOT EXISTS provider_keys (
  name       TEXT PRIMARY KEY,
  ciphertext TEXT NOT NULL,
  kek_id     TEXT NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL
);

-- Append-only usage and cost events, flushed in batches off the request path.
CREATE TABLE IF NOT EXISTS usage_events (
  id             TEXT PRIMARY KEY,
  at             TEXT NOT NULL,
  request_id     TEXT NOT NULL,
  api_key_id     TEXT,
  model_id       TEXT,
  provider       TEXT,
  upstream_model TEXT,
  input_tokens   INTEGER,
  output_tokens  INTEGER,
  cached_tokens  INTEGER,
  cost_micros    INTEGER,
  status         TEXT NOT NULL,
  latency_ms     INTEGER,
  error          TEXT
);

CREATE INDEX IF NOT EXISTS usage_events_at ON usage_events (at);
