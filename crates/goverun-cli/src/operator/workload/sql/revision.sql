GRANT EXECUTE ON FUNCTION rootcx_system.orm_enabled(text),rootcx_system.orm_customer_id(text) TO "{login}";
DO $$ BEGIN
  UPDATE rootcx_system.orm_contracts SET enabled=true WHERE app_id='{app}' AND revision='{revision}';
  IF NOT FOUND THEN RAISE EXCEPTION 'Stale revision'; END IF;
END $$;
