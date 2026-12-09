-- An operator enrolls an explicit set of failed captures after backup and dry run.
-- Nothing enrolls itself. Both the normal dispatcher and the job's source gates remain in use.
CREATE TABLE memory_capture_recovery_runs (
    id uuid PRIMARY KEY,
    manifest_sha256 text NOT NULL UNIQUE CHECK (manifest_sha256 ~ '^[0-9a-f]{64}$'),
    backup_sha256 text NOT NULL CHECK (backup_sha256 ~ '^[0-9a-f]{64}$'),
    call_cap integer NOT NULL CHECK (call_cap BETWEEN 1 AND 1000),
    calls_charged integer NOT NULL DEFAULT 0 CHECK (calls_charged BETWEEN 0 AND call_cap)
);
CREATE TABLE memory_capture_recovery_parts (
    part_id uuid PRIMARY KEY,
    run_id uuid NOT NULL REFERENCES memory_capture_recovery_runs,
    binding_id uuid NOT NULL,
    old_job_id uuid NOT NULL,
    queue_id uuid NOT NULL,
    request_key uuid NOT NULL UNIQUE
);
CREATE TABLE memory_capture_recovery_refusals (
    part_id uuid PRIMARY KEY, run_id uuid NOT NULL REFERENCES memory_capture_recovery_runs,
    old_job_id uuid NOT NULL, reason text NOT NULL
);
CREATE TABLE memory_capture_recovery_jobs (
    job_id uuid PRIMARY KEY,
    part_id uuid NOT NULL REFERENCES memory_capture_recovery_parts,
    root_job boolean NOT NULL,
    dispatch_refused boolean NOT NULL DEFAULT false
);

-- Attach provenance in the transaction that creates the job. A worker may claim a new
-- job before the dispatcher writes its job_id back to the learning queue.
CREATE FUNCTION memory_tag_capture_recovery_job() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    part uuid;
BEGIN
    IF NEW.kind='memory.consolidate' THEN
        SELECT part_id INTO part FROM memory_capture_recovery_parts
         WHERE request_key=NEW.request_key AND binding_id=NEW.binding_id
           AND NEW.reference->'sources' @> jsonb_build_array(jsonb_build_object('family','capture','id',part_id::text));
    ELSE
        -- Only the candidate the recovered job created carries its budget. Reinforcing
        -- an unrelated pre-existing candidate does not acquire that candidate's work.
        SELECT parent.part_id INTO part
          FROM memory_write_candidates c
          JOIN memory_capture_recovery_jobs parent ON parent.root_job
           AND c.payload#>>'{proposal,record,created_by_actor_id}'=parent.job_id::text
          JOIN memory_consolidation_decisions d ON d.job_id=parent.job_id AND d.candidate_id=c.id
         WHERE c.binding_id=NEW.binding_id AND c.id=NEW.reference#>>'{sources,0,id}'
           AND NEW.reference#>>'{sources,0,family}' IN ('agent_writes','candidates');
    END IF;
    IF part IS NOT NULL THEN
        INSERT INTO memory_capture_recovery_jobs(job_id,part_id,root_job)
        VALUES (NEW.id,part,NEW.kind='memory.consolidate');
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER memory_tag_capture_recovery_job AFTER INSERT ON memory_jobs
    FOR EACH ROW WHEN (NEW.kind IN ('memory.consolidate','memory.agent_write_judge','memory.candidate_judge'))
    EXECUTE FUNCTION memory_tag_capture_recovery_job();

-- This transition is written and committed before each transport attempt, including
-- the retry with the same usage ID. A lost process after the debit consumes its slot.
CREATE FUNCTION memory_charge_capture_recovery_call() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    recovery uuid;
BEGIN
    SELECT p.run_id INTO recovery FROM memory_capture_recovery_jobs j
      JOIN memory_capture_recovery_parts p USING(part_id) WHERE j.job_id=NEW.job_id;
    IF recovery IS NULL THEN
        RETURN NEW;
    END IF;
    -- Only the subscription is authorized for recovery generation, including failover.
    IF NEW.assignment->>'provider'='claude-subscription' THEN
        UPDATE memory_capture_recovery_runs SET calls_charged=calls_charged+1
         WHERE id=recovery AND calls_charged<call_cap;
        IF FOUND THEN RETURN NEW; END IF;
    END IF;
    UPDATE memory_capture_recovery_jobs SET dispatch_refused=true WHERE job_id=NEW.job_id;
    -- The transport requires exactly one updated row before it may send.
    RETURN NULL;
