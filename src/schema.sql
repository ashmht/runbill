PRAGMA journal_mode=WAL;
CREATE TABLE IF NOT EXISTS workspace(id INTEGER PRIMARY KEY CHECK(id=1), team INTEGER NOT NULL DEFAULT 0, budget INTEGER NOT NULL);
INSERT OR IGNORE INTO workspace VALUES(1,0,1000000);
-- All amounts are USD micros. Rates are per token.
CREATE TABLE IF NOT EXISTS price(version INTEGER PRIMARY KEY,input_rate INTEGER NOT NULL, output_rate INTEGER NOT NULL);
INSERT OR IGNORE INTO price VALUES(1,10,30);
CREATE TABLE IF NOT EXISTS run(
 id TEXT PRIMARY KEY, version INTEGER NOT NULL REFERENCES price(version),
 hold INTEGER NOT NULL, admitted INTEGER NOT NULL, inputs INTEGER, outputs INTEGER, charge INTEGER,
 CHECK(charge IS NULL OR (admitted=1 AND charge BETWEEN 0 AND hold))
);
CREATE VIEW IF NOT EXISTS balance AS SELECT team,budget,
 coalesce((SELECT sum(hold) FROM run WHERE admitted=1 AND charge IS NULL),0) AS reserved,
 coalesce((SELECT sum(charge) FROM run),0) AS spent FROM workspace;
