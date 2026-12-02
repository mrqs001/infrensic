CREATE OR REPLACE FUNCTION infr_claim_receipt(t text,p text,s text,d text,n bigint,words text,at_time bigint,cut bigint)
RETURNS TABLE (sequence_number bigint, refused bigint, reason text, fresh boolean) LANGUAGE plpgsql AS $$
DECLARE scope_id bigint;
BEGIN
    SELECT receipt_scope INTO scope_id FROM app_seq WHERE tenant=t AND sender=p AND stream=s FOR UPDATE;
    IF NOT FOUND THEN
        INSERT INTO app_seq (tenant,sender,stream,next_seq) VALUES (t,p,s,0)
            ON CONFLICT (tenant,sender,stream) DO UPDATE SET tenant=excluded.tenant
            RETURNING receipt_scope INTO scope_id;
    END IF;
    DELETE FROM app_receipt WHERE receipt_scope=scope_id AND digest=infr_receipt_key(d) AND at_ns<=cut;
    RETURN QUERY SELECT seq,coalesce(rejected,0),coalesce(why,''),false FROM app_receipt WHERE receipt_scope=scope_id AND digest=infr_receipt_key(d);
    IF FOUND THEN RETURN; END IF;
    UPDATE app_seq SET next_seq=next_seq+1 WHERE receipt_scope=scope_id RETURNING next_seq-1 INTO sequence_number;
    INSERT INTO app_receipt (receipt_scope,digest,seq,rejected,why,at_ns)
        VALUES (scope_id,infr_receipt_key(d),sequence_number,nullif(n,0),nullif(words,''),at_time);
    RETURN QUERY SELECT sequence_number,n,words,true;
END $$;
COMMENT ON FUNCTION infr_claim_receipt(text,text,text,text,bigint,text,bigint,bigint) IS 'infrensic receipt layout 2';
