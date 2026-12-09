-- EX-203: owner rules are shown whole at a task start (about 600 characters
-- each), and twelve of them need about 8,000 bytes. This widens the upper
-- bound of the owner's rules allowance from 4,000 to 8,000 bytes. No row is
-- changed: serving stays as the owner set it until the owner raises it.
ALTER TABLE memory_rule_settings DROP CONSTRAINT memory_rule_settings_max_bytes_check;
ALTER TABLE memory_rule_settings
    ADD CONSTRAINT memory_rule_settings_max_bytes_check CHECK (max_bytes BETWEEN 512 AND 8000);
