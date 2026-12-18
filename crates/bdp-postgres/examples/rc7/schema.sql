CREATE SCHEMA rc7;
CREATE TABLE rc7.packages (
    uri text PRIMARY KEY, definition jsonb NOT NULL
);
CREATE TABLE rc7.types (
    uri text REFERENCES rc7.packages, name text, shape jsonb NOT NULL,
    PRIMARY KEY (uri,name)
);
CREATE TABLE rc7.catalog (
    scope text PRIMARY KEY, generation bigint NOT NULL, bindings jsonb NOT NULL
);
CREATE TABLE rc7.history (
    scope text REFERENCES rc7.catalog, id text, rev bigint, uri text NOT NULL,
    name text NOT NULL, body jsonb NOT NULL, retired boolean NOT NULL,
    PRIMARY KEY (scope,id,rev), FOREIGN KEY (uri,name) REFERENCES rc7.types
);
CREATE TABLE rc7.replays (
    scope text REFERENCES rc7.catalog, viewer text, key text,
    request jsonb NOT NULL, reply jsonb NOT NULL, PRIMARY KEY(scope,viewer,key)
);

CREATE VIEW rc7.versions AS
SELECT h.*, t.shape,
    jsonb_build_object('id',id,'rev',rev,'type',jsonb_build_object('authority',uri,'type',name),
      'body',body,'retired',retired)
    || CASE WHEN jsonb_typeof(body->(shape->>'titleProperty'))='string'
                 AND body->>(shape->>'titleProperty') <> ''
            THEN jsonb_build_object('title',body->(shape->>'titleProperty'))
            ELSE '{}'::jsonb END
    || CASE WHEN jsonb_typeof(body->(shape->>'bodyProperty'))='string'
            THEN jsonb_build_object('bodyText',body->(shape->>'bodyProperty'))
            ELSE '{}'::jsonb END AS doc
FROM rc7.history h JOIN rc7.types t USING(uri,name);

CREATE VIEW rc7.heads AS
SELECT DISTINCT ON(scope,id) * FROM rc7.versions ORDER BY scope,id,rev DESC;

-- NULL filter is unfiltered. Both read selection and mutation guards use this function.
CREATE FUNCTION rc7.matches(shape jsonb, predicate jsonb) RETURNS boolean
LANGUAGE sql IMMUTABLE AS $$
    SELECT predicate IS NULL OR (
        CASE WHEN predicate->>'match'='exact'
          THEN shape->'ancestors'->0 = predicate->'type'
          ELSE shape->'ancestors' @> jsonb_build_array(predicate->'type')
        END <> (predicate->>'negate')::boolean
    )
$$;
