-- Only the request issuer may call this, before freezing the identity on the ticket.
-- No data from application headers or callbacks participates in the association.
CREATE OR REPLACE FUNCTION pooled.provision_profile(
    app text, profile text, request pooled.requests
) RETURNS bigint LANGUAGE plpgsql SET search_path=pg_catalog SET lock_timeout='3s' AS $$
DECLARE
    person record;
    recipe jsonb;
    item record;
    cols text[] := '{}';
    exprs text[] := '{}';
    customer bigint;
    prefix text := 'app:' || app || ':';
BEGIN
    -- Compatible with other first visits. Deploy, import and directory operations
    -- take the exclusive lifecycle lock. Serialize only the same app and subject.
    PERFORM pg_advisory_xact_lock_shared(hashtext(app));
    PERFORM pg_advisory_xact_lock(hashtext(app),hashtext(request.subject::text));

    SELECT r.contract->'tables'->profile->'provision' INTO recipe
    FROM rootcx_system.orm_contracts c JOIN rootcx_system.orm_revisions r ON r.id=c.revision
    JOIN rootcx_system.app_installations i ON i.app_id=c.app_id
    WHERE c.app_id=app AND c.enabled AND c.revision=request.revision
      AND c.profile_table=profile AND i.id=request.installation AND i.active;
    IF jsonb_typeof(recipe) IS DISTINCT FROM 'object' OR request.expires<=clock_timestamp() THEN
        RAISE EXCEPTION 'inactive profile policy' USING ERRCODE='42501';
    END IF;

    SELECT id,email,coalesce(nullif(display_name,''),split_part(email,'@',1)) AS label
      INTO person FROM rootcx_system.users u
     WHERE id=request.subject AND kind='human' AND NOT is_system AND disabled_at IS NULL
       AND NOT EXISTS(SELECT FROM rootcx_system.public_execution_principals WHERE user_id=u.id)
     FOR SHARE;
    IF NOT FOUND OR NOT rootcx_system.has_permission(request.subject,prefix||'invoke')
       OR NOT (rootcx_system.has_permission(request.subject,prefix||profile||'.read.own')
            OR rootcx_system.has_permission(request.subject,prefix||profile||'.read'))
       OR EXISTS(SELECT FROM rootcx_system.orm_profile_holds
                 WHERE app_id=app AND user_id=request.subject) THEN
        RETURN NULL;
    END IF;
    SELECT customer_id INTO customer FROM rootcx_system.orm_identities
     WHERE app_id=app AND user_id=request.subject;
    IF FOUND THEN RETURN customer; END IF;

    -- Identifiers are quoted. Only these server-owned expressions can enter SQL.
    FOR item IN SELECT * FROM jsonb_each_text(recipe) LOOP
        cols := array_append(cols,quote_ident(item.key));
        CASE item.value
            WHEN 'email' THEN exprs := array_append(exprs,'$1');
            WHEN 'displayName' THEN exprs := array_append(exprs,'$2');
            WHEN 'disabled' THEN exprs := array_append(exprs,quote_literal('!'));
            WHEN 'now' THEN exprs := array_append(exprs,'statement_timestamp()');
            WHEN 'false' THEN exprs := array_append(exprs,'false');
            ELSE RAISE EXCEPTION 'unknown profile source' USING ERRCODE='42501';
        END CASE;
    END LOOP;

    PERFORM set_config('rootcx.actor_uid',person.id::text,true),
            set_config('rootcx.request_trace',request.trace::text,true),
            set_config('rootcx.trigger_ref',request.trace::text,true);
    EXECUTE format('INSERT INTO %I.%I %s RETURNING id',app,profile,
        CASE WHEN cardinality(cols)=0 THEN 'DEFAULT VALUES'
             ELSE format('(%s) VALUES (%s)',array_to_string(cols,','),array_to_string(exprs,',')) END)
        INTO STRICT customer USING person.email,person.label;
    INSERT INTO rootcx_system.orm_identities(app_id,user_id,customer_id)
        VALUES(app,person.id,customer);
    IF request.expires<=clock_timestamp()
       OR NOT rootcx_system.has_permission(person.id,prefix||'invoke')
       OR NOT (rootcx_system.has_permission(person.id,prefix||profile||'.read.own')
            OR rootcx_system.has_permission(person.id,prefix||profile||'.read')) THEN
        RAISE EXCEPTION 'profile authorization expired' USING ERRCODE='42501';
    END IF;
    RETURN customer;
EXCEPTION
    -- A collision never means "adopt the existing account". Roll back both writes.
    WHEN integrity_constraint_violation OR data_exception THEN
        RAISE EXCEPTION 'cannot create a new private profile' USING ERRCODE='42501';
END $$;
REVOKE ALL ON FUNCTION pooled.provision_profile(text,text,pooled.requests) FROM PUBLIC;
