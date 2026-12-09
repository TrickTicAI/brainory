-- EX-79: a one-time import of built-in agent notes records the notes it
-- skipped because the agent already sees them (an active memory or a loaded
-- instruction). Existing receipts keep their dispositions; only the check widens.
ALTER TABLE memory_local_receipts
 DROP CONSTRAINT memory_local_receipts_disposition_check,
 ADD CONSTRAINT memory_local_receipts_disposition_check
  CHECK (disposition IN ('created','corrected','unchanged','archived','duplicate','instruction_duplicate'));
