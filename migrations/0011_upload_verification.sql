-- Cap Desktop (GPUI) upload verification state: the artifact the desktop
-- asked us to verify, where verification stands, and the receipt we issued.
ALTER TABLE videos ADD COLUMN IF NOT EXISTS upload_verification JSONB;
