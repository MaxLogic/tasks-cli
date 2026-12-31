-- Version 4. Count retained rows by credential, including rows that have
-- expired but have yet to be pruned. Statement triggers batch large purges.
-- Extending an expired nonce in place does not change its owner or the count.
CREATE TABLE replay_usage (
    credential_id text PRIMARY KEY REFERENCES credentials,
    entries bigint NOT NULL CHECK (entries >= 0)
);
INSERT INTO replay_usage SELECT credential_id, count(*) FROM replay_nonces GROUP BY credential_id;

CREATE FUNCTION account_replays() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='TRUNCATE' THEN
        DELETE FROM replay_usage;
    ELSIF NOT EXISTS (SELECT FROM changed) THEN
        RETURN NULL;
    ELSIF TG_OP='INSERT' THEN
        INSERT INTO replay_usage SELECT credential_id, count(*) FROM changed GROUP BY credential_id
        ON CONFLICT (credential_id) DO UPDATE SET entries=replay_usage.entries+EXCLUDED.entries;
    ELSIF TG_OP='DELETE' THEN
        UPDATE replay_usage u SET entries=entries-d.n
        FROM (SELECT credential_id, count(*) n FROM changed GROUP BY credential_id) d
        WHERE u.credential_id=d.credential_id;
        DELETE FROM replay_usage WHERE entries=0;
    END IF;
    RETURN NULL;
END $$;

CREATE TRIGGER count_replay_additions AFTER INSERT ON replay_nonces
    REFERENCING NEW TABLE AS changed FOR EACH STATEMENT EXECUTE FUNCTION account_replays();
CREATE TRIGGER count_replay_deletions AFTER DELETE ON replay_nonces
    REFERENCING OLD TABLE AS changed FOR EACH STATEMENT EXECUTE FUNCTION account_replays();
CREATE TRIGGER count_replay_reset AFTER TRUNCATE ON replay_nonces
    FOR EACH STATEMENT EXECUTE FUNCTION account_replays();
CREATE TRIGGER keep_replay_owner BEFORE UPDATE OF credential_id ON replay_nonces
    FOR EACH ROW WHEN (OLD.credential_id <> NEW.credential_id) EXECUTE FUNCTION reject_edit();

UPDATE tasks_schema SET version=4;
