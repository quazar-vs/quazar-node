-- Canon ст. 4 (Конституция) / ДНК §11: the Founder is the system citizen
-- `successful` (Семушкин Сергей Викторович, QZ-1) with role Founder.
-- Migration 016 demoted the legacy row to Citizen; restore the canon role.

UPDATE citizens
SET role = 'Founder'
WHERE name = 'successful';

UPDATE api_keys
SET role = 'Founder'
WHERE citizen_id IN (SELECT id FROM citizens WHERE name = 'successful');