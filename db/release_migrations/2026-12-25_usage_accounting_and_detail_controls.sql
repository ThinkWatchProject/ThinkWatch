-- 2026-12-25: keep gateway usage accounting independent from log retention and
-- expose the existing request/MCP body-capture controls in the admin UI.
-- UPDATE-only settings patches need these rows on upgraded installations.

BEGIN;

INSERT INTO system_settings (key, value, category, description)
VALUES
  ('audit.capture_request_bodies', 'true', 'audit', 'Store gateway request bodies in gateway logs'),
  ('audit.capture_response_bodies', 'true', 'audit', 'Store gateway response bodies in gateway logs'),
  ('audit.capture_tool_arguments', 'true', 'audit', 'Store MCP tool arguments in MCP logs'),
  ('audit.capture_tool_results', 'true', 'audit', 'Store MCP tool results in MCP logs')
ON CONFLICT (key) DO NOTHING;

COMMIT;
