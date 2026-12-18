-- Also upgrade the playground database created by the sync-only example.
BEGIN;
CREATE TABLE IF NOT EXISTS issue_history (
    id bigint, rev bigint, fields jsonb NOT NULL, PRIMARY KEY(id, rev)
);
CREATE TABLE IF NOT EXISTS retired_issue (id bigint PRIMARY KEY, rev bigint NOT NULL);
CREATE OR REPLACE FUNCTION archive_issue() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO issue_history VALUES (OLD.id, OLD.rev, OLD.fields);
    IF TG_OP = 'DELETE' THEN
        INSERT INTO retired_issue VALUES (OLD.id, OLD.rev + 1);
    END IF;
    RETURN NULL;
END;
$$;
CREATE OR REPLACE TRIGGER archive_issue AFTER UPDATE OR DELETE ON issue
    FOR EACH ROW EXECUTE FUNCTION archive_issue();
COMMIT;
