-- 2026-12-18: add global and per-category enterprise log controls.
--
-- Existing installations must receive these rows because system_settings
-- updates are intentionally UPDATE-only in the optimistic PATCH path.
-- Missing rows still have safe runtime defaults, but without this migration
-- the console could not persist changes.

BEGIN;

INSERT INTO system_settings (key, value, category, description)
VALUES
  ('audit.enabled', 'true', 'audit', 'Global switch for persisting and forwarding enterprise logs'),
  (
    'audit.category_settings',
    jsonb_build_object(
      'audit', jsonb_build_object('enabled', true, 'sample_rate', COALESCE((SELECT value FROM system_settings WHERE key = 'audit.sample_rate'), '1.0'::jsonb)),
      'gateway', jsonb_build_object('enabled', true, 'sample_rate', COALESCE((SELECT value FROM system_settings WHERE key = 'audit.sample_rate'), '1.0'::jsonb)),
      'mcp', jsonb_build_object('enabled', true, 'sample_rate', COALESCE((SELECT value FROM system_settings WHERE key = 'audit.sample_rate'), '1.0'::jsonb)),
      'access', jsonb_build_object('enabled', true, 'sample_rate', COALESCE((SELECT value FROM system_settings WHERE key = 'audit.sample_rate'), '1.0'::jsonb)),
      'app', jsonb_build_object('enabled', true, 'sample_rate', COALESCE((SELECT value FROM system_settings WHERE key = 'audit.sample_rate'), '1.0'::jsonb))
    ),
    'audit',
    'Per-log-category enable switches and sampling rates'
  )
ON CONFLICT (key) DO NOTHING;

COMMIT;
