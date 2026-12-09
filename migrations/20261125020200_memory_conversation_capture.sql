-- EX-202: the Writer reads a session's conversation in parts of up to 32,000
-- bytes and keeps every valid fact, up to ten per call (it kept three of
-- 4,800 keyword-picked bytes before). Widen only the size checks of a run and
-- its decisions; every other rule of these tables is unchanged.
DO $$
DECLARE c record;
BEGIN
  FOR c IN
    SELECT conrelid::regclass AS tbl, conname FROM pg_constraint
    WHERE contype = 'c'
      AND conrelid IN ('memory_consolidation_runs'::regclass, 'memory_consolidation_decisions'::regclass)
      AND (pg_get_constraintdef(oid) ~ '\m(fact_count|dropped|ordinal)\M'
           OR pg_get_constraintdef(oid) ~ 'octet_length\(\(?(snapshot|facts)\M')
  LOOP
    EXECUTE format('ALTER TABLE %s DROP CONSTRAINT %I', c.tbl, c.conname);
  END LOOP;
END $$;
ALTER TABLE memory_consolidation_runs
  ADD CONSTRAINT memory_consolidation_runs_fact_count_check CHECK (fact_count BETWEEN 0 AND 10),
  ADD CONSTRAINT memory_consolidation_runs_dropped_check CHECK (dropped BETWEEN 0 AND 32),
  ADD CONSTRAINT memory_consolidation_runs_snapshot_size CHECK (octet_length(snapshot::text) <= 131072),
  ADD CONSTRAINT memory_consolidation_runs_facts_size CHECK (octet_length(facts::text) <= 262144);
ALTER TABLE memory_consolidation_decisions
  ADD CONSTRAINT memory_consolidation_decisions_ordinal_check CHECK (ordinal BETWEEN -1 AND 9);
