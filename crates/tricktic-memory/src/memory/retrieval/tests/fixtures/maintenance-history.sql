-- EX-311: a synthetic history the size of the live global memory. Settings:
-- mem311.binding, mem311.tenant, mem311.actor, mem311.receipts. The items are the
-- binding's latest versions. Everything is derived from row numbers, so two
-- bindings given the same items get the same history.
DO $$
DECLARE
 b uuid := current_setting('mem311.binding');
 t uuid := current_setting('mem311.tenant');
 a uuid := current_setting('mem311.actor');
 receipts int := current_setting('mem311.receipts');
 sessions int := greatest(receipts/15,20);
 fence jsonb;
 items jsonb[];
BEGIN
 SELECT jsonb_build_object('policy_epochs',policy_epochs,'permission_revision',permission_revision,'deletion_watermark',deletion_watermark)
  INTO fence FROM memory_item_store_state WHERE binding_id=b;
 CREATE TEMP TABLE item ON COMMIT DROP AS
  SELECT row_number() OVER (ORDER BY id)-1 AS n,id,revision
  FROM memory_item_versions WHERE binding_id=b AND is_latest AND status='active';
 CREATE INDEX ON item(n);
 ANALYZE item;
 SELECT array_agg(jsonb_build_object('id',id,'revision',revision,'section','task') ORDER BY n) INTO items FROM item;
 CREATE TEMP TABLE sess ON COMMIT DROP AS
  SELECT n,md5(b::text||':session:'||n)::uuid AS id FROM generate_series(0,sessions-1) n;
 -- One session in 25 is excluded, internal or erased.
 INSERT INTO memory_capture_sources(id,binding_id,actor_id,session_id,host_id,workspace_id,repository_id,observation,agent,incarnation,lineage,excluded,internal,erased)
  SELECT id,b,a,id,id,id,id,'{}','claude',id,id,n%75=1,n%75=2,n%75=3 FROM sess;
 -- r: minutes back over 100 days; every fourth is an automatic, composed lookup.
 CREATE TEMP TABLE receipt ON COMMIT DROP AS
  SELECT n,md5(b::text||':receipt:'||n)::uuid AS id,n%4=0 AS hook,
   statement_timestamp()-interval '1 hour'-n*(interval '100 days'/receipts) AS at,
   md5(b::text||':session:'||(n*sessions/receipts))::uuid AS session
  FROM generate_series(0,receipts-1) n;
 ANALYZE receipt;
 INSERT INTO memory_recall_events(id,ticket_hash,account_id,binding_id,actor_id,client_event_id,automatic,diagnostic,expected_legs,created_at,acknowledged_at)
  SELECT id,'x',t,b,a,id,true,n%97=5,1,at,at FROM receipt WHERE hook;
 INSERT INTO memory_recall_event_legs(event_id,binding_id,actor_id,session_id,created_at,grant_revision,binding_revision,fence)
  SELECT id,b,a,session,at,1,1,fence FROM receipt WHERE hook;
 -- Eight items each: one of the 12 delivered nearly always, the rest spread
 -- with a preference for low numbers, and some items never.
 INSERT INTO memory_retrieval_receipts(id,binding_id,actor_id,purpose,source_revision,selection,invalidated,created_at,learning_allowed,withheld,hook,session_id,composition_id,query_cluster,emitted_positions,confirmed_at)
  SELECT r.id,b,a,CASE WHEN n%50=7 THEN 'recall_test' ELSE 'recall' END,1,s.selection,n%61=9,r.at,n%53<>11,n%67=13,r.hook,r.session,
   CASE WHEN r.hook THEN r.id END,'cluster-'||n%400,
   CASE WHEN r.hook AND n%9<>2 THEN CASE WHEN n%5=1 THEN ARRAY[1,2,3] ELSE ARRAY[1,2,3,4,5,6,7,8] END END,
   CASE WHEN r.hook AND n%9<>2 THEN r.at+interval '5 seconds' END
  FROM receipt r CROSS JOIN LATERAL (
   SELECT jsonb_agg(items[1+CASE WHEN k<2 THEN (r.n+k*5)%12
     ELSE floor(cardinality(items)*0.9*power(((r.n*7919::bigint+k*104729)%10007)/10007.0,2))::int END] ORDER BY k) AS selection
   FROM generate_series(0,7) k) s;
 ANALYZE memory_retrieval_receipts;
 -- 40,000 observations of which about 1,460 vote, on items that were delivered.
 INSERT INTO memory_feedback(id,binding_id,tenant_id,receipt_id,item_id,item_revision,source,signal,score,actor_id,recorded_at)
  SELECT md5(b::text||':feedback:'||r.n||':'||e.pos||':'||kind)::uuid,b,t,r.id,e.item->>'id',(e.item->>'revision')::bigint,kind,
   signal,CASE signal WHEN 'positive' THEN 1 WHEN 'negative' THEN -1 ELSE 0 END,a,r.at+interval '1 hour'
  FROM receipt r JOIN memory_retrieval_receipts m ON m.id=r.id
  CROSS JOIN LATERAL jsonb_array_elements(m.selection) WITH ORDINALITY e(item,pos)
  JOIN item i ON i.id=e.item->>'id'
  CROSS JOIN LATERAL (
   SELECT 'implicit.v2' AS kind,CASE WHEN r.n%3=0 THEN 'positive' ELSE 'unknown' END AS signal WHERE (r.n+e.pos)%14=0
   UNION ALL SELECT 'judged.v1',CASE WHEN i.n%4=0 THEN 'positive' ELSE 'negative' END WHERE (r.n*8+e.pos)%400=3
   UNION ALL SELECT 'explicit.v1',CASE WHEN i.n%5=0 THEN 'positive' ELSE 'negative' END WHERE (r.n*8+e.pos)%6000=3
  ) f
  ON CONFLICT DO NOTHING;
END $$;
