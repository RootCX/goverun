SELECT coalesce(jsonb_object_agg(c.relname, jsonb_build_object(
  'unsupported', c.relkind <> 'r' OR c.relispartition OR c.relpersistence <> 'p'
    OR c.relrowsecurity OR c.relhasrules OR EXISTS (
      SELECT FROM pg_inherits WHERE inhrelid=c.oid OR inhparent=c.oid)
    OR EXISTS (SELECT FROM pg_trigger WHERE tgrelid=c.oid AND NOT tgisinternal)
    OR EXISTS (SELECT FROM pg_constraint f LEFT JOIN pg_class p ON p.oid=f.confrelid
      LEFT JOIN pg_attribute a ON a.attrelid=p.oid AND a.attnum=f.confkey[1]
      WHERE f.conrelid=c.oid AND (f.condeferrable OR NOT f.convalidated
        OR f.contype NOT IN ('p','n','u','f','c')
        OR (f.contype='c' AND (cardinality(f.conkey) IS DISTINCT FROM 1 OR f.connoinherit OR NOT f.conislocal
          OR f.coninhcount<>0 OR EXISTS (SELECT FROM pg_depend d WHERE d.classid='pg_constraint'::regclass
            AND d.objid=f.oid AND (d.refclassid<>'pg_class'::regclass OR d.refobjid<>c.oid OR d.refobjsubid<>f.conkey[1])))) OR (f.contype='f' AND (
          p.relnamespace<>n.oid OR cardinality(f.conkey)<>1 OR a.attname IS DISTINCT FROM 'id'
          OR f.confmatchtype<>'s' OR f.confdeltype NOT IN ('a','r') OR f.confupdtype NOT IN ('a','r')))))
    OR EXISTS (
      SELECT FROM pg_index i
      JOIN pg_class ix ON ix.oid=i.indexrelid JOIN pg_am am ON am.oid=ix.relam
      WHERE i.indrelid=c.oid AND (NOT i.indisvalid OR NOT i.indisready OR NOT i.indislive
        OR NOT i.indimmediate OR i.indnullsnotdistinct OR i.indnatts>8 OR i.indnkeyatts<>i.indnatts
        OR i.indpred IS NOT NULL OR i.indexprs IS NOT NULL OR am.amname<>'btree'
        OR i.indisclustered OR i.indisreplident OR EXISTS (
          SELECT FROM generate_series(0,i.indnatts-1) k
          JOIN pg_opclass op ON op.oid=i.indclass[k]
          JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum=i.indkey[k]
          WHERE i.indoption[k]<>0 OR NOT op.opcdefault OR op.opcnamespace<>'pg_catalog'::regnamespace
            OR i.indcollation[k]<>a.attcollation)))
    OR NOT EXISTS (SELECT FROM pg_index i JOIN pg_attribute a
      ON a.attrelid=c.oid AND a.attnum=i.indkey[0]
      WHERE i.indrelid=c.oid AND i.indisprimary AND i.indnatts=1 AND a.attname='id'),
  'checks', (SELECT coalesce(jsonb_agg(jsonb_build_object(
      'column',a.attname,'identifier',quote_ident(a.attname),'expression',pg_get_expr(f.conbin,c.oid))), '[]'::jsonb)
      FROM pg_constraint f LEFT JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum=f.conkey[1]
      WHERE f.conrelid=c.oid AND f.contype='c'),
  'indexes', (SELECT coalesce(jsonb_agg(jsonb_build_object('unique',i.indisunique,'columns',ARRAY(
      SELECT a.attname FROM unnest(i.indkey) WITH ORDINALITY k(num,pos)
      JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum=k.num ORDER BY k.pos))), '[]'::jsonb)
      FROM pg_index i WHERE i.indrelid=c.oid AND NOT i.indisprimary),
  'references', (SELECT coalesce(jsonb_agg(jsonb_build_object('column',a.attname,'table',p.relname)), '[]'::jsonb)
      FROM pg_constraint f JOIN pg_class p ON p.oid=f.confrelid
      JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum=f.conkey[1]
      WHERE f.conrelid=c.oid AND f.contype='f'),
  'columns', (SELECT jsonb_agg(jsonb_build_object(
      'name',a.attname, 'type',CASE WHEN t.typtype='e' THEN 'enum' ELSE format_type(a.atttypid,a.atttypmod) END,
      'required',a.attnotnull, 'default',CASE
        WHEN a.attgenerated <> '' OR a.attcollation <> t.typcollation OR a.attndims > 1 THEN '!unsupported'
        WHEN t.typtype='e' AND t.typnamespace=n.oid THEN
          CASE WHEN d.oid IS NOT NULL THEN coalesce((SELECT e.enumlabel::text FROM pg_enum e
            WHERE e.enumtypid=t.oid AND pg_get_expr(d.adbin,d.adrelid)=
              format('%L::%s',e.enumlabel,format_type(t.oid,NULL))), '!unsupported') END
        WHEN t.typnamespace <> 'pg_catalog'::regnamespace THEN '!unsupported'
        WHEN a.attname='id' AND a.atttypid IN (20,23) AND seq.seqtypid=a.atttypid
          AND seq.seqstart=1 AND seq.seqincrement=1 AND seq.seqmin=1 AND NOT seq.seqcycle
          AND seq.seqmax=CASE WHEN a.atttypid=20 THEN 9223372036854775807 ELSE 2147483647 END
          AND (a.attidentity IN ('a','d') OR pg_get_expr(d.adbin,d.adrelid)=
            format('nextval(%L::regclass)',seq.seqrelid::regclass::text)) THEN 'identity'
        WHEN a.attidentity<>'' THEN 'unsupported'
        WHEN d.oid IS NULL THEN NULL
        WHEN a.attname='id' AND pg_get_expr(d.adbin,d.adrelid)='gen_random_uuid()' THEN 'uuid'
        WHEN a.atttypid IN (1114,1184) AND pg_get_expr(d.adbin,d.adrelid) IN ('now()','CURRENT_TIMESTAMP') THEN 'now'
        WHEN a.atttypid=16 AND pg_get_expr(d.adbin,d.adrelid) IN ('true','false') THEN pg_get_expr(d.adbin,d.adrelid)
        ELSE 'unsupported' END)
      || CASE WHEN t.typtype='e' THEN jsonb_build_object('enumName',t.typname,'enumValues',
        (SELECT jsonb_agg(e.enumlabel ORDER BY e.enumsortorder) FROM pg_enum e WHERE e.enumtypid=t.oid))
        ELSE '{}'::jsonb END ORDER BY a.attname COLLATE "C")
    FROM pg_attribute a JOIN pg_type t ON t.oid=a.atttypid
    LEFT JOIN pg_attrdef d ON d.adrelid=c.oid AND d.adnum=a.attnum
    LEFT JOIN pg_sequence seq ON seq.seqrelid=CASE WHEN a.attname='id' AND a.atttypid IN (20,23)
        THEN pg_get_serial_sequence(format('%I.%I',n.nspname,c.relname),a.attname)::regclass END
    WHERE a.attrelid=c.oid AND a.attnum>0 AND NOT a.attisdropped)
)), '{}'::jsonb)
FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
WHERE n.nspname=$1 AND c.relkind IN ('r','p','v','m','f');
