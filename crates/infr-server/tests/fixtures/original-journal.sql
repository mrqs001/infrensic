-- The journal DDL from 4991662, before receipt functions carried a layout marker.
BEGIN;
SELECT pg_advisory_xact_lock(4703101);
CREATE TABLE IF NOT EXISTS log_position (tenant text PRIMARY KEY, next_k bigint NOT NULL);
-- Every insert, written before it is sent and taken out when its outcome is final.
CREATE TABLE IF NOT EXISTS insert_journal (tenant text NOT NULL, query_id text PRIMARY KEY, stream text NOT NULL, producer text NOT NULL, epoch text NOT NULL, first_seq bigint NOT NULL, last_seq bigint NOT NULL, first_k bigint NOT NULL, last_k bigint NOT NULL);
-- Positions given to an insert that did not store all it was given. Whatever is found under
-- them, now or later, is never read: a request that reaches ClickHouse after the insert was
-- made final cannot change an answer already given. Its lines are sent again.
CREATE TABLE IF NOT EXISTS void_range (tenant text NOT NULL, first_k bigint NOT NULL, last_k bigint NOT NULL, PRIMARY KEY (tenant, first_k));
-- Replaced by the journal. Only the lab ever had rows in it.
DROP TABLE IF EXISTS uncertain_insert;
CREATE TABLE IF NOT EXISTS run_roster (tenant text NOT NULL, producer text NOT NULL, epoch text NOT NULL, first_k bigint NOT NULL, PRIMARY KEY (tenant, producer, epoch));
ALTER TABLE log_position ADD COLUMN IF NOT EXISTS published_k bigint NOT NULL DEFAULT 0;
-- The end of what has been acknowledged. Published is that, as far as no open insert is below.
ALTER TABLE log_position ADD COLUMN IF NOT EXISTS acked_k bigint NOT NULL DEFAULT 0;
UPDATE log_position SET acked_k = published_k WHERE acked_k < published_k;
-- The sequence numbers stored, as runs, per stream: record 0 and sample 0 of a run are two.
CREATE TABLE IF NOT EXISTS stored_range (tenant text NOT NULL, producer text NOT NULL, epoch text NOT NULL, stream text NOT NULL, first_seq bigint NOT NULL, last_seq bigint NOT NULL, PRIMARY KEY (tenant, producer, epoch, stream, first_seq));
DO $$ BEGIN
  IF to_regclass('epoch_run') IS NOT NULL THEN
    INSERT INTO stored_range SELECT tenant, producer, epoch, 'records', first_seq, last_seq FROM epoch_run ON CONFLICT DO NOTHING;
    DROP TABLE epoch_run;
  END IF;
END $$;
CREATE TABLE IF NOT EXISTS join_token (hash text PRIMARY KEY, tenant text NOT NULL, expires_s bigint NOT NULL, spent boolean NOT NULL DEFAULT false);
CREATE TABLE IF NOT EXISTS producer (tenant text NOT NULL, producer text NOT NULL, key_hash text NOT NULL, enrolled_s bigint NOT NULL, cert_ends_s bigint NOT NULL, PRIMARY KEY (tenant, producer));
-- An app request's insert is counted by its rows, not by its one sequence number. Added only
-- when missing: an ALTER locks the table even when it changes nothing, and a gateway taking
-- the journal and then the log's position would deadlock with this transaction.
DO $$ BEGIN
  IF NOT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema = current_schema() AND table_name = 'insert_journal' AND column_name = 'expected_rows') THEN
    ALTER TABLE insert_journal ADD COLUMN expected_rows bigint NOT NULL DEFAULT 0;
  END IF;
