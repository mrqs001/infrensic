-- Applied only with --text-index. Syntax checked against the pinned build, 26.8.44.3.
-- The body is split on anything that is not a letter or a digit. Attribute values are
-- indexed whole, so a lookup matches a complete value and nothing shorter.

ALTER TABLE logs ADD INDEX IF NOT EXISTS body_text body TYPE text(tokenizer = 'splitByNonAlpha');

ALTER TABLE logs ADD INDEX IF NOT EXISTS attrs_text mapValues(attrs) TYPE text(tokenizer = 'array');
