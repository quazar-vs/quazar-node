-- Candidate has no quasi balance: Svod earnings are recorded in svod_ledger only
-- and credited to the balance once, upon citizenship (balance_opened_at marker).

ALTER TABLE citizens ADD COLUMN IF NOT EXISTS balance_opened_at TIMESTAMPTZ;

-- Existing citizens keep their balances; mark them opened so the one-time
-- transfer of Svod earnings never double-credits them later.
UPDATE citizens c
SET balance_opened_at = NOW()
WHERE c.role <> 'Candidate'
  AND c.balance_opened_at IS NULL
  AND EXISTS (SELECT 1 FROM balances b WHERE b.citizen_id = c.id);

-- Candidates must not hold a balance: drop any rows created by the old flow.
DELETE FROM balances b
USING citizens c
WHERE b.citizen_id = c.id AND c.role = 'Candidate';