END $$;
-- A request's digest, its sequence number and the answer it got: a retry within a day gets the same.
CREATE TABLE IF NOT EXISTS app_receipt (tenant text NOT NULL, sender text NOT NULL, stream text NOT NULL, digest text NOT NULL, seq bigint NOT NULL, rejected bigint NOT NULL, why text NOT NULL, at_ns bigint NOT NULL, PRIMARY KEY (tenant, sender, stream, digest));
CREATE INDEX IF NOT EXISTS app_receipt_at ON app_receipt (at_ns);
CREATE TABLE IF NOT EXISTS app_seq (tenant text NOT NULL, sender text NOT NULL, stream text NOT NULL, next_seq bigint NOT NULL, PRIMARY KEY (tenant, sender, stream));
CREATE TABLE IF NOT EXISTS ingest_token (hash text PRIMARY KEY, tenant text NOT NULL, name text NOT NULL, sender text NOT NULL, scope text NOT NULL, revoked boolean NOT NULL DEFAULT false);
-- The project a token sends for, empty for none. Added only when missing, in this schema: a
-- schema of the same database made before it may have it already.
DO $$ BEGIN
  IF NOT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema = current_schema() AND table_name = 'ingest_token' AND column_name = 'project') THEN
    ALTER TABLE ingest_token ADD COLUMN project text NOT NULL DEFAULT '';
  END IF;
END $$;
-- One live token to a name. Tokens made before this may share one: the server does not start
-- until one of them is revoked, and says how.
DO $$ DECLARE dup record; BEGIN
  SELECT tenant, name, string_agg(DISTINCT sender, ' and ') AS senders INTO dup FROM ingest_token WHERE NOT revoked GROUP BY tenant, name HAVING count(*) > 1 ORDER BY tenant, name LIMIT 1;
  IF FOUND THEN
    RAISE EXCEPTION 'the tenant % has two live tokens named %, of the senders %: one live token to a name is kept from now on. Revoke one sender''s with: infr-server ingest-token-repair --revoke-sender ID --tenant %', dup.tenant, dup.name, dup.senders, dup.tenant;
  END IF;
END $$;
CREATE UNIQUE INDEX IF NOT EXISTS ingest_token_live_name ON ingest_token (tenant, name) WHERE NOT revoked;
-- A project's tokens are listed and counted by the project, not the tenant.
CREATE INDEX IF NOT EXISTS ingest_token_project ON ingest_token (tenant, project, sender);
CREATE INDEX IF NOT EXISTS ingest_token_sender ON ingest_token (tenant, sender);
-- A host's ID in a scope is kept in lowercase, as the server reads a scope and compares it:
-- one written before in capitals, by a capture or an older collector, is written again.
UPDATE ingest_token SET scope = lower(scope) WHERE scope ~ '^host:[0-9A-Fa-f]{32}$' AND scope <> lower(scope);
-- Kept documents: a head for each, and each version's text as it was sent. A project's slug is empty.
CREATE TABLE IF NOT EXISTS kept_doc (tenant text NOT NULL, kind text NOT NULL, project text NOT NULL, slug text NOT NULL, version bigint NOT NULL, removed boolean NOT NULL DEFAULT false, title text NOT NULL, landing text, count integer NOT NULL, PRIMARY KEY (tenant, kind, project, slug));
CREATE TABLE IF NOT EXISTS kept_version (tenant text NOT NULL, kind text NOT NULL, project text NOT NULL, slug text NOT NULL, version bigint NOT NULL, document text NOT NULL, author text NOT NULL, note text NOT NULL, at_ns bigint NOT NULL, removed boolean NOT NULL DEFAULT false, PRIMARY KEY (tenant, kind, project, slug, version));
-- What an open app insert's enrichers came to, written with its journal row; and what they
-- came to for every insert made final as stored, moved there in the step that makes it so.
CREATE TABLE IF NOT EXISTS enrich_pending (tenant text NOT NULL, query_id text NOT NULL, kind text NOT NULL, outcome text NOT NULL, n bigint NOT NULL, PRIMARY KEY (query_id, kind, outcome));
CREATE TABLE IF NOT EXISTS enrich_count (tenant text NOT NULL, kind text NOT NULL, outcome text NOT NULL, n bigint NOT NULL, PRIMARY KEY (tenant, kind, outcome));
COMMIT;
-- Build the journal index after releasing log_position: an acknowledgment writes the
-- journal before it publishes, and must be able to finish while this index waits.
BEGIN;
SELECT pg_advisory_xact_lock(4703101);
CREATE INDEX IF NOT EXISTS insert_journal_tenant_first_k ON insert_journal (tenant, first_k);
COMMIT;
