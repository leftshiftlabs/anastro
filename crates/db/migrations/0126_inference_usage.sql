-- Plan usage read from the provider's own usage endpoint (§17.3): its windows
-- and reset credits, or why it couldn't be read. `limits` keeps what responses
-- report. A reset redemption keeps its request ID until the provider answers.
alter table inference.accounts
    add column usage jsonb,
    add column usage_probed_at timestamptz,
    add column pending_reset jsonb;
