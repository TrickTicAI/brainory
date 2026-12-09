-- EX-56: new projects copy the account default once; existing choices survive.
CREATE TABLE memory_account_causal_ab_defaults (
 account_id uuid PRIMARY KEY REFERENCES memory_facade_accounts(id),
 enabled boolean NOT NULL DEFAULT false,
 holdout_share double precision NOT NULL DEFAULT 0.1 CHECK(holdout_share BETWEEN 0.01 AND 0.5),
 revision bigint NOT NULL DEFAULT 1
);
CREATE TABLE memory_scorecard_schedule (
 binding_id uuid PRIMARY KEY REFERENCES memory_facade_bindings(id),
 day date NOT NULL DEFAULT ((now() AT TIME ZONE 'UTC')::date - 1),
 next_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 generation bigint NOT NULL DEFAULT 0,
 last_state text NOT NULL DEFAULT 'pending'
);
INSERT INTO memory_scorecard_schedule(binding_id) SELECT id FROM memory_facade_bindings WHERE revoked_at IS NULL;
CREATE FUNCTION memory_quality_new_binding() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
 IF NEW.scope_type='project' THEN
  INSERT INTO memory_causal_ab_settings(binding_id,enabled,holdout_share,last_state)
   SELECT NEW.id,enabled,holdout_share,CASE WHEN enabled THEN 'pending' ELSE 'disabled' END
   FROM memory_account_causal_ab_defaults WHERE account_id=NEW.account_id;
 END IF;
 INSERT INTO memory_scorecard_schedule(binding_id,day,next_at)
 VALUES(NEW.id,(NEW.registered_at AT TIME ZONE 'UTC')::date,
   date_trunc('day',NEW.registered_at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' + interval '1 day');
 RETURN NEW;
END $$;
CREATE TRIGGER memory_quality_new_binding AFTER INSERT ON memory_facade_bindings
 FOR EACH ROW EXECUTE FUNCTION memory_quality_new_binding();
