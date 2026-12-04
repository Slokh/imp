#!/bin/sh
# Runs once, when the Postgres volume is first created: makes imp's own login role
# and database, so imp never connects as the superuser.
set -eu
psql -v ON_ERROR_STOP=1 -v password="$POSTGRES_PASSWORD" --username "$POSTGRES_USER" --dbname postgres <<'SQL'
CREATE ROLE imp LOGIN CREATEROLE PASSWORD :'password';
CREATE DATABASE imp OWNER imp;
SQL
