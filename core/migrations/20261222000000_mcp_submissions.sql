-- Held by Core across the human decision, never supplied by the reviewer.
ALTER TABLE rootcx_system.mcp_writes ADD COLUMN delegation jsonb
    CHECK (delegation IS NULL OR (source_record IS NOT NULL AND jsonb_typeof(delegation) = 'object'));
