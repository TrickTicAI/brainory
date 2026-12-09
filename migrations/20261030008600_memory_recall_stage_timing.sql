-- Old observations remain unknown. New observations contain only fixed stage
-- names, durations and bounded attempt/deadline metadata; never query/content.
ALTER TABLE memory_recall_observations ADD COLUMN timing jsonb
 CHECK (timing IS NULL OR (jsonb_typeof(timing)='object' AND octet_length(timing::text)<=4096));
