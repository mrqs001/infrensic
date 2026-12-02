-- Called under the schema lock. The journal and its publication boundary stay in place.
-- Each stream's directory supplies both its next sequence number and its receipt scope.
CREATE OR REPLACE FUNCTION infr_receipt_key(d text) RETURNS bytea
LANGUAGE sql IMMUTABLE STRICT AS $$
    SELECT CASE WHEN d COLLATE "C" ~ '^[0-9a-f]{64}$'
        THEN decode('00' || d, 'hex')
        ELSE decode('01', 'hex') || convert_to(d, 'UTF8') END
$$;

DO $$ BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_attribute WHERE attrelid='app_receipt'::regclass
                   AND attname='receipt_scope' AND NOT attisdropped) THEN
        -- The previous gateway still writes the old columns until it releases its claim.
        IF NOT pg_try_advisory_xact_lock(4703102) THEN
            RAISE EXCEPTION 'stop the running gateway before upgrading its request receipts';
        END IF;
        LOCK TABLE app_seq, app_receipt IN ACCESS EXCLUSIVE MODE;
        ALTER TABLE app_seq ADD COLUMN receipt_scope bigint GENERATED ALWAYS AS IDENTITY UNIQUE;
        -- Recover a directory entry even if an old database kept only the receipts.
        INSERT INTO app_seq (tenant,sender,stream,next_seq)
            SELECT tenant,sender,stream,max(seq)+1 FROM app_receipt GROUP BY tenant,sender,stream
            ON CONFLICT (tenant,sender,stream) DO UPDATE SET next_seq=greatest(app_seq.next_seq,excluded.next_seq);
        CREATE TABLE app_receipt_compact (
            receipt_scope bigint NOT NULL REFERENCES app_seq(receipt_scope),
            seq bigint NOT NULL, at_ns bigint NOT NULL, rejected bigint,
            digest bytea NOT NULL, why text, PRIMARY KEY (receipt_scope,digest)
        );
        INSERT INTO app_receipt_compact
            SELECT s.receipt_scope,r.seq,r.at_ns,nullif(r.rejected,0),infr_receipt_key(r.digest),nullif(r.why,'')
            FROM app_receipt r JOIN app_seq s USING (tenant,sender,stream);
        DROP TABLE app_receipt;
        ALTER TABLE app_receipt_compact RENAME TO app_receipt;
        CREATE INDEX app_receipt_at ON app_receipt(at_ns);

        -- Compact the union of all existing ranges, including nested intervals.
        LOCK TABLE stored_range IN ACCESS EXCLUSIVE MODE;
        CREATE TEMP TABLE merged_ranges ON COMMIT DROP AS
            WITH ends AS (
                SELECT *, max(last_seq) OVER (PARTITION BY tenant,producer,epoch,stream ORDER BY first_seq
                    ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) AS prior FROM stored_range
            ), groups AS (
                SELECT *, count(*) FILTER (WHERE prior IS NULL OR first_seq::numeric-prior>1)
                    OVER (PARTITION BY tenant,producer,epoch,stream ORDER BY first_seq) AS island FROM ends
            )
            SELECT tenant,producer,epoch,stream,min(first_seq),max(last_seq) FROM groups
            GROUP BY tenant,producer,epoch,stream,island;
        TRUNCATE stored_range;
        INSERT INTO stored_range SELECT * FROM merged_ranges;
    ELSE
        -- Older compact receipts still give the same reply and expire in a day.
        ALTER TABLE app_receipt ALTER COLUMN rejected DROP NOT NULL, ALTER COLUMN why DROP NOT NULL;
    END IF;
END $$;

-- Filling a hole can join both neighbours. Take the stream's lock even when
-- it has no rows yet, so concurrent acknowledgments cannot create adjacent runs.
CREATE OR REPLACE FUNCTION infr_note_range(t text,p text,e text,s text,f bigint,l bigint)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    previous stored_range%ROWTYPE;
    until_seq bigint := CASE WHEN l < 9223372036854775807 THEN l+1 ELSE l END;
BEGIN
    IF f>l THEN RETURN; END IF;
    PERFORM pg_advisory_xact_lock(4703105,hashtext(ROW(t,p,e,s)::text));
    SELECT * INTO previous FROM stored_range WHERE tenant=t AND producer=p AND epoch=e AND stream=s
        AND first_seq<=f ORDER BY first_seq DESC LIMIT 1;
    IF FOUND AND f::numeric-previous.last_seq<=1 THEN
        IF previous.last_seq>=l THEN RETURN; END IF;
        f := previous.first_seq;
    END IF;
    WITH neighbours AS (
        DELETE FROM stored_range WHERE tenant=t AND producer=p AND epoch=e AND stream=s
            AND first_seq>f AND first_seq<=until_seq RETURNING last_seq
    ) SELECT greatest(l,max(last_seq)) INTO l FROM neighbours;
    INSERT INTO stored_range VALUES (t,p,e,s,f,l)
        ON CONFLICT (tenant,producer,epoch,stream,first_seq) DO UPDATE SET last_seq=excluded.last_seq;
