-- 0002_usage_and_limits.sql
-- The limit policy a caller key is bound to, and an index for usage lookups by request.
-- A side table rather than a new column, so the file stays safe to replay.
-- Every statement is safe to replay.

CREATE TABLE IF NOT EXISTS api_key_limits (
  api_key_id TEXT PRIMARY KEY,
  policy     TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS usage_events_request ON usage_events (request_id);
