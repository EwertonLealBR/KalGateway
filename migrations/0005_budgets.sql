-- One total per budget and UTC day, including outstanding reservations.
CREATE TABLE IF NOT EXISTS budget_usage (
    name TEXT NOT NULL,
    day INTEGER NOT NULL,
    nanos INTEGER NOT NULL CHECK (typeof(nanos) = 'integer' AND nanos >= 0),
    PRIMARY KEY (name, day)
);

-- Upstream IDs are only meaningful within one caller and provider.
CREATE TABLE IF NOT EXISTS batch_objects (
    caller TEXT NOT NULL,
    kind TEXT NOT NULL,
    id TEXT NOT NULL,
    model TEXT NOT NULL,
    binding TEXT NOT NULL,
    endpoint TEXT NOT NULL,
    PRIMARY KEY (caller, kind, id)
);
