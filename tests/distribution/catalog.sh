#!/bin/sh
# Use a private, disposable PostgreSQL cluster. Never use a developer's database.
set -eu
binary=${1:?pass an absolute path to the native Goverun CLI}
case "$binary" in /*) ;; *) exit 1 ;; esac
umask 077
state=$(mktemp -d /tmp/goverun-catalog.XXXXXXXX)
cleanup() {
    if [ -f "$state/db/postmaster.pid" ]; then pg_ctl -D "$state/db" -m fast -w stop >/dev/null || return 1; fi
    rm -rf "$state"
}
trap cleanup EXIT
export GOVERUN_HOME="$state/profile"
export PGPORT=$((30000 + $$ % 20000))
export PGHOST=127.0.0.1 PGUSER=inspect_test PGDATABASE=postgres
unset PGOPTIONS PGSERVICE PGSERVICEFILE PGHOSTADDR PGSSLMODE PGSSLROOTCERT
PGPASSWORD=$(openssl rand -hex 18)
export PGPASSWORD
printf '%s\n' "$PGPASSWORD" > "$state/password"
initdb -D "$state/db" --username="$PGUSER" --auth=scram-sha-256 --pwfile="$state/password" --no-locale -E UTF8 >/dev/null
pg_ctl -D "$state/db" -o "-h 127.0.0.1 -k $state -p $PGPORT -c ssl=off" -l "$state/postgres.log" -w start >/dev/null
psql -X -v ON_ERROR_STOP=1 -q <<'SQL'
CREATE SCHEMA dev;
CREATE TYPE dev.category AS ENUM ('meals','transport');
CREATE TABLE dev.expenses (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    employee_id uuid NOT NULL,
    category dev.category NOT NULL,
    status text NOT NULL CHECK (status IN ('open','closed')),
    title varchar(80) NOT NULL,
    "approvedAt" timestamp,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX ON dev.expenses(employee_id);
CREATE TABLE dev.alembic_version(id uuid PRIMARY KEY);
CREATE VIEW dev.ignored AS SELECT * FROM dev.expenses;
INSERT INTO dev.expenses(employee_id,category,status,title) VALUES (gen_random_uuid(),'meals','open','private-test-value');
SQL
export GOVERUN_DEV_DATABASE_URL="postgresql://$PGUSER:$PGPASSWORD@127.0.0.1:$PGPORT/postgres"
unset PGPASSWORD
mkdir "$state/claims"
cd "$state/claims"
inspect() {
    PGOPTIONS='ignored by the isolated driver' PGPASSWORD=not_forwarded "$binary" inspect --schema dev "$@"
}
inspect --catalog > "$state/catalog"
grep -q '"allowedValues":\["open","closed"\]' "$state/catalog"
grep -q '"enumValues":\["meals","transport"\]' "$state/catalog"
if grep -q 'private-test-value' "$state/catalog"; then exit 1; fi
test ! -e governance.json
inspect --link
grep -q '"owner": "employee_id"' governance.json
grep -q '"appId": "claims"' governance.json
cp governance.json "$state/draft"
unset GOVERUN_DEV_DATABASE_URL
inspect > "$state/check"
grep -q 'Checked the existing governance.json' "$state/check"
cmp "$state/draft" governance.json
sed 's/"owner": "employee_id"/"owner": "id"/' "$state/draft" > governance.json
if inspect 2> "$state/error"; then exit 1; fi
grep -q 'row owner' "$state/error"
echo "Catalog, policy draft, private link and validation passed."
