CREATE OR REPLACE FUNCTION infr_claim_receipt(t text,p text,s text,d text,n bigint,words text,at_time bigint,cut bigint,accepted bigint)
RETURNS TABLE (sequence_number bigint, refused bigint, reason text, fresh boolean, terminal boolean) LANGUAGE plpgsql AS $$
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
        -- A range makes the saved admission final, even if the gateway died before replying.
        -- For a legacy zero-row reply the original refusal count equals the entire export.
        IF previous.empty_reply OR (previous.empty_reply IS NULL AND previous.rejected=n+accepted)
            OR EXISTS (SELECT 1 FROM stored_range WHERE tenant=t AND producer=p AND epoch=p AND stream=s
                       AND first_seq<=previous.seq AND last_seq>=previous.seq) THEN
            RETURN QUERY SELECT previous.seq,coalesce(previous.rejected,0),coalesce(previous.why,''),false,true;
            RETURN;
        END IF;
        -- The journal settled the previous attempt as void. Save this attempt's admission
        -- before its insert, so recovery has the right reply if the insert is found whole.
        UPDATE app_receipt SET rejected=nullif(n,0),why=nullif(words,''),empty_reply=(accepted=0)
            WHERE receipt_scope=scope_id AND digest=previous.digest;
        RETURN QUERY SELECT previous.seq,n,words,false,accepted=0;
        RETURN;
    END IF;
    UPDATE app_seq SET next_seq=next_seq+1 WHERE receipt_scope=scope_id RETURNING next_seq-1 INTO sequence_number;
    INSERT INTO app_receipt (receipt_scope,digest,seq,rejected,why,at_ns,empty_reply)
        VALUES (scope_id,infr_receipt_key(d),sequence_number,nullif(n,0),nullif(words,''),at_time,accepted=0);
    RETURN QUERY SELECT sequence_number,n,words,true,accepted=0;
END $$;
COMMENT ON FUNCTION infr_claim_receipt(text,text,text,text,bigint,text,bigint,bigint,bigint) IS 'infrensic receipt layout 3';
