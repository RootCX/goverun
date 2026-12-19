-- Ignore ORM-generated names. Compare checks to canonical expressions
-- reconstructed from the approved labels, never to supplied SQL.
WITH tables AS (
  SELECT c.oid, c.relname FROM pg_class c JOIN pg_namespace n ON c.relnamespace=n.oid
  WHERE n.nspname=$1 AND c.relkind='r'
), keys AS (
  SELECT t.relname || ':' || CASE
    WHEN NOT (i.indisvalid AND i.indisready AND i.indislive AND i.indimmediate)
      OR i.indpred IS NOT NULL OR i.indexprs IS NOT NULL OR am.amname <> 'btree'
      OR i.indnullsnotdistinct OR i.indnkeyatts<>i.indnatts OR EXISTS (
        SELECT FROM generate_series(0,i.indnatts-1) k
        JOIN pg_opclass op ON op.oid=i.indclass[k]
        JOIN pg_attribute a ON a.attrelid=t.oid AND a.attnum=i.indkey[k]
        WHERE i.indoption[k]<>0 OR NOT op.opcdefault OR op.opcnamespace<>'pg_catalog'::regnamespace
           OR i.indcollation[k]<>a.attcollation) THEN 'invalid'
    WHEN i.indisprimary THEN 'p' WHEN i.indisunique THEN 'u' ELSE 'i' END
    || ':' || array_to_string(ARRAY(SELECT a.attname FROM unnest(i.indkey) WITH ORDINALITY k(num,pos)
       JOIN pg_attribute a ON a.attrelid=t.oid AND a.attnum=k.num ORDER BY k.pos),',') AS key
  FROM tables t JOIN pg_index i ON i.indrelid=t.oid
  JOIN pg_class ix ON ix.oid=i.indexrelid JOIN pg_am am ON am.oid=ix.relam
  UNION ALL
  SELECT CASE
    WHEN f.contype='c' AND f.convalidated AND NOT f.connoinherit AND f.conislocal
      AND f.coninhcount=0 AND cardinality(f.conkey)=1 AND NOT f.condeferrable
      AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.classid='pg_constraint'::regclass
        AND d.objid=f.oid AND (d.refclassid<>'pg_class'::regclass OR d.refobjid<>t.oid OR d.refobjsubid<>f.conkey[1]))
      AND pg_get_expr(f.conbin,t.oid) = format($2::jsonb->t.relname::text->>a.attname::text, a.attname)
    THEN t.relname || ':c:' || a.attname
    WHEN f.contype='f' AND f.convalidated AND NOT f.condeferrable
      AND f.confupdtype='a' AND f.confdeltype='a' AND f.confmatchtype='s' AND p.oid IS NOT NULL
    THEN t.relname || ':f:' || array_to_string(ARRAY(
      SELECT a.attname FROM unnest(f.conkey) WITH ORDINALITY k(num,pos)
      JOIN pg_attribute a ON a.attrelid=t.oid AND a.attnum=k.num ORDER BY k.pos),',')
    || ':' || p.relname || ':' || array_to_string(ARRAY(
      SELECT a.attname FROM unnest(f.confkey) WITH ORDINALITY k(num,pos)
      JOIN pg_attribute a ON a.attrelid=p.oid AND a.attnum=k.num ORDER BY k.pos),',')
    ELSE 'invalid' END
  FROM tables t JOIN pg_constraint f ON f.conrelid=t.oid
  LEFT JOIN tables p ON p.oid=f.confrelid
  LEFT JOIN pg_attribute a ON a.attrelid=t.oid AND a.attnum=f.conkey[1]
  WHERE f.contype NOT IN ('p','n')
    -- PostgreSQL also catalogs the operator's deferred request guard as a
    -- constraint. Recognize its actual trigger and function, never just a name.
    AND NOT EXISTS (
      SELECT FROM pg_trigger g JOIN pg_proc fn ON fn.oid=g.tgfoid
      JOIN pg_namespace n ON n.oid=fn.pronamespace
      WHERE f.contype='t' AND f.conname='rootcx_native_effect' AND f.convalidated
        AND f.condeferrable AND f.condeferred AND g.tgconstraint=f.oid
        AND g.tgrelid=t.oid AND g.tgname=f.conname AND g.tgenabled='O'
        AND NOT g.tgisinternal AND g.tgdeferrable AND g.tginitdeferred
        AND g.tgtype=17 AND g.tgnargs=0 AND g.tgattr=''::int2vector AND g.tgqual IS NULL
        AND n.nspname='pooled' AND fn.proowner=n.nspowner AND fn.prosecdef
        AND fn.proname='check_effect' AND fn.pronargs=0 AND fn.prorettype='trigger'::regtype
    )
)
SELECT key FROM keys ORDER BY key COLLATE "C"
