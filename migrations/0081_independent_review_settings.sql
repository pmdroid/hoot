-- NULL inherits the operator default. The empty string explicitly disables review.
ALTER TABLE workspace ADD COLUMN review_model_override text;
