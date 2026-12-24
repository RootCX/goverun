GRANT UPDATE ({columns}) ON {tab} TO "{login}";
CREATE TRIGGER rootcx_native_columns BEFORE UPDATE ON {tab} FOR EACH ROW EXECUTE FUNCTION pooled.check_columns();
CREATE CONSTRAINT TRIGGER rootcx_native_effect AFTER UPDATE ON {tab} DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION pooled.check_effect();
