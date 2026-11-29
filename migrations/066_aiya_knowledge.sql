-- Aiya's knowledge base: learned answers. When Aiya does not know an answer it
-- uses an external brain (citizen-contributed AI resources) and remembers the answer.
CREATE TABLE IF NOT EXISTS aiya_knowledge (
    id TEXT PRIMARY KEY,
    question_norm TEXT NOT NULL,
    question TEXT NOT NULL,
    answer TEXT NOT NULL,
    source TEXT NOT NULL DEFAULT 'external',
    resource_id TEXT,
    hits INTEGER NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_aiya_knowledge_question
    ON aiya_knowledge (question_norm);