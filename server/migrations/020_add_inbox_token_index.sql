-- Every inbox submission looks its account up by the hash of its token, valid or
-- not, and without this that was a scan of the users table. Tokens are 32 random
-- bytes, so no two accounts can share a hash.

CREATE UNIQUE INDEX idx_users_inbox_token_hash ON users(inbox_token_hash)
    WHERE inbox_token_hash IS NOT NULL;
