-- Convert pre-upgrade empty grants once. A previously literal "*" must never
-- become a wildcard. Leave that category denied until an operator reissues it.
UPDATE api_keys SET allowed_models = CASE
    WHEN json_array_length(allowed_models) = 0 THEN '["*"]'
    ELSE (SELECT json_group_array(value) FROM json_each(allowed_models) WHERE value <> '*')
END WHERE NOT EXISTS (SELECT 1 FROM meta WHERE key = 'explicit_access_v1');

-- Control characters cannot occur in validated names. Mark old literal
-- wildcards while distinguishing empty lists from lists with just that name.
UPDATE api_key_mcp_servers SET server=char(1) WHERE server='*'
AND NOT EXISTS (SELECT 1 FROM meta WHERE key='explicit_access_v1');
UPDATE api_key_a2a_agents SET agent=char(1) WHERE agent='*'
AND NOT EXISTS (SELECT 1 FROM meta WHERE key='explicit_access_v1');
INSERT INTO api_key_mcp_servers(api_key_id,server)
SELECT id, '*' FROM api_keys
WHERE NOT EXISTS (SELECT 1 FROM api_key_mcp_servers WHERE api_key_id=api_keys.id)
AND NOT EXISTS (SELECT 1 FROM meta WHERE key='explicit_access_v1');
INSERT INTO api_key_a2a_agents(api_key_id,agent)
SELECT id, '*' FROM api_keys
WHERE NOT EXISTS (SELECT 1 FROM api_key_a2a_agents WHERE api_key_id=api_keys.id)
AND NOT EXISTS (SELECT 1 FROM meta WHERE key='explicit_access_v1');
DELETE FROM api_key_mcp_servers WHERE server=char(1);
DELETE FROM api_key_a2a_agents WHERE agent=char(1);
UPDATE resources SET spec = json_set(spec, '$.allowed_tools', json(
    CASE WHEN coalesce(json_array_length(spec, '$.allowed_tools'), 0) = 0 THEN '["*"]'
         ELSE (SELECT json_group_array(value) FROM json_each(spec, '$.allowed_tools') WHERE value <> '*')
    END
)) WHERE kind='mcp_server' AND json_valid(spec)
AND NOT EXISTS (SELECT 1 FROM meta WHERE key='explicit_access_v1');
INSERT OR IGNORE INTO meta(key,value) VALUES ('explicit_access_v1','1');

CREATE TABLE IF NOT EXISTS limit_windows (
  caller TEXT NOT NULL, subject TEXT NOT NULL, minute INTEGER NOT NULL,
  requests INTEGER NOT NULL, tokens INTEGER NOT NULL,
  PRIMARY KEY (caller, subject)
);
CREATE INDEX IF NOT EXISTS limit_windows_minute ON limit_windows(minute);
CREATE TABLE IF NOT EXISTS usage_daily (
  day TEXT NOT NULL, caller TEXT NOT NULL, model TEXT NOT NULL, status TEXT NOT NULL,
  requests INTEGER NOT NULL, input_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL,
  cost_micros INTEGER NOT NULL, priced INTEGER NOT NULL, reported INTEGER NOT NULL,
  PRIMARY KEY (day, caller, model, status)
);
