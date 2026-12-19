CREATE TABLE IF NOT EXISTS of_native_fishing_receipts (
    uid bigint REFERENCES of_native_players ON DELETE CASCADE,
    receipt text NOT NULL, floor bigint, source_checked boolean NOT NULL DEFAULT false,
    PRIMARY KEY(uid,receipt)
);
CREATE TABLE IF NOT EXISTS of_native_fishing_rod_repairs (
    uid bigint NOT NULL, receipt text NOT NULL, instance bigint NOT NULL, delta bigint NOT NULL,
    PRIMARY KEY(uid,receipt,instance),
    FOREIGN KEY(uid,receipt) REFERENCES of_native_fishing_receipts ON DELETE CASCADE
);
CREATE OR REPLACE FUNCTION of_native_discard_fishing_receipt() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM of_native_fishing_receipts WHERE uid=OLD.uid AND receipt=OLD.id;
    RETURN NULL;
END $$;
CREATE OR REPLACE TRIGGER of_native_changed_fishing_receipt AFTER UPDATE OF id ON of_native_personal_receipts
    FOR EACH ROW WHEN (NEW.id<>OLD.id) EXECUTE FUNCTION of_native_discard_fishing_receipt();
CREATE OR REPLACE TRIGGER of_native_deleted_fishing_receipt AFTER DELETE ON of_native_personal_receipts
    FOR EACH ROW EXECUTE FUNCTION of_native_discard_fishing_receipt();
