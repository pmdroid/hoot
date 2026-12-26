ALTER TABLE public.workspace
    ALTER COLUMN question_micros DROP NOT NULL,
    ALTER COLUMN question_micros DROP DEFAULT,
    ALTER COLUMN question_secs DROP NOT NULL,
    ALTER COLUMN question_secs DROP DEFAULT,
    ADD COLUMN question_turns integer
        CONSTRAINT workspace_question_turns_check CHECK (question_turns BETWEEN 1 AND 10000);

UPDATE public.workspace SET question_micros = NULL WHERE question_micros = 5000000;
UPDATE public.workspace SET question_secs = NULL WHERE question_secs = 900;
