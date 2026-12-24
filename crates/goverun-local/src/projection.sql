DO $$ BEGIN IF NOT EXISTS (
  SELECT FROM pg_class WHERE oid='{table}'::regclass AND relrowsecurity AND relforcerowsecurity AND EXISTS
    (SELECT FROM pg_policy WHERE polrelid=pg_class.oid AND polpermissive)
) THEN RAISE EXCEPTION 'Core row policies missing'; END IF; END $$;
DROP POLICY IF EXISTS goverun_ticket ON {table};
CREATE POLICY goverun_ticket ON {table} AS RESTRICTIVE TO {role}
  USING ((SELECT pooled.live()) AND (SELECT pooled.target()) IS NULL)
  WITH CHECK ((SELECT pooled.live()) AND (SELECT pooled.target()) IS NULL);
GRANT SELECT ({selected}) ON {table} TO {role};
