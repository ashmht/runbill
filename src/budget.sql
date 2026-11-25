-- Version 1. Backfill under the same write lock that installs the triggers.
CREATE TABLE budget_usage (
    id INTEGER PRIMARY KEY REFERENCES workspace(id),
    reserved INTEGER NOT NULL CHECK (reserved >= 0),
    spent INTEGER NOT NULL CHECK (spent >= 0)
);
INSERT INTO budget_usage SELECT 1, reserved, spent FROM balance;

CREATE TRIGGER reserve_budget AFTER INSERT ON run WHEN NEW.admitted = 1
BEGIN
    UPDATE budget_usage SET reserved = reserved + NEW.hold WHERE id = 1;
END;

CREATE TRIGGER settle_budget AFTER UPDATE OF charge ON run
WHEN OLD.charge IS NULL AND NEW.charge IS NOT NULL
BEGIN
    UPDATE budget_usage SET reserved = reserved - NEW.hold, spent = spent + NEW.charge WHERE id = 1;
END;

CREATE TRIGGER protect_settlement BEFORE UPDATE ON run WHEN OLD.charge IS NOT NULL
BEGIN
    SELECT RAISE(ABORT, 'settled run is immutable');
END;

CREATE TRIGGER protect_rate BEFORE UPDATE ON price
BEGIN
    SELECT RAISE(ABORT, 'publish a new price version');
END;
PRAGMA user_version = 1;
