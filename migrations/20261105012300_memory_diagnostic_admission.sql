-- Content-free budget tombstones deliberately survive snapshot erasure.
ALTER TABLE memory_retrieval_receipts
    ADD COLUMN diagnostic_window bigint,
    ADD COLUMN diagnostic_admission text CHECK (diagnostic_admission IN
        ('reserved', 'skipped', 'duplicate', 'contended', 'exhausted', 'expired', 'unavailable'));
CREATE INDEX memory_diagnostic_reservations
    ON memory_retrieval_receipts(binding_id, diagnostic_window)
    WHERE diagnostic_admission = 'reserved';
