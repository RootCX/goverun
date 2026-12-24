-- A governed effect can point at an existing app row without inserting a
-- synthetic foreign key into an independently owned application schema.
ALTER TABLE rootcx_system.mcp_writes
    ADD COLUMN source_operation text,
    ADD COLUMN source_entity text,
    ADD COLUMN source_record text,
    ADD COLUMN source_version text CHECK (source_version ~ '^[0-9a-f]{64}$'),
    ADD COLUMN effect_entity text,
    ADD CHECK (num_nonnulls(source_operation,source_entity,source_record,source_version,effect_entity) IN (0,5));

-- New request IDs and operation aliases cannot repeat the same approved
-- action. A rejection or expired proposal does not preclude a new request.
CREATE UNIQUE INDEX mcp_one_effect_per_record ON rootcx_system.mcp_writes
    (installation_id, source_entity, source_record, effect_entity)
    WHERE status='created' AND source_record IS NOT NULL;
