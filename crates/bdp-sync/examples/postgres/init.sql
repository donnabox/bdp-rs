-- One disposable database per service. Never recreate a missing journal on restart.
CREATE TABLE sync_identity (scope text PRIMARY KEY DEFAULT 'urn:uuid:' || gen_random_uuid()::text);
INSERT INTO sync_identity DEFAULT VALUES;
CREATE TABLE intent (key bytea PRIMARY KEY, fingerprint bytea NOT NULL, receipt bytea);
CREATE TABLE issue (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    fields jsonb NOT NULL,
    rev bigint NOT NULL DEFAULT 1,
    modified timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE TABLE link (
    src bigint REFERENCES issue,
    dst bigint REFERENCES issue,
    kind text,
    PRIMARY KEY (src,dst,kind),
    CHECK (src <> dst)
);
CREATE UNIQUE INDEX one_parent ON link(dst) WHERE kind='ParentChild';
CREATE INDEX incident ON link(dst);
CREATE INDEX inventory ON issue(modified);
CREATE VIEW observation AS
SELECT id, modified, jsonb_build_object(
    'ref', jsonb_build_object('id',id::text,'rev',rev::text),
    'fields', fields,
    'updatedAt', to_char(modified AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS"Z"'),
    'dependencies', COALESCE((
        SELECT jsonb_agg(jsonb_build_object(
            'kind',kind,
            'direction',CASE WHEN src=id THEN 'outgoing' ELSE 'incoming' END,
            'peer',jsonb_build_object('id',(CASE WHEN src=id THEN dst ELSE src END)::text)))
        FROM link WHERE src=id OR dst=id
    ), '[]'::jsonb)
)::text AS body FROM issue;
