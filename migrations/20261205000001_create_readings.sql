-- One row per stored P1 telegram. Units: kWh, kW, V, A.
CREATE TABLE readings (
    id                        BIGSERIAL PRIMARY KEY,
    received_at               TIMESTAMPTZ NOT NULL DEFAULT now(),
    meter_timestamp           TIMESTAMPTZ,
    header                    TEXT NOT NULL,
    dsmr_version              TEXT,
    equipment_id              TEXT,

    energy_delivered_tariff1  DOUBLE PRECISION,
    energy_delivered_tariff2  DOUBLE PRECISION,
    energy_returned_tariff1   DOUBLE PRECISION,
    energy_returned_tariff2   DOUBLE PRECISION,
    tariff_indicator          SMALLINT,

    power_delivered           DOUBLE PRECISION,
    power_returned            DOUBLE PRECISION,

    power_failures            INTEGER,
    long_power_failures       INTEGER,
    power_failure_log         JSONB NOT NULL DEFAULT '[]'::jsonb,

    voltage_sags_l1           INTEGER,
    voltage_sags_l2           INTEGER,
    voltage_sags_l3           INTEGER,
    voltage_swells_l1         INTEGER,
    voltage_swells_l2         INTEGER,
    voltage_swells_l3         INTEGER,

    text_message              TEXT,

    voltage_l1                DOUBLE PRECISION,
    voltage_l2                DOUBLE PRECISION,
    voltage_l3                DOUBLE PRECISION,
    current_l1                DOUBLE PRECISION,
    current_l2                DOUBLE PRECISION,
    current_l3                DOUBLE PRECISION,

    power_delivered_l1        DOUBLE PRECISION,
    power_delivered_l2        DOUBLE PRECISION,
    power_delivered_l3        DOUBLE PRECISION,
    power_returned_l1         DOUBLE PRECISION,
    power_returned_l2         DOUBLE PRECISION,
    power_returned_l3         DOUBLE PRECISION,

    crc                       INTEGER NOT NULL,
    raw                       TEXT NOT NULL
);

CREATE INDEX readings_meter_timestamp_idx ON readings (meter_timestamp);
CREATE INDEX readings_received_at_idx ON readings (received_at);

-- M-Bus devices (gas, water, heat, slave E meter) attached to a reading.
CREATE TABLE mbus_readings (
    id            BIGSERIAL PRIMARY KEY,
    reading_id    BIGINT NOT NULL REFERENCES readings (id) ON DELETE CASCADE,
    channel       SMALLINT NOT NULL,
    device_type   SMALLINT,
    equipment_id  TEXT,
    captured_at   TIMESTAMPTZ,
    value         DOUBLE PRECISION,
    unit          TEXT,
    UNIQUE (reading_id, channel)
);

CREATE INDEX mbus_readings_channel_captured_idx ON mbus_readings (channel, captured_at);
