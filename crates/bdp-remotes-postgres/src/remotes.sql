-- Install once in a trusted database, separately from BDP data migrations.
-- Grant SELECT, INSERT, UPDATE to registry users, never schema ownership.
CREATE TABLE public.bdp_personal_remotes (
    owner_oid oid PRIMARY KEY,
    revision text NOT NULL,
    registry jsonb NOT NULL CHECK (jsonb_typeof(registry) = 'object')
);
REVOKE ALL ON public.bdp_personal_remotes FROM PUBLIC;
ALTER TABLE public.bdp_personal_remotes ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.bdp_personal_remotes FORCE ROW LEVEL SECURITY;
CREATE POLICY personal_registry ON public.bdp_personal_remotes
    USING (owner_oid = (SELECT oid FROM pg_catalog.pg_roles WHERE rolname=session_user))
    WITH CHECK (owner_oid = (SELECT oid FROM pg_catalog.pg_roles WHERE rolname=session_user));
