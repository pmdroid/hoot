-- The Implementer's model. NULL uses the chat model. A job pins the model it
-- was admitted with, so changing this only affects later jobs.
ALTER TABLE public.workspace ADD COLUMN implementer_model text
    CHECK (implementer_model IS NULL OR implementer_model <> '');
