-- Ferrum Bastion: idempotent Nexus role + database bootstrap for the evaluation PostgreSQL.
-- Run by the `postgres-init` one-shot service as POSTGRES_USER on every `up`.
-- Names and password come from postgres.env (NEXUS_DB_NAME, NEXUS_DB_PASSWORD) through the
-- environment, never through argv. The role is named after the database.
\set ON_ERROR_STOP on
\getenv nexus_db NEXUS_DB_NAME
\getenv nexus_password NEXUS_DB_PASSWORD
SELECT :'nexus_db' <> '' AND :'nexus_password' <> '' AS nexus_vars_set \gset
\if :nexus_vars_set
\else
  \echo 'NEXUS_DB_NAME and NEXUS_DB_PASSWORD must be set in postgres.env'
  \quit 1
\endif
SELECT format('CREATE ROLE %I LOGIN', :'nexus_db')
  WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = :'nexus_db') \gexec
SELECT format('ALTER ROLE %I WITH LOGIN PASSWORD %L', :'nexus_db', :'nexus_password') \gexec
SELECT format('CREATE DATABASE %I OWNER %I', :'nexus_db', :'nexus_db')
  WHERE NOT EXISTS (SELECT 1 FROM pg_database WHERE datname = :'nexus_db') \gexec
