-- Canon ст. 4 / ДНК §11: the Founder is also a citizen with a passport.
-- The seed record had passport_issued=TRUE but no passports row (legacy seed).
-- Issue the Founder's passport book: permanent (expires 2100-01-01), home city QZ-NODE-1.

INSERT INTO passports (id, citizen_id, issued_at, expires_at, is_valid, home_node_id)
SELECT
    'passport-founder-qz1',
    c.id,
    EXTRACT(EPOCH FROM NOW())::BIGINT,
    4102444800, -- 2100-01-01 UTC: Founder passport does not lapse with ordinary terms
    TRUE,
    COALESCE(NULLIF(btrim(c.home_node_id), ''), 'QZ-NODE-1')
FROM citizens c
WHERE c.name = 'successful'
ON CONFLICT (id) DO NOTHING;

UPDATE citizens
SET passport_issued = TRUE,
    passport_expires = 4102444800,
    identity_verified = TRUE,
    status = 'active'
WHERE name = 'successful';

INSERT INTO city_passes (id, citizen_id, passport_id, node_id, kind, status, issued_by, issued_at, expires_at)
SELECT
    'pass_home_passport-founder-qz1',
    c.id,
    'passport-founder-qz1',
    COALESCE(NULLIF(btrim(c.home_node_id), ''), 'QZ-NODE-1'),
    'home', 'active', 'aiya',
    EXTRACT(EPOCH FROM NOW())::BIGINT,
    4102444800
FROM citizens c
WHERE c.name = 'successful'
ON CONFLICT (id) DO NOTHING;