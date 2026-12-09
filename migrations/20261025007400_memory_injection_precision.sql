-- Numeric delivery metadata only; older receipts retain NULL (unknown bytes).
ALTER TABLE memory_retrieval_receipts
 ADD COLUMN injection_bytes bigint CHECK (injection_bytes >= 0),
 ADD COLUMN injection_policy text;
