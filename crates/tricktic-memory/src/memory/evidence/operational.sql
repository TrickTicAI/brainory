SELECT * FROM (
 SELECT c.id,jsonb_build_object('kind','pointer_command','id',c.id,'item_ids',jsonb_build_array(c.item_id),'revision',c.item_revision,'host_id',c.host_id,'host_revision',c.host_revision,'state',c.state,'created_at',c.created_at,'payload',jsonb_build_object('request',c.request-'root','result',c.result),'external_reference','host_root_requires_owner_rebinding') AS value
 FROM memory_pointer_commands c WHERE c.binding_id=$1
 UNION ALL
 SELECT o.id,jsonb_build_object('kind','procedure_outcome','id',o.id,'item_ids',jsonb_build_array(o.item_id),'revision',o.item_revision,'actor_id',o.actor_id,'created_at',o.created_at,'payload',jsonb_build_object('outcome',o.outcome,'evidence',o.evidence))
 FROM memory_procedure_outcomes o WHERE o.binding_id=$1
) x WHERE ($2::uuid IS NULL OR id>$2) ORDER BY id LIMIT 51
