-- Readings are selected and grouped by meter time, falling back to the
-- time received (/readings and /energy/usage).
CREATE INDEX readings_time_idx ON readings ((COALESCE(meter_timestamp, received_at)));
