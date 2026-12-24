-- The Forge named by the newest JUnit upload of a Repo (issue 463).
--
-- A JUnit upload may name its Forge kind and web base as optional metadata.
-- The Repo keeps the newest upload that named a Forge, so source links resolve
-- without a stored Report and a late-processed old Report cannot overwrite it.
-- The pair and kind carry the same rules as the manual Source forge columns.

ALTER TABLE public.repos ADD COLUMN upload_forge_kind character varying(16);
ALTER TABLE public.repos ADD COLUMN upload_forge_address text;
ALTER TABLE ONLY public.repos
    ADD CONSTRAINT ck_repos_upload_forge CHECK (((upload_forge_kind IS NULL) = (upload_forge_address IS NULL)));
ALTER TABLE ONLY public.repos
    ADD CONSTRAINT ck_repos_upload_forge_kind CHECK (((upload_forge_kind IS NULL) OR ((upload_forge_kind)::text = ANY (ARRAY['github'::text, 'gitlab'::text, 'forgejo'::text]))));
