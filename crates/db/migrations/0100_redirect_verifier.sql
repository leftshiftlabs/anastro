-- The redirect store's landing code (§11.5): made when the provider's
-- redirect lands, and given only to the browser that brought it (in the
-- apps' `anastro://` link, or shown for anastroctl). A claim needs it, so a
-- flow someone started and sent to another person's browser gets them
-- nothing. A wrong code spends the redirect.
alter table integrations.redirects add column verifier_hash bytea
    check (verifier_hash is null or octet_length(verifier_hash) = 32);
