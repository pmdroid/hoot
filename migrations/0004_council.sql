-- The model that gives feedback on drafts. NULL is the default, '' is off.
ALTER TABLE public.workspace RENAME COLUMN review_model_override TO council_model;
