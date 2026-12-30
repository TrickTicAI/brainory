-- EX-309: a synthetic account at the size of the largest live one. No real content.
-- Every choice comes from hashtext of a row number, so two loads are identical.
-- mem309.events lookups are spread over the 28 days before mem309.now. A quarter is
-- in the window, and about 45% belong to project 1. The live size is 60000.
-- A disposable database of its own: only the rows matter, not how they got there.
DO $$ DECLARE c record; BEGIN
 FOR c IN SELECT conrelid::regclass AS t,conname FROM pg_constraint WHERE contype='f' AND conrelid::regclass::text LIKE 'memory\_%' LOOP
  EXECUTE format('ALTER TABLE %s DROP CONSTRAINT %I',c.t,c.conname);
 END LOOP;
 FOR c IN SELECT DISTINCT tgrelid::regclass AS t FROM pg_trigger WHERE NOT tgisinternal AND tgrelid::regclass::text LIKE 'memory\_%' LOOP
  EXECUTE format('ALTER TABLE %s DISABLE TRIGGER USER',c.t);
 END LOOP;
END $$;
CREATE FUNCTION pg_temp.pick(seed text, n bigint, of int) RETURNS int LANGUAGE sql IMMUTABLE AS
 $$ SELECT (((hashtext(seed||n::text)::bigint % of)+of) % of)::int $$;
CREATE FUNCTION pg_temp.uid(kind text, n bigint) RETURNS uuid LANGUAGE sql IMMUTABLE AS $$ SELECT md5('mem309:'||kind||':'||n)::uuid $$;
CREATE TEMP TABLE size ON COMMIT DROP AS SELECT current_setting('mem309.events')::int AS events,current_setting('mem309.now')::timestamptz AS now;
INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES(pg_temp.uid('v',1),pg_temp.uid('inst',1),'http://fixture.invalid',1);
INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id)
 SELECT pg_temp.uid('a',n),pg_temp.uid('u',n),pg_temp.uid('v',1),'owner-'||n FROM generate_series(1,2) n;
-- Binding 0 is the owner's global memory, 1..12 projects, 13 another account's.
INSERT INTO memory_facade_bindings(id,account_id,repository_id,scope_type,upstream_project_id,revision)
 SELECT pg_temp.uid('b',n),pg_temp.uid('a',CASE WHEN n=13 THEN 2 ELSE 1 END),CASE WHEN n>0 THEN pg_temp.uid('repo',n) END,CASE WHEN n=0 THEN 'global_user' ELSE 'project' END,'project-'||n,1 FROM generate_series(0,13) n;
INSERT INTO memory_item_store_state(binding_id,fixture_only,policy_epochs,permission_revision,mode,paused,restore_ready,deletion_watermark)
 SELECT pg_temp.uid('b',n),true,ARRAY[1,1,1]::bigint[],1,'learn',false,true,0 FROM generate_series(0,13) n;
INSERT INTO memory_facade_grants(id,binding_id,actor_id,actor_kind,token_hash,credential_id,capabilities,sensitivities,read_only,revision,expires_at)
 SELECT pg_temp.uid('g',n),pg_temp.uid('b',n),pg_temp.uid('actor',1),'agent','synthetic-'||n,pg_temp.uid('cred',n),ARRAY['recall'],ARRAY['normal'],false,1,'infinity' FROM generate_series(0,13) n;
-- Items: a third global, the rest in the projects.
INSERT INTO memory_item_versions(tenant_id,binding_id,id,lineage_id,revision,recorded_from,created_at,is_latest,status,sensitivity,applicability_key,payload)
 SELECT pg_temp.uid('a',1),pg_temp.uid('b',CASE WHEN n%3=0 THEN 0 ELSE 1+n%12 END),'item-'||n,pg_temp.uid('l',n),1+(n%7=0)::int,s.now-(n%40)*interval '1 day',s.now-(n%40)*interval '1 day',true,
  CASE WHEN n%53=0 THEN 'deleted' WHEN n%31=0 THEN 'archived' ELSE 'active' END,'normal',pg_temp.uid('l',n),CASE WHEN n%61<>0 THEN '{"synthetic":true}'::jsonb END
 FROM size s, generate_series(1,greatest(60,s.events*15000/60000)) n;