END $$;

-- A gateway using either previous claim must release ownership before its function changes.
DO $$ BEGIN
    IF (to_regprocedure(format('%I.infr_claim_receipt(text,text,text,text,bigint,text,bigint,bigint)',current_schema())) IS NOT NULL
        OR to_regprocedure(format('%I.infr_claim_receipt(text,text,text,text,bigint,text,bigint,bigint,bigint)',current_schema())) IS NOT NULL)
       AND NOT pg_try_advisory_xact_lock(4703102) THEN
        RAISE EXCEPTION 'stop the running gateway before upgrading its request receipts';
    END IF;
    EXECUTE format('DROP FUNCTION IF EXISTS %I.infr_claim_receipt(text,text,text,text,bigint,text,bigint,bigint)',current_schema());
    EXECUTE format('DROP FUNCTION IF EXISTS %I.infr_claim_receipt(text,text,text,text,bigint,text,bigint,bigint,bigint)',current_schema());
END $$;

-- NULL identifies receipts from before a zero-row reply was recorded separately.
ALTER TABLE app_receipt ADD COLUMN IF NOT EXISTS empty_reply boolean,
    ADD COLUMN IF NOT EXISTS first_received_ns bigint;

-- Serialise duplicate checks on the sequence allocator they already share. The row lock
-- also covers the first request on a new stream and gives a concurrent retry the first reply.
CREATE OR REPLACE FUNCTION infr_claim_receipt(t text,p text,s text,d text,n bigint,words text,at_time bigint,cut bigint,accepted bigint,log_received bigint)
RETURNS TABLE (sequence_number bigint, refused bigint, reason text, fresh boolean, terminal boolean, log_time bigint) LANGUAGE plpgsql AS $$
DECLARE scope_id bigint; previous app_receipt%ROWTYPE;
BEGIN
    SELECT receipt_scope INTO scope_id FROM app_seq WHERE tenant=t AND sender=p AND stream=s FOR UPDATE;
    IF NOT FOUND THEN
        INSERT INTO app_seq (tenant,sender,stream,next_seq) VALUES (t,p,s,0)
            ON CONFLICT (tenant,sender,stream) DO UPDATE SET tenant=excluded.tenant
            RETURNING receipt_scope INTO scope_id;
    END IF;
    DELETE FROM app_receipt WHERE receipt_scope=scope_id AND digest=infr_receipt_key(d) AND at_ns<=cut;
    SELECT * INTO previous FROM app_receipt WHERE receipt_scope=scope_id AND digest=infr_receipt_key(d);
    IF FOUND THEN
        -- Before the log clock was recorded separately, at_ns was the only first receipt time.
        log_time := coalesce(previous.first_received_ns, CASE WHEN log_received IS NOT NULL THEN previous.at_ns END);
        -- A range makes the saved admission final, even if the gateway died before replying.
        -- For a legacy zero-row reply the original refusal count equals the entire export.
        IF previous.empty_reply OR (previous.empty_reply IS NULL AND previous.rejected=n+accepted)
            OR EXISTS (SELECT 1 FROM stored_range WHERE tenant=t AND producer=p AND epoch=p AND stream=s
                       AND first_seq<=previous.seq AND last_seq>=previous.seq) THEN
            RETURN QUERY SELECT previous.seq,coalesce(previous.rejected,0),coalesce(previous.why,''),false,true,log_time;
            RETURN;
        END IF;
        -- The journal settled the previous attempt as void. Save this attempt's admission
        -- before its insert, so recovery has the right reply if the insert is found whole.
        UPDATE app_receipt SET rejected=nullif(n,0),why=nullif(words,''),empty_reply=(accepted=0),first_received_ns=log_time
            WHERE receipt_scope=scope_id AND digest=previous.digest;
        RETURN QUERY SELECT previous.seq,n,words,false,accepted=0,log_time;
        RETURN;
    END IF;
    UPDATE app_seq SET next_seq=next_seq+1 WHERE receipt_scope=scope_id RETURNING next_seq-1 INTO sequence_number;
    INSERT INTO app_receipt (receipt_scope,digest,seq,rejected,why,at_ns,empty_reply,first_received_ns)
        VALUES (scope_id,infr_receipt_key(d),sequence_number,nullif(n,0),nullif(words,''),at_time,accepted=0,log_received);
    RETURN QUERY SELECT sequence_number,n,words,true,accepted=0,log_received;
END $$;
COMMENT ON FUNCTION infr_claim_receipt(text,text,text,text,bigint,text,bigint,bigint,bigint,bigint) IS 'infrensic receipt layout 4';