END $$;
CREATE TRIGGER memory_charge_capture_recovery_call BEFORE UPDATE OF attempts ON memory_provider_usage
    FOR EACH ROW WHEN (NEW.state='dispatched' AND NEW.job_id IS NOT NULL AND
        (NEW.assignment->>'capability'='structured_generation' OR NEW.assignment->>'provider'='claude-subscription'))
    EXECUTE FUNCTION memory_charge_capture_recovery_call();

-- The caller supplies only opaque IDs from the approved dry run. Reuse the admitted
-- capture and never reconstruct a scope, grant, fence or handoff from caller input.
CREATE FUNCTION memory_enroll_capture_recovery(recovery uuid, failed_job uuid, part uuid)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    original memory_jobs%ROWTYPE;
    queue memory_learning_queue%ROWTYPE;
    previous memory_capture_recovery_parts%ROWTYPE;
    next_attempt integer;
    next_key uuid;
    options jsonb;
    refusal text;
BEGIN
    PERFORM 1 FROM memory_capture_recovery_runs WHERE id=recovery FOR UPDATE;
    IF NOT FOUND THEN RAISE EXCEPTION 'unknown recovery'; END IF;
    SELECT reason INTO refusal FROM memory_capture_recovery_refusals
     WHERE run_id=recovery AND part_id=part AND old_job_id=failed_job;
    IF FOUND THEN RETURN refusal; END IF;
    SELECT * INTO previous FROM memory_capture_recovery_parts WHERE part_id=part;
    IF FOUND THEN
        IF previous.run_id=recovery AND previous.old_job_id=failed_job THEN RETURN 'enrolled'; END IF;
        RAISE EXCEPTION 'part already enrolled';
    END IF;
    BEGIN
        SELECT * INTO original FROM memory_jobs WHERE id=failed_job AND kind='memory.consolidate'
          AND state='failed' FOR SHARE;
        IF NOT FOUND THEN RAISE EXCEPTION 'original job unavailable'; END IF;
        SELECT * INTO queue FROM memory_learning_queue WHERE binding_id=original.binding_id
          AND kind=original.kind AND subject=part::text FOR UPDATE;
        IF queue.id IS NOT NULL AND (queue.state<>'submitted' OR queue.job_id IS DISTINCT FROM failed_job) THEN
            RAISE EXCEPTION 'capture queue changed';
        END IF;
        IF NOT EXISTS (
            SELECT FROM memory_capture_handoffs h JOIN memory_capture_sources s ON s.id=h.source_id
            JOIN memory_capture_admissions a ON a.id=h.admission_id
            JOIN memory_facade_grants g ON g.binding_id=s.binding_id AND g.actor_id=s.actor_id
            JOIN memory_item_store_state st ON st.binding_id=s.binding_id
            WHERE h.id=part AND h.phase<>'checkpoint' AND h.payload IS NOT NULL
              AND NOT s.erased AND NOT s.excluded AND NOT s.internal AND NOT a.revoked
              AND NOT EXISTS(SELECT FROM memory_capture_sources other WHERE other.binding_id=s.binding_id
                   AND other.session_id=s.session_id AND (other.erased OR other.excluded OR other.internal))
              AND NOT EXISTS(SELECT FROM memory_item_erasure_fences f WHERE f.tenant_id=(a.scope->>'tenant_id')::uuid
                   AND (f.lineage_id=s.lineage OR f.source_incarnation=s.incarnation))
              AND s.binding_id=original.binding_id AND s.actor_id=original.actor_id AND s.client_version=1
              AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp() AND g.credential_id=a.credential_id
              AND g.revision=(a.scope->>'grant_revision')::bigint AND NOT g.read_only
              AND st.restore_ready AND st.mode='learn' AND NOT st.paused
              AND (a.fence->'policy_epochs')=to_jsonb(st.policy_epochs)
              AND (a.fence->>'permission_revision')::bigint=st.permission_revision
              AND (a.fence->>'deletion_watermark')::bigint=st.deletion_watermark
              AND a.fence=coalesce(original.reference,queue.reference)->'fence'
              AND a.scope=coalesce(original.reference,queue.reference)->'scope'
              AND coalesce(original.reference,queue.reference)->>'purpose'='learning'
              AND coalesce(original.reference,queue.reference)->'sources'=jsonb_build_array(jsonb_build_object(
                    'family','capture','id',part::text,'revision',1,'lineage',s.lineage,'incarnation',s.incarnation))
        ) THEN RAISE EXCEPTION 'source or policy refused'; END IF;
        IF EXISTS(SELECT FROM memory_jobs j WHERE j.binding_id=original.binding_id AND j.kind=original.kind
            AND j.reference->'sources' @> jsonb_build_array(jsonb_build_object('family','capture','id',part::text))
            AND j.id<>failed_job AND (j.state IN ('queued','running') OR (j.updated_at>original.updated_at AND j.state='succeeded')))
        THEN RAISE EXCEPTION 'part processed or pending'; END IF;
        -- Recheck the EX-228 publication rule before each part is made available.
        -- Later, differently chunked handoffs can cover this span even with a different ID.
        IF EXISTS (
            WITH source AS (
                SELECT h.*,s.session_id FROM memory_capture_handoffs h
                JOIN memory_capture_sources s ON s.id=h.source_id WHERE h.id=part
            ), covered AS (
                SELECT h.id,h.source_id,h.start_offset,h.end_offset,h.payload#>>'{handoff,summary}' AS body
                FROM source f JOIN memory_capture_sources s ON s.binding_id=original.binding_id AND s.session_id=f.session_id
                JOIN memory_capture_handoffs h ON h.source_id=s.id
                WHERE EXISTS (SELECT FROM memory_jobs ok WHERE ok.binding_id=original.binding_id AND ok.kind=original.kind
                    AND ok.state='succeeded' AND ok.updated_at>original.updated_at AND
                    (ok.reference->'sources' @> jsonb_build_array(jsonb_build_object('family','capture','id',h.id::text))
                     OR EXISTS (SELECT FROM memory_learning_queue q WHERE q.job_id=ok.id AND q.kind=ok.kind AND q.subject=h.id::text))
                    AND EXISTS (SELECT FROM memory_consolidation_decisions d JOIN memory_write_candidates c ON c.id=d.candidate_id
                        WHERE d.job_id=ok.id AND c.status IN ('promoted','merged')))
            )
            SELECT FROM source f WHERE EXISTS (SELECT FROM covered c WHERE c.id=f.id
                OR (f.payload#>>'{handoff,summary}'<>'' AND strpos(c.body,f.payload#>>'{handoff,summary}')>0))
                OR (f.end_offset>f.start_offset AND (SELECT range_agg(int8range(c.start_offset,c.end_offset,'[)'))
                    FROM covered c WHERE c.source_id=f.source_id AND c.end_offset>c.start_offset)
                    @> int8range(f.start_offset,f.end_offset,'[)'))
        ) THEN RAISE EXCEPTION 'part processed or pending'; END IF;
        options := coalesce(queue.payload,original.payload);
        IF options IS NULL OR options NOT IN ('{}'::jsonb,'{"binding_applicability":true}'::jsonb,'{"binding_applicability":false}'::jsonb) THEN
            RAISE EXCEPTION 'original capture options unavailable';
        END IF;
        IF queue.id IS NULL THEN
            INSERT INTO memory_learning_queue(id,binding_id,kind,subject,reference,payload,expires_at)
            VALUES(gen_random_uuid(),original.binding_id,original.kind,part::text,original.reference,options,clock_timestamp()+interval '7 days')
            RETURNING * INTO queue;
        ELSE
            UPDATE memory_learning_queue SET state='pending',job_id=NULL,attempts=attempts+1,
              reference=coalesce(original.reference,queue.reference),payload=options,
              available_at=clock_timestamp(),expires_at=clock_timestamp()+interval '7 days'
            WHERE id=queue.id RETURNING * INTO queue;
        END IF;
        -- Match jobs/learning.rs::key. The manifest and the pending row commit together.
        next_attempt := queue.attempts;
        next_key := substr(encode(sha256(convert_to(format('memory-learning.v1:%s:%s:%s%s',
            queue.kind,queue.binding_id,queue.id,CASE WHEN next_attempt=0 THEN '' ELSE ':'||next_attempt END),'UTF8')),'hex'),1,32)::uuid;
        INSERT INTO memory_capture_recovery_parts(part_id,run_id,binding_id,old_job_id,queue_id,request_key)
        VALUES(part,recovery,original.binding_id,original.id,queue.id,next_key);
        RETURN 'enrolled';
    EXCEPTION WHEN raise_exception THEN
        GET STACKED DIAGNOSTICS refusal = MESSAGE_TEXT;
        IF refusal NOT IN ('original job unavailable','capture queue changed','source or policy refused',
                           'part processed or pending','original capture options unavailable') THEN RAISE; END IF;
        INSERT INTO memory_capture_recovery_refusals(part_id,run_id,old_job_id,reason)
        VALUES(part,recovery,failed_job,refusal);
        RETURN refusal;
    END;
END $$;
REVOKE ALL ON FUNCTION memory_enroll_capture_recovery(uuid,uuid,uuid) FROM PUBLIC;