-- One session is about twenty lookups of one project. Each half of it has an id.
CREATE TEMP TABLE lookup ON COMMIT DROP AS
 SELECT n,1+greatest(0,pg_temp.pick('project',n/20,20)-8) AS project,n/20 AS session,s.now-(n::float8/s.events)*interval '28 days'-interval '1 second' AS at,
  pg_temp.pick('auto',n,10)<9 AS hook,pg_temp.pick('event',n,25)>0 AS composed,pg_temp.pick('conf',n,12)>0 AS confirmed
 FROM size s, generate_series(1,s.events) n;
INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage,excluded,internal,erased,registered_at)
 SELECT pg_temp.uid('s',session),pg_temp.uid('b',project),pg_temp.uid('actor',1),pg_temp.uid('ps',session),pg_temp.uid('host',1),pg_temp.uid('w',1),pg_temp.uid('repo',project),'{}','claude',pg_temp.uid('i',session),pg_temp.uid('sl',session),
  session%41=0,session%43=0,session%47=0,min(at)-interval '1 minute' FROM lookup WHERE session%9<>0 GROUP BY session,project;
-- A few global halves have a source of their own, also one in a second project.
INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage,excluded,internal,erased,registered_at)
 SELECT pg_temp.uid('gs',session),pg_temp.uid('b',CASE WHEN session%2=0 THEN 0 ELSE 1+(project%12) END),pg_temp.uid('actor',1),pg_temp.uid(CASE WHEN session%4<2 THEN 'gs' ELSE 'ps' END,session),pg_temp.uid('host',1),pg_temp.uid('w',1),pg_temp.uid('repo',project),'{}','claude',pg_temp.uid('gi',session),pg_temp.uid('gl',session),
  false,session%29=0,false,min(at)+interval '1 minute' FROM lookup WHERE session%13=0 GROUP BY session,project;
INSERT INTO memory_capture_handoffs(id,source_id,admission_id,generation,start_offset,end_offset,phase,payload,created_at)
 SELECT pg_temp.uid('h',session),pg_temp.uid('s',session),pg_temp.uid('s',session),pg_temp.uid('s',session),0,1,'final',CASE WHEN session%37<>0 THEN '{}'::jsonb END,max(at)+interval '1 minute' FROM lookup WHERE session%9<>0 GROUP BY session;
INSERT INTO memory_recall_events(id,ticket_hash,account_id,binding_id,actor_id,client_event_id,automatic,diagnostic,expected_legs,created_at,acknowledged_at)
 SELECT pg_temp.uid('e',n),'t'||n,pg_temp.uid('a',1),pg_temp.uid('b',project),pg_temp.uid('actor',1),pg_temp.uid('ce',n),hook,n%71=0,2,at,at FROM lookup WHERE composed;
INSERT INTO memory_recall_event_legs(event_id,binding_id,actor_id,session_id,created_at,grant_revision,binding_revision,fence)
 SELECT pg_temp.uid('e',n),pg_temp.uid('b',CASE WHEN g THEN 0 ELSE project END),pg_temp.uid('actor',1),pg_temp.uid(CASE WHEN g THEN 'gs' ELSE 'ps' END,session),at,1+(n%83=0)::int,1,
  jsonb_build_object('policy_epochs',ARRAY[1,1,1],'permission_revision',1,'deletion_watermark',(n%89=0)::int) FROM lookup, unnest(ARRAY[false,true]) g WHERE composed;
INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,selection,invalidated,created_at,session_id,hook,learning_allowed,withheld,traffic,injection_bytes,automatic_skip_reason,composition_id,emitted_positions,confirmed_at,query_text,snapshot,rerank_timeout)
 SELECT pg_temp.uid(CASE WHEN g THEN 'gr' ELSE 'pr' END,n),pg_temp.uid('b',CASE WHEN g THEN 0 ELSE project END),pg_temp.uid('actor',1),
  CASE WHEN n%67=0 THEN 'internal' ELSE 'recall' END,1,
  CASE WHEN n%59<>0 THEN picks.items END,n%73=0,at,
  CASE WHEN n%31<>0 THEN pg_temp.uid(CASE WHEN g THEN 'gs' ELSE 'ps' END,session) END,hook,n%23<>0,n%79=0,
  CASE WHEN n%19=0 THEN 'probe' END,CASE WHEN n%5<>0 THEN 100+n%900 END,CASE WHEN hook AND n%11=0 THEN 'task_unchanged' END,
  CASE WHEN composed THEN pg_temp.uid('e',n) END,
  CASE WHEN confirmed THEN picks.shown END,CASE WHEN confirmed THEN at+interval '1 second' END,
  repeat('synthetic question ',40),jsonb_build_object('filler',repeat(md5(n::text),120)),n%97=0
 FROM lookup, unnest(ARRAY[false,true]) g, size s,
 LATERAL (SELECT coalesce(jsonb_agg(jsonb_build_object('id','item-'||i.k,'revision',1+(i.k%7=0)::int,'score',0.5) ORDER BY i.pos),'[]') AS items,
   coalesce(array_agg(i.pos ORDER BY i.pos) FILTER(WHERE pg_temp.pick('shown',n*10+i.pos,4)>0),'{}')::int[] AS shown
   FROM (SELECT pos,CASE WHEN g THEN 3*(1+pg_temp.pick('gi',n*10+pos,greatest(60,s.events*15000/60000)/3)) ELSE 1+pg_temp.pick('pi',n*10+pos,greatest(60,s.events*15000/60000)) END AS k FROM generate_series(1,pg_temp.pick('count',n*2+g::int,8)) pos) i) picks;
-- What the outcome grading wrote: proxies for most items, a verdict for some.
INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id,handoff_id,recorded_at,excluded)
 SELECT md5(r.id::text||(item->>'id')||src)::uuid,r.binding_id,pg_temp.uid('a',1),r.id,item->>'id',(item->>'revision')::bigint-(k%101=0)::int,src,v.signal,
  CASE v.signal WHEN 'positive' THEN 1 WHEN 'negative' THEN -1 ELSE 0 END,r.actor_id,
  CASE WHEN src<>'explicit.v1' AND l.session%9<>0 THEN pg_temp.uid('h',l.session) END,l.at+(1+k%72)*interval '20 minutes',k%103=0
 FROM lookup l CROSS JOIN unnest(ARRAY[false,true]) g JOIN memory_retrieval_receipts r ON r.id=pg_temp.uid(CASE WHEN g THEN 'gr' ELSE 'pr' END,l.n)
 CROSS JOIN LATERAL jsonb_array_elements(coalesce(r.selection,'[]')) WITH ORDINALITY e(item,pos)
 CROSS JOIN unnest(ARRAY['implicit.v2','judged.v1','explicit.v1','repeat_recall.v1']) WITH ORDINALITY o(src,o)
 CROSS JOIN LATERAL (SELECT pg_temp.pick('fb'||src,l.n*20+e.pos*2+g::int,100000) AS k) h
 CROSS JOIN LATERAL (SELECT (ARRAY['positive','negative','mixed','unknown'])[1+k%4] AS signal) v
 WHERE k%100 < (ARRAY[70,25,3,10])[o] ON CONFLICT DO NOTHING;
INSERT INTO memory_write_candidates(id,tenant_id,binding_id,actor_id,credential_id,sensitivity,lineages,source_incarnations,payload,created_at)
 SELECT 'c-'||n,pg_temp.uid('a',1),pg_temp.uid('b',l.project),pg_temp.uid('actor',1),pg_temp.uid('cred',1),'normal','{}',ARRAY[pg_temp.uid('i',l.session)],
  '{"proposal":{"record":{"created_by_actor_type":"agent"}}}',l.at FROM lookup l WHERE n%17=0;
