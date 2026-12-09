SELECT * FROM (
 SELECT r.id,jsonb_build_object('kind','recall_evidence','id',r.id,'ceiling',r.snapshot#>'{scope,sensitivities}','item_ids',coalesce((SELECT jsonb_agg(s->'id') FROM jsonb_array_elements(r.selection) s),'[]'),
 'created_at',r.created_at,'payload',jsonb_build_object('query',r.recall_request,'snapshot',r.snapshot,'purpose',r.purpose,'invalidated',r.invalidated,'selection',r.selection,'feedback',
 (SELECT jsonb_agg(to_jsonb(f)-'query_cluster') FROM memory_feedback_eligible f WHERE f.receipt_id=r.id))) AS value
 FROM memory_retrieval_receipts r WHERE r.binding_id=$1
 UNION ALL
 SELECT md5(c.id::text||':'||c.revision::text)::uuid,jsonb_build_object('kind','recall_case','id',c.id,'revision',c.revision,'ceiling',c.snapshot#>'{scope,sensitivities}','item_ids',to_jsonb(c.source_ids),'payload',to_jsonb(c))
 FROM memory_quality_cases c WHERE c.binding_id=$1
 UNION ALL
 SELECT r.id,jsonb_build_object('kind','case_replay','id',r.id,'item_ids',to_jsonb(c.source_ids),'ceiling',c.snapshot#>'{scope,sensitivities}','payload',to_jsonb(r))
 FROM memory_quality_case_replays r JOIN memory_quality_cases c ON c.id=r.case_id AND c.revision=r.case_revision WHERE c.binding_id=$1
 UNION ALL
 SELECT a.job_id,jsonb_build_object('kind','promotion_audit','id',a.job_id,'item_ids',to_jsonb(a.item_ids),'payload',to_jsonb(a))
 FROM memory_promotion_audits a WHERE a.binding_id=$1
 UNION ALL
 SELECT j.job_id,jsonb_build_object('kind','candidate_judgment','id',j.job_id,'records',jsonb_build_array(c.payload#>'{proposal,record}'),'payload',to_jsonb(j))
 FROM memory_candidate_judgments j JOIN memory_write_candidates c ON c.id=j.candidate_id WHERE j.binding_id=$1
 UNION ALL
 SELECT e.receipt_id,jsonb_build_object('kind','effect_receipt','id',e.receipt_id,'item_ids',to_jsonb(e.item_ids),'payload',to_jsonb(e)-'digest'-'request_key')
 FROM memory_effect_receipts e WHERE e.binding_id=$1
 UNION ALL
 SELECT r.id,jsonb_build_object('kind','quality_run','id',r.id,'payload',to_jsonb(r)) FROM memory_quality_runs r WHERE r.binding_id=$1
 UNION ALL
 SELECT i.id,jsonb_build_object('kind','implicit_calibration','id',i.id,'payload',to_jsonb(i)) FROM memory_implicit_calibrations i WHERE i.binding_id=$1
 UNION ALL
 SELECT e.id,jsonb_build_object('kind','maintenance_evidence','id',e.id,'item_ids',jsonb_build_array(e.item_id),'payload',to_jsonb(e)) FROM memory_maintenance_evidence e WHERE e.binding_id=$1
 UNION ALL
 SELECT md5(q.handoff_id::text||q.receipt_id::text||q.item_id)::uuid,jsonb_build_object('kind','judge_queue','item_ids',jsonb_build_array(q.item_id),'payload',to_jsonb(q)) FROM memory_feedback_judge_queue q WHERE q.binding_id=$1
 UNION ALL
 SELECT md5(q.binding_id::text||':schedule')::uuid,jsonb_build_object('kind','schedule','ceiling',q.scope->'sensitivities','payload',to_jsonb(q),'restore_requires_owner_rebinding',true) FROM memory_quality_schedules q WHERE q.binding_id=$1
 UNION ALL
 SELECT md5(a.binding_id::text||':alarm:'||a.id::text)::uuid,jsonb_build_object('kind','alarm_history','payload',to_jsonb(a)) FROM memory_quality_alarm_events a WHERE a.binding_id=$1
 UNION ALL
 SELECT md5(a.binding_id::text||':alarm:'||a.code)::uuid,jsonb_build_object('kind','alarm','payload',to_jsonb(a)) FROM memory_quality_alarms a WHERE a.binding_id=$1
 UNION ALL
 SELECT md5(s.binding_id::text||':scorecard:'||s.day::text)::uuid,jsonb_build_object('kind','scorecard','day',s.day,'payload',to_jsonb(s)) FROM memory_scorecards s WHERE s.binding_id=$1
) x WHERE ($2::uuid IS NULL OR id>$2) ORDER BY id LIMIT 51
