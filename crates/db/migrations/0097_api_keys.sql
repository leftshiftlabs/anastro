-- API keys replace API tokens and service-account tokens (§18.2, §18.4).
-- A key is an Ed25519 key pair its client makes; only the public key (its
-- endpoint ID) is here, and it reaches the cluster over iroh as an enrolled
-- endpoint. A bearer token can't become a key, so the old ones go.
delete from auth.api_tokens;
alter table auth.api_tokens rename to api_keys;
alter table auth.api_keys drop column secret_hash;
alter table auth.api_keys add column endpoint_id text not null unique;
alter index auth.api_tokens_pkey rename to api_keys_pkey;
alter index auth.api_tokens_user_idx rename to api_keys_user_idx;
alter index auth.api_tokens_service_account_idx rename to api_keys_service_account_idx;
drop table auth.service_account_tokens;
