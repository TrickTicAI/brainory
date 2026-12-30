-- Metered quantities survive response expiry. Historical calls have unknown usage.
ALTER TABLE memory_provider_usage ADD COLUMN billed_tokens jsonb;
