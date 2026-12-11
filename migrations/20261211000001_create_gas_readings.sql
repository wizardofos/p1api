-- Gas meter values, one row per capture. A gas meter (M-Bus device type 3)
-- reports every 5 minutes and the P1 port repeats that value in every
-- telegram until the next capture, so mbus_readings holds the same value
-- many times. This table keeps each capture once, also when full readings
-- are stored less often (--store-interval-secs).
CREATE TABLE gas_readings (
    id            BIGSERIAL PRIMARY KEY,
    channel       SMALLINT NOT NULL,
    equipment_id  TEXT,
    captured_at   TIMESTAMPTZ NOT NULL,
    value_m3      DOUBLE PRECISION NOT NULL,
    received_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- The stored reading this capture first arrived in, if it was stored.
    reading_id    BIGINT REFERENCES readings (id) ON DELETE SET NULL,
    UNIQUE (channel, captured_at)
);

CREATE INDEX gas_readings_captured_at_idx ON gas_readings (captured_at);

-- Backfill from readings stored before this migration.
INSERT INTO gas_readings (channel, equipment_id, captured_at, value_m3, received_at, reading_id)
SELECT DISTINCT ON (m.channel, m.captured_at)
       m.channel, m.equipment_id, m.captured_at, m.value, r.received_at, m.reading_id
FROM mbus_readings m
JOIN readings r ON r.id = m.reading_id
WHERE m.captured_at IS NOT NULL
  AND m.value IS NOT NULL
  AND (m.device_type = 3 OR (m.device_type IS NULL AND lower(m.unit) = 'm3'))
ORDER BY m.channel, m.captured_at, m.reading_id;
