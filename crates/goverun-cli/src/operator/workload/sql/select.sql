DO $$ BEGIN IF NOT EXISTS (SELECT FROM pg_class WHERE oid='{tab}'::regclass AND relrowsecurity AND relforcerowsecurity AND EXISTS
(SELECT FROM pg_policy WHERE polrelid=pg_class.oid AND polpermissive)) THEN RAISE EXCEPTION 'canonical row policy required'; END IF; END $$;
GRANT SELECT ({columns}) ON {tab} TO "{login}";
CREATE POLICY rootcx_native_request ON {tab} AS RESTRICTIVE TO "{login}" USING
((SELECT pooled.live()) AND {scope})
WITH CHECK ((SELECT pooled.live()) AND {scope});
