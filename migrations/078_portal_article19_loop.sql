-- Article 19: portal citizenship stays a candidate until the declared
-- contribution is fulfilled. POST /api/application writes `candidates`
-- (see 040_candidates.sql). No CHECK on status there (role/mayor use
-- Active/Approved/timed_out too), so we only add columns + widen the
-- unique "one active app per email" index.
-- 063_application_fulfillment.sql already added fulfilled_at on
-- citizenship_applications — a different table. Do not touch it.

ALTER TABLE candidates
  ADD COLUMN IF NOT EXISTS fulfilled_at TIMESTAMPTZ;
ALTER TABLE candidates
  ADD COLUMN IF NOT EXISTS fulfillment_note TEXT;
ALTER TABLE candidates
  ADD COLUMN IF NOT EXISTS fulfillment_url TEXT;

DROP INDEX IF EXISTS idx_candidates_email_kind_active;
CREATE UNIQUE INDEX IF NOT EXISTS idx_candidates_email_kind_active
    ON candidates (lower(email), kind)
    WHERE email IS NOT NULL
      AND status IN (
        'pending',
        'confirmed',
        'awaiting_contribution',
        'fulfilled'
      );
