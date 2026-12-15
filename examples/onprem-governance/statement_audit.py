"""Reconcile a real successful read and forbidden column write with PostgreSQL's collector."""
import csv
import json
import subprocess
import time

_READ_AND_REFUSAL = """
import json, os, psycopg2
db = psycopg2.connect(os.environ['DATABASE_URL'], connect_timeout=5)
with db.cursor() as c:
    c.execute("SELECT pg_backend_pid(), session_user, current_setting('pgaudit.log'), "
              "has_parameter_privilege(session_user, 'pgaudit.log', 'SET')")
    pid, login, setting, can_disable = c.fetchone()
    if setting != 'all' or can_disable: raise RuntimeError('application can suppress native auditing')
    c.execute("SELECT note_no FROM expenses.notes")
    if c.fetchall() != [('1',)]: raise RuntimeError('unexpected audited row')
    try:
        c.execute("UPDATE expenses.notes SET note_no=note_no WHERE false")
    except psycopg2.errors.InsufficientPrivilege:
        db.rollback()
    else:
        raise RuntimeError('undeclared writable column accepted')
print(json.dumps([pid, login]))
"""


def verify_statement_audit(tenant, ns):
    # The test reads the database operator's private collector file. Only
    # matching metadata leave PostgreSQL, never raw statement text or parameters.
    start = tenant.sql("SELECT extract(epoch from clock_timestamp())")
    pid, login = json.loads(subprocess.check_output(tenant.kubectl + [
        "exec", "deploy/notes-lea", "-c", "app", "--", "python3", "-c", _READ_AND_REFUSAL
    ], text=True, timeout=15))
    if type(pid) is not int or login != "nx_expenses_lea":
        raise RuntimeError("Unexpected audited database session")
    deadline = time.monotonic() + 6
    while True:
        evidence = tenant.sql(f"""
            WITH entries AS (
                SELECT line::jsonb AS e FROM regexp_split_to_table(
                    pg_read_file(pg_current_logfile('jsonlog')), E'\\n') line
                WHERE line LIKE '{{%}}'
            )
            SELECT coalesce(json_agg(json_build_object(
                'session',e->>'session_id', 'source',e->>'file_name',
                'code', e->>'state_code', 'message',CASE WHEN e->>'file_name'='pgaudit.c' THEN e->>'message' END
            )),'[]') FROM entries
            WHERE (e->>'timestamp')::timestamptz>=to_timestamp({float(start)})
              AND e->>'dbname'='notes' AND e->>'user'='nx_expenses_lea' AND e->>'pid'='{pid}';
        """)
        events = json.loads(evidence)
        reads = set()
        refusals = set()
        for event in events:
            if event["code"] == "42501" and event["source"] == "aclchk.c":
                refusals.add(event["session"])
            message = event["message"] or ""
            if message.startswith("AUDIT: "):
                fields = next(csv.reader([message[7:]]))
                if fields[3:7] == ["READ", "SELECT", "TABLE", "expenses.notes"] or (
                    fields[3:5] == ["READ", "SELECT"] and fields[6:7] == ["expenses.notes"]
                ):
                    reads.add(event["session"])
        if reads & refusals:
            break
        if time.monotonic() >= deadline:
            raise RuntimeError(f"{ns}: cannot reconcile read and permission denial on the same SQL session")
        time.sleep(0.25)

    binding = tenant.sql("""
        SELECT count(*) FROM rootcx_system.native_executions e
        JOIN rootcx_system.users u ON u.id=e.principal
        JOIN rootcx_system.app_installations i ON i.id=e.installation
        WHERE e.app_login='nx_expenses_lea' AND u.email='lea@poc.invalid' AND i.app_id='expenses'
    """)
    if binding != "1":
        raise RuntimeError(f"{ns}: SQL statement identity has no unique Core binding")
    print(f"PASS {ns}: PostgreSQL journal ties the native read and 42501 refusal to Léa's execution", flush=True)
