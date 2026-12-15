-- 0003_gateway_access.sql
-- Which MCP servers and A2A agents a caller key may reach.
-- Side tables rather than new columns, so the file stays safe to replay.
-- An empty list for a key means every server, or every agent, of that kind.
-- Every statement is safe to replay.

CREATE TABLE IF NOT EXISTS api_key_mcp_servers (
  api_key_id TEXT NOT NULL,
  server     TEXT NOT NULL,
  PRIMARY KEY (api_key_id, server)
);

CREATE TABLE IF NOT EXISTS api_key_a2a_agents (
  api_key_id TEXT NOT NULL,
  agent      TEXT NOT NULL,
  PRIMARY KEY (api_key_id, agent)
);
