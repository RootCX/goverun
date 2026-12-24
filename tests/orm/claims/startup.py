import os
import psycopg2
from contextlib import closing

def connect(options):
    return psycopg2.connect(os.environ["DATABASE_URL"], options=options, connect_timeout=5)

for options in ("-c extra_float_digits=3", "-c extra_float_digits=-2", ""):
    with closing(connect(options)) as db, db.cursor() as cur:
        cur.execute("SELECT current_setting('extra_float_digits'), count(*) FROM claims.expenses")
        assert cur.fetchone() == ("1", 0), "startup setting or unbound access leaked"
try:
    connect("-c extra_float_digits=3 -c goverun.unknown=1").close()
except psycopg2.OperationalError as error:
    assert "unsupported startup parameter" in str(error), "unexpected connection failure"
else:
    raise AssertionError("an unrelated startup parameter was accepted")
print("SQL startup verified server float format, unbound reads and rejection of unknown settings")
