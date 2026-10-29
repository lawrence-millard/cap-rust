-- On INSERT, derive public/private access_mode from `public` so a column
-- default (or stale public/private value) cannot override VIDEO_DEFAULT_PUBLIC.
CREATE OR REPLACE FUNCTION sync_video_access_compat()
RETURNS trigger AS $$
BEGIN
    IF TG_OP = 'INSERT' THEN
        IF NEW.access_mode IS NULL OR NEW.access_mode IN ('public', 'private') THEN
            NEW.access_mode := CASE WHEN NEW.public THEN 'public' ELSE 'private' END;
        END IF;
        NEW.public := NEW.access_mode = 'public';
    ELSIF TG_OP = 'UPDATE' AND NEW.access_mode IS DISTINCT FROM OLD.access_mode THEN
        NEW.public := NEW.access_mode = 'public';
        IF NEW.access_mode <> 'password' THEN
            NEW.access_password_hash := NULL;
        END IF;
        NEW.access_cookie_epoch := COALESCE(OLD.access_cookie_epoch, 0) + 1;
    ELSIF TG_OP = 'UPDATE' AND NEW.public IS DISTINCT FROM OLD.public THEN
        NEW.access_mode := CASE WHEN NEW.public THEN 'public' ELSE 'private' END;
        NEW.access_password_hash := NULL;
        NEW.access_cookie_epoch := COALESCE(OLD.access_cookie_epoch, 0) + 1;
    ELSE
        NEW.public := NEW.access_mode = 'public';
    END IF;
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;
