CREATE ROLE :"login" LOGIN PASSWORD :'password' NOSUPERUSER NOBYPASSRLS;
GRANT USAGE ON SCHEMA pooled, rootcx_system, :"app" TO :"login";
GRANT EXECUTE ON FUNCTION pooled.bind(text), pooled.live(),
    rootcx_system.check_access(text), rootcx_system.check_cross_app_access(text),
    rootcx_system.check_publication_access(text), rootcx_system.check_approved_action_access(text) TO :"login";
GRANT SELECT (id, :"ref", :"field", tenant), UPDATE (:"field") ON :"app".:"entity" TO :"login";
CREATE POLICY pooled_live_context ON :"app".:"entity" AS RESTRICTIVE TO :"login"
    USING ((SELECT pooled.live())) WITH CHECK ((SELECT pooled.live()));
