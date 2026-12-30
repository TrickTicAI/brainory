-- EX-309: tell the owner when a paid search provider refuses every call.
-- Additive: the previous release neither reads nor writes any of this.

-- "The last success" and "the first refusal since" are one index step each,
-- however long the provider has been refusing.
CREATE INDEX memory_provider_usage_outcome
    ON memory_provider_usage(tenant_id,surface,(assignment->>'provider'),state,created_at)
    WHERE surface IN ('memory.embedding','memory.rerank') AND state IN ('succeeded','failed');

-- The paid providers this account uses for search now that have refused at
-- least three calls over at least three minutes, with no successful call since.
-- A day after the last refusal nobody can say that it still refuses: a provider
-- that no lookup calls any more is no alarm. The next refusal brings it back.
--
-- A refusal is an answer of the provider itself: the call was sent, and came
-- back with a status that names credit, a limit or the key. A call this service
-- turned away was never sent. A slow or unreachable provider is not a refusal.
--
-- Only calls made in use count, for the refusals and for the success that ends
-- them. Those are the purposes listed here (memory_protocol jobs::Purpose). The
-- one left out is 'setup': it tries a key or a model that is not installed yet,
-- so it says nothing about the one in use.
--
-- Nothing from before the provider was last chosen counts either: going back to
-- a provider does not bring back what it did then. Memories can choose at
-- different times, so the first that still uses it decides.
CREATE FUNCTION memory_provider_refusals(p_account uuid)
RETURNS TABLE(surface text, provider text, since timestamptz, latest timestamptz, api_status int)
LANGUAGE sql STABLE AS $$
 WITH used AS (
  SELECT a.surface,a.active#>>'{selection,provider}' AS provider,min(coalesce(a.active_checked_at,'-infinity')) AS chosen
  FROM memory_provider_assignments a JOIN memory_facade_bindings b ON b.id=a.binding_id
  WHERE b.account_id=p_account AND b.revoked_at IS NULL AND a.surface IN ('memory.embedding','memory.rerank')
   AND a.active#>>'{selection,placement}'='cloud'
  GROUP BY 1,2
 )
 SELECT used.surface,used.provider,early.times[1],late.created_at,late.api_status
 FROM used
 CROSS JOIN LATERAL (
  SELECT greatest(used.chosen,max(u.created_at)) AS at FROM memory_provider_usage u
  WHERE u.tenant_id=p_account AND u.surface=used.surface AND u.assignment->>'provider'=used.provider AND u.state='succeeded'
   AND u.surface IN ('memory.embedding','memory.rerank') AND u.purpose IN ('recall','learning','replay','management')
 ) good
 CROSS JOIN LATERAL (
  SELECT array_agg(first.created_at ORDER BY first.created_at) AS times FROM (
   SELECT u.created_at FROM memory_provider_usage u
   WHERE u.tenant_id=p_account AND u.surface=used.surface AND u.assignment->>'provider'=used.provider AND u.state='failed'
    AND u.surface IN ('memory.embedding','memory.rerank') AND u.purpose IN ('recall','learning','replay','management') AND u.created_at>good.at
    AND u.attempts>0 AND u.failure->>'class' IN ('quota','credentials') AND u.failure->>'api_status' IN ('401','402','403','429')
   ORDER BY u.created_at LIMIT 3) first
 ) early
 CROSS JOIN LATERAL (
  SELECT u.created_at,(u.failure->>'api_status')::int AS api_status FROM memory_provider_usage u
  WHERE u.tenant_id=p_account AND u.surface=used.surface AND u.assignment->>'provider'=used.provider AND u.state='failed'
   AND u.surface IN ('memory.embedding','memory.rerank') AND u.purpose IN ('recall','learning','replay','management') AND u.created_at>good.at
   AND u.attempts>0 AND u.failure->>'class' IN ('quota','credentials') AND u.failure->>'api_status' IN ('401','402','403','429')
  ORDER BY u.created_at DESC LIMIT 1
 ) late
 WHERE cardinality(early.times)=3 AND late.created_at>=early.times[1]+interval '3 minutes'
  AND late.created_at>now()-interval '24 hours'
$$;
