#!/bin/sh
set -eu
umask 077
echo '"app" ""' >/tmp/users
cat >/tmp/pgbouncer.ini <<INI
[databases]
goverun = host=postgres port=5432 dbname=goverun user=pool_$APP password=$PASSWORD
[pgbouncer]
listen_port = 6432
listen_addr = *
unix_socket_dir =
auth_type = trust
auth_file = /tmp/users
pool_mode = transaction
server_reset_query_always = 1
default_pool_size = 8
max_client_conn = 32
query_wait_timeout = 10
server_reset_query = DISCARD ALL
INI
unset PASSWORD
exec pgbouncer /tmp/pgbouncer.ini
