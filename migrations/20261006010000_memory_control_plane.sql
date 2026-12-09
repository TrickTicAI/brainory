-- Content-free restrictive policy receipts. Applying the schema neither
-- selects the owned authority nor enables learning or any production writer.
CREATE TABLE memory_control_restrictions (
 binding_id uuid NOT NULL REFERENCES memory_item_store_state(binding_id),
 actor_id uuid NOT NULL,
 authority_epoch bigint NOT NULL CHECK(authority_epoch > 0),
 grant_revision bigint NOT NULL CHECK(grant_revision > 0),
 binding_revision bigint NOT NULL CHECK(binding_revision > 0),
 request_id uuid NOT NULL,
 request jsonb NOT NULL CHECK(jsonb_typeof(request)='object'),
 receipt jsonb NOT NULL CHECK(jsonb_typeof(receipt)='object'),
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(binding_id,actor_id,request_id)
);
