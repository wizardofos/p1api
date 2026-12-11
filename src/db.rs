//! Postgres storage for readings.

use std::time::Duration;

use chrono::{DateTime, FixedOffset, Utc};
use serde::Serialize;
use sqlx::postgres::{PgPool, PgPoolOptions};
use sqlx::Row;

use crate::telegram::{self, Reading};

pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

#[derive(Clone)]
pub struct Db {
    pool: PgPool,
}

/// A reading as stored in the database.
#[derive(Debug, Clone, Serialize)]
pub struct StoredReading {
    pub id: i64,
    pub received_at: DateTime<Utc>,
    #[serde(flatten)]
    pub reading: Reading,
}

/// One M-Bus value (for example a gas meter reading) as stored.
#[derive(Debug, Clone, Serialize)]
pub struct StoredMbusReading {
    pub reading_id: i64,
    pub received_at: DateTime<Utc>,
    pub channel: i16,
    pub device_type: Option<i16>,
    pub equipment_id: Option<String>,
    pub captured_at: Option<DateTime<Utc>>,
    pub value: Option<f64>,
    pub unit: Option<String>,
}

/// One gas meter capture (every 5 minutes on a DSMR 5 meter).
#[derive(Debug, Clone, Serialize)]
pub struct GasReading {
    pub channel: i16,
    pub equipment_id: Option<String>,
    pub captured_at: DateTime<Utc>,
    /// Meter reading in m3.
    pub value_m3: f64,
    pub received_at: DateTime<Utc>,
    pub reading_id: Option<i64>,
}

/// The newest gas capture of a meter, with the flow since the capture
/// before it.
#[derive(Debug, Clone, Serialize)]
pub struct GasLatest {
    #[serde(flatten)]
    pub reading: GasReading,
    pub previous_captured_at: Option<DateTime<Utc>>,
    pub previous_value_m3: Option<f64>,
    /// Gas used between the two captures, in m3.
    pub delta_m3: Option<f64>,
    /// Average flow between the two captures, in m3 per hour.
    pub flow_m3_per_hour: Option<f64>,
}

/// Gas consumption over one period.
#[derive(Debug, Clone, Serialize)]
pub struct GasUsage {
    pub channel: i16,
    pub period_start: DateTime<Utc>,
    pub period_end: DateTime<Utc>,
    /// Gas used in the period, in m3.
    pub consumption_m3: f64,
    /// Meter reading at the last capture in the period.
    pub meter_end_m3: f64,
    /// Number of captures that ended in the period.
    pub samples: i64,
}

/// Electricity used and returned over one period, from the meter's
/// cumulative counters (1-0:1.8.1/2 and 1-0:2.8.1/2).
#[derive(Debug, Clone, Serialize)]
pub struct EnergyUsage {
    pub period_start: DateTime<Utc>,
    pub period_end: DateTime<Utc>,
    /// kWh taken from the grid (tariff 1 + tariff 2).
    pub delivered_kwh: f64,
    /// kWh fed back to the grid (tariff 1 + tariff 2).
    pub returned_kwh: f64,
    /// delivered_kwh - returned_kwh.
    pub net_kwh: f64,
    pub delivered_tariff1_kwh: f64,
    pub delivered_tariff2_kwh: f64,
    pub returned_tariff1_kwh: f64,
    pub returned_tariff2_kwh: f64,
    /// Stored readings in the period.
    pub samples: i64,
}

/// Period length for gas and energy usage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bucket {
    Hour,
    Day,
    Week,
    Month,
    Year,
}

impl Bucket {
    pub fn as_str(self) -> &'static str {
        match self {
            Bucket::Hour => "hour",
            Bucket::Day => "day",
            Bucket::Week => "week",
            Bucket::Month => "month",
            Bucket::Year => "year",
        }
    }
}

impl std::str::FromStr for Bucket {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "hour" => Bucket::Hour,
            "day" => Bucket::Day,
            "week" => Bucket::Week,
            "month" => Bucket::Month,
            "year" => Bucket::Year,
            other => return Err(format!("invalid `bucket` {other:?}, use hour, day, week, month or year")),
        })
    }
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

#[derive(Debug, Clone, Default)]
pub struct RangeQuery {
    pub from: Option<DateTime<FixedOffset>>,
    pub to: Option<DateTime<FixedOffset>>,
    pub limit: i64,
    pub descending: bool,
}

impl Db {
    pub async fn connect(url: &str) -> Result<Self, sqlx::Error> {
        let pool = PgPoolOptions::new().max_connections(5).acquire_timeout(Duration::from_secs(5)).connect(url).await?;
        Ok(Self { pool })
    }

    /// A pool that only connects when first used. Handy for tests that never
    /// touch the database.
    pub fn connect_lazy(url: &str) -> Result<Self, sqlx::Error> {
        let pool = PgPoolOptions::new().max_connections(5).acquire_timeout(Duration::from_secs(5)).connect_lazy(url)?;
        Ok(Self { pool })
    }

    pub async fn migrate(&self) -> Result<(), sqlx::migrate::MigrateError> {
        MIGRATOR.run(&self.pool).await
    }

    pub async fn ping(&self) -> bool {
        sqlx::query("SELECT 1").execute(&self.pool).await.is_ok()
    }

    /// Store a reading, its M-Bus values and any new gas captures. Returns
    /// the new reading id and how many new gas captures were stored.
    pub async fn insert(&self, r: &Reading, raw: &str, received_at: DateTime<Utc>) -> Result<(i64, u64), sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        let failure_log = serde_json::to_value(&r.power_failure_log).unwrap_or_default();
        let id: i64 = sqlx::query_scalar(
            r#"INSERT INTO readings (
                received_at, meter_timestamp, header, dsmr_version, equipment_id,
                energy_delivered_tariff1, energy_delivered_tariff2,
                energy_returned_tariff1, energy_returned_tariff2, tariff_indicator,
                power_delivered, power_returned,
                power_failures, long_power_failures, power_failure_log,
                voltage_sags_l1, voltage_sags_l2, voltage_sags_l3,
                voltage_swells_l1, voltage_swells_l2, voltage_swells_l3,
                text_message,
                voltage_l1, voltage_l2, voltage_l3,
                current_l1, current_l2, current_l3,
                power_delivered_l1, power_delivered_l2, power_delivered_l3,
                power_returned_l1, power_returned_l2, power_returned_l3,
                crc, raw
            ) VALUES (
                $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15,
                $16, $17, $18, $19, $20, $21, $22, $23, $24, $25, $26, $27, $28,
                $29, $30, $31, $32, $33, $34, $35, $36
            ) RETURNING id"#,
        )
        .bind(received_at)
        .bind(r.meter_timestamp)
        .bind(&r.header)
        .bind(&r.dsmr_version)
        .bind(&r.equipment_id)
        .bind(r.energy_delivered_tariff1)
        .bind(r.energy_delivered_tariff2)
        .bind(r.energy_returned_tariff1)
        .bind(r.energy_returned_tariff2)
        .bind(r.tariff_indicator)
        .bind(r.power_delivered)
        .bind(r.power_returned)
        .bind(r.power_failures)
        .bind(r.long_power_failures)
        .bind(failure_log)
        .bind(r.voltage_sags_l1)
        .bind(r.voltage_sags_l2)
        .bind(r.voltage_sags_l3)
        .bind(r.voltage_swells_l1)
        .bind(r.voltage_swells_l2)
        .bind(r.voltage_swells_l3)
        .bind(&r.text_message)
        .bind(r.voltage_l1)
        .bind(r.voltage_l2)
        .bind(r.voltage_l3)
        .bind(r.current_l1)
        .bind(r.current_l2)
        .bind(r.current_l3)
        .bind(r.power_delivered_l1)
        .bind(r.power_delivered_l2)
        .bind(r.power_delivered_l3)
        .bind(r.power_returned_l1)
        .bind(r.power_returned_l2)
        .bind(r.power_returned_l3)
        .bind(r.crc as i32)
        .bind(raw)
        .fetch_one(&mut *tx)
        .await?;

        for m in &r.mbus {
            sqlx::query(
                r#"INSERT INTO mbus_readings
                   (reading_id, channel, device_type, equipment_id, captured_at, value, unit)
                   VALUES ($1, $2, $3, $4, $5, $6, $7)"#,
            )
            .bind(id)
            .bind(m.channel)
            .bind(m.device_type)
            .bind(&m.equipment_id)
            .bind(m.captured_at)
            .bind(m.value)
            .bind(&m.unit)
            .execute(&mut *tx)
            .await?;
        }
        let gas = insert_gas(&mut tx, r, Some(id), received_at).await?;
        tx.commit().await?;
        Ok((id, gas))
    }

    /// Store only the gas captures of a reading (for telegrams that are not
    /// stored in full). Captures already stored are skipped. Returns how
    /// many new captures were stored.
    pub async fn insert_gas(&self, r: &Reading, received_at: DateTime<Utc>) -> Result<u64, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        let n = insert_gas(&mut tx, r, None, received_at).await?;
        tx.commit().await?;
        Ok(n)
    }

    /// Readings between `from` and `to` on the meter's clock (falling back
    /// to the time received when the telegram had no timestamp).
    pub async fn list(&self, q: &RangeQuery) -> Result<Vec<StoredReading>, sqlx::Error> {
        let order = if q.descending { "DESC" } else { "ASC" };
        let sql = format!(
            r#"SELECT id, received_at, raw FROM readings
               WHERE ($1::timestamptz IS NULL OR COALESCE(meter_timestamp, received_at) >= $1)
                 AND ($2::timestamptz IS NULL OR COALESCE(meter_timestamp, received_at) <  $2)
               ORDER BY COALESCE(meter_timestamp, received_at) {order}, id {order}
               LIMIT $3"#
        );
        let rows = sqlx::query(&sql)
            .bind(q.from)
            .bind(q.to)
            .bind(q.limit)
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter().map(|row| to_stored(&row)).collect()
    }

    pub async fn get(&self, id: i64) -> Result<Option<StoredReading>, sqlx::Error> {
        let row = sqlx::query("SELECT id, received_at, raw FROM readings WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.map(|r| to_stored(&r)).transpose()
    }

    pub async fn latest(&self) -> Result<Option<StoredReading>, sqlx::Error> {
        let row = sqlx::query("SELECT id, received_at, raw FROM readings ORDER BY id DESC LIMIT 1")
            .fetch_optional(&self.pool)
            .await?;
        row.map(|r| to_stored(&r)).transpose()
    }

    pub async fn raw(&self, id: i64) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar("SELECT raw FROM readings WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.pool)
            .await
    }

    pub async fn count(&self) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar("SELECT count(*) FROM readings").fetch_one(&self.pool).await
    }

    /// M-Bus values (for example gas), optionally for one channel.
    pub async fn list_mbus(&self, channel: Option<i16>, q: &RangeQuery) -> Result<Vec<StoredMbusReading>, sqlx::Error> {
        let order = if q.descending { "DESC" } else { "ASC" };
        let sql = format!(
            r#"SELECT m.reading_id, r.received_at, m.channel, m.device_type, m.equipment_id,
                      m.captured_at, m.value, m.unit
               FROM mbus_readings m JOIN readings r ON r.id = m.reading_id
               WHERE ($1::smallint IS NULL OR m.channel = $1)
                 AND ($2::timestamptz IS NULL OR m.captured_at >= $2)
                 AND ($3::timestamptz IS NULL OR m.captured_at <  $3)
               ORDER BY m.captured_at {order}, m.reading_id {order}
               LIMIT $4"#
        );
        let rows = sqlx::query(&sql)
            .bind(channel)
            .bind(q.from)
            .bind(q.to)
            .bind(q.limit)
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| {
                Ok(StoredMbusReading {
                    reading_id: row.try_get("reading_id")?,
                    received_at: row.try_get("received_at")?,
                    channel: row.try_get("channel")?,
                    device_type: row.try_get("device_type")?,
                    equipment_id: row.try_get("equipment_id")?,
                    captured_at: row.try_get("captured_at")?,
                    value: row.try_get("value")?,
                    unit: row.try_get("unit")?,
                })
            })
            .collect()
    }

    /// Gas captures, optionally for one channel; `from`/`to` by capture time.
    pub async fn list_gas(&self, channel: Option<i16>, q: &RangeQuery) -> Result<Vec<GasReading>, sqlx::Error> {
        let order = if q.descending { "DESC" } else { "ASC" };
        let sql = format!(
            r#"SELECT channel, equipment_id, captured_at, value_m3, received_at, reading_id
               FROM gas_readings
               WHERE ($1::smallint IS NULL OR channel = $1)
                 AND ($2::timestamptz IS NULL OR captured_at >= $2)
                 AND ($3::timestamptz IS NULL OR captured_at <  $3)
               ORDER BY captured_at {order}, channel {order}
               LIMIT $4"#
        );
        let rows = sqlx::query(&sql)
            .bind(channel)
            .bind(q.from)
            .bind(q.to)
            .bind(q.limit)
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(to_gas).collect()
    }

    /// The newest capture of every gas meter, with the flow since the
    /// capture before it (same meter only).
    pub async fn latest_gas(&self) -> Result<Vec<GasLatest>, sqlx::Error> {
        let channels: Vec<i16> = sqlx::query_scalar("SELECT DISTINCT channel FROM gas_readings ORDER BY channel")
            .fetch_all(&self.pool)
            .await?;
        let mut out = Vec::with_capacity(channels.len());
        for channel in channels {
            let rows = sqlx::query(
                r#"SELECT channel, equipment_id, captured_at, value_m3, received_at, reading_id
                   FROM gas_readings WHERE channel = $1
                   ORDER BY captured_at DESC LIMIT 2"#,
            )
            .bind(channel)
            .fetch_all(&self.pool)
            .await?;
            let mut rows = rows.iter().map(to_gas);
            let Some(reading) = rows.next().transpose()? else { continue };
            let prev = rows.next().transpose()?.filter(|p| p.equipment_id == reading.equipment_id);
            let delta = prev.as_ref().map(|p| round3(reading.value_m3 - p.value_m3));
            let flow = prev.as_ref().zip(delta).and_then(|(p, d)| {
                let hours = (reading.captured_at - p.captured_at).num_seconds() as f64 / 3600.0;
                (hours > 0.0).then(|| round3(d / hours))
            });
            out.push(GasLatest {
                previous_captured_at: prev.as_ref().map(|p| p.captured_at),
                previous_value_m3: prev.as_ref().map(|p| p.value_m3),
                delta_m3: delta,
                flow_m3_per_hour: flow,
                reading,
            });
        }
        Ok(out)
    }

    /// Whether Postgres knows the time zone name (e.g. Europe/Amsterdam).
    pub async fn is_valid_timezone(&self, tz: &str) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_timezone_names WHERE name = $1)")
            .bind(tz)
            .fetch_one(&self.pool)
            .await
    }

    /// Gas consumption per hour, day, week, month or year in time zone `tz`.
    ///
    /// The gas used between two captures counts towards the period in which
    /// the later capture's interval ends: a capture at 11:00 holds the
    /// usage from 10:55 to 11:00, so it counts for the 10:00 hour. `from`
    /// and `to` select captures in (from, to]. When captures are missing,
    /// the whole gap counts towards the period of the next capture.
    pub async fn gas_usage(
        &self,
        channel: Option<i16>,
        bucket: Bucket,
        tz: &str,
        q: &RangeQuery,
    ) -> Result<Vec<GasUsage>, sqlx::Error> {
        let order = if q.descending { "DESC" } else { "ASC" };
        let sql = format!(
            r#"WITH samples AS (
                   SELECT channel, captured_at, value_m3,
                          value_m3 - LAG(value_m3) OVER w AS delta
                   FROM gas_readings
                   WHERE ($1::smallint IS NULL OR channel = $1)
                     AND ($3::timestamptz IS NULL OR captured_at <= $3)
                   WINDOW w AS (PARTITION BY channel, equipment_id ORDER BY captured_at)
               ),
               periods AS (
                   SELECT channel,
                          date_trunc($4, captured_at - interval '1 microsecond', $5) AS period_start,
                          GREATEST(delta, 0) AS delta, value_m3
                   FROM samples
                   WHERE delta IS NOT NULL
                     AND ($2::timestamptz IS NULL OR captured_at > $2)
               )
               SELECT channel, period_start,
                      ((period_start AT TIME ZONE $5) + ('1 ' || $4)::interval) AT TIME ZONE $5 AS period_end,
                      round(sum(delta)::numeric, 3)::float8 AS consumption_m3,
                      max(value_m3) AS meter_end_m3,
                      count(*) AS samples
               FROM periods
               GROUP BY channel, period_start
               ORDER BY period_start {order}, channel
               LIMIT $6"#
        );
        let rows = sqlx::query(&sql)
            .bind(channel)
            .bind(q.from)
            .bind(q.to)
            .bind(bucket.as_str())
            .bind(tz)
            .bind(q.limit)
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| {
                Ok(GasUsage {
                    channel: row.try_get("channel")?,
                    period_start: row.try_get("period_start")?,
                    period_end: row.try_get("period_end")?,
                    consumption_m3: row.try_get("consumption_m3")?,
                    meter_end_m3: row.try_get("meter_end_m3")?,
                    samples: row.try_get("samples")?,
                })
            })
            .collect()
    }
}

impl Db {
    /// Electricity used and returned per hour, day, week, month or year in
    /// time zone `tz`, from the meter counters of stored readings (by meter
    /// time, falling back to the time received).
    ///
    /// A period's usage is its last counter value minus the last value of
    /// the period before it. For the first period in the range, the reading
    /// just before `from` is used; without `from`, the first period counts
    /// from its own first reading. `from` and `to` select readings in
    /// (from, to]. Values are rounded to the meter's 0.001 kWh.
    pub async fn energy_usage(&self, bucket: Bucket, tz: &str, q: &RangeQuery) -> Result<Vec<EnergyUsage>, sqlx::Error> {
        let order = if q.descending { "DESC" } else { "ASC" };
        let sql = format!(
            r#"WITH base AS (
                   SELECT equipment_id, COALESCE(meter_timestamp, received_at) AS t, FALSE AS anchor,
                          energy_delivered_tariff1 AS d1, energy_delivered_tariff2 AS d2,
                          energy_returned_tariff1 AS r1, energy_returned_tariff2 AS r2
                   FROM readings
                   WHERE ($1::timestamptz IS NULL OR COALESCE(meter_timestamp, received_at) > $1)
                     AND ($2::timestamptz IS NULL OR COALESCE(meter_timestamp, received_at) <= $2)
                   UNION ALL
                   (SELECT equipment_id, COALESCE(meter_timestamp, received_at), TRUE,
                           energy_delivered_tariff1, energy_delivered_tariff2,
                           energy_returned_tariff1, energy_returned_tariff2
                    FROM readings
                    WHERE $1::timestamptz IS NOT NULL AND COALESCE(meter_timestamp, received_at) <= $1
                    ORDER BY COALESCE(meter_timestamp, received_at) DESC
                    LIMIT 1)
               ),
               periods AS (
                   SELECT equipment_id, anchor,
                          date_trunc($3, t - interval '1 microsecond', $4) AS period_start,
                          max(d1) AS d1, max(d2) AS d2, max(r1) AS r1, max(r2) AS r2,
                          min(d1) AS d1_min, min(d2) AS d2_min, min(r1) AS r1_min, min(r2) AS r2_min,
                          count(*) AS samples
                   FROM base
                   GROUP BY equipment_id, anchor, period_start
               ),
               deltas AS (
                   SELECT anchor, period_start, samples,
                          GREATEST(COALESCE(d1 - LAG(d1) OVER w, d1 - d1_min), 0) AS d1,
                          GREATEST(COALESCE(d2 - LAG(d2) OVER w, d2 - d2_min), 0) AS d2,
                          GREATEST(COALESCE(r1 - LAG(r1) OVER w, r1 - r1_min), 0) AS r1,
                          GREATEST(COALESCE(r2 - LAG(r2) OVER w, r2 - r2_min), 0) AS r2
                   FROM periods
                   WINDOW w AS (PARTITION BY equipment_id ORDER BY period_start, anchor DESC)
               )
               SELECT period_start,
                      ((period_start AT TIME ZONE $4) + ('1 ' || $3)::interval) AT TIME ZONE $4 AS period_end,
                      COALESCE(sum(d1), 0) AS d1, COALESCE(sum(d2), 0) AS d2,
                      COALESCE(sum(r1), 0) AS r1, COALESCE(sum(r2), 0) AS r2,
                      sum(samples)::bigint AS samples
               FROM deltas
               WHERE NOT anchor
               GROUP BY period_start
               ORDER BY period_start {order}
               LIMIT $5"#
        );
        let rows = sqlx::query(&sql)
            .bind(q.from)
            .bind(q.to)
            .bind(bucket.as_str())
            .bind(tz)
            .bind(q.limit)
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| {
                let d1: f64 = row.try_get("d1")?;
                let d2: f64 = row.try_get("d2")?;
                let r1: f64 = row.try_get("r1")?;
                let r2: f64 = row.try_get("r2")?;
                Ok(EnergyUsage {
                    period_start: row.try_get("period_start")?,
                    period_end: row.try_get("period_end")?,
                    delivered_kwh: round3(d1 + d2),
                    returned_kwh: round3(r1 + r2),
                    net_kwh: round3(d1 + d2 - r1 - r2),
                    delivered_tariff1_kwh: round3(d1),
                    delivered_tariff2_kwh: round3(d2),
                    returned_tariff1_kwh: round3(r1),
                    returned_tariff2_kwh: round3(r2),
                    samples: row.try_get("samples")?,
                })
            })
            .collect()
    }
}

async fn insert_gas(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    r: &Reading,
    reading_id: Option<i64>,
    received_at: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    let mut stored = 0;
    for g in r.gas() {
        let res = sqlx::query(
            r#"INSERT INTO gas_readings (channel, equipment_id, captured_at, value_m3, received_at, reading_id)
               VALUES ($1, $2, $3, $4, $5, $6)
               ON CONFLICT (channel, captured_at) DO NOTHING"#,
        )
        .bind(g.channel)
        .bind(&g.equipment_id)
        .bind(g.captured_at)
        .bind(g.value)
        .bind(received_at)
        .bind(reading_id)
        .execute(&mut **tx)
        .await?;
        stored += res.rows_affected();
    }
    Ok(stored)
}

fn to_gas(row: &sqlx::postgres::PgRow) -> Result<GasReading, sqlx::Error> {
    Ok(GasReading {
        channel: row.try_get("channel")?,
        equipment_id: row.try_get("equipment_id")?,
        captured_at: row.try_get("captured_at")?,
        value_m3: row.try_get("value_m3")?,
        received_at: row.try_get("received_at")?,
        reading_id: row.try_get("reading_id")?,
    })
}

/// The raw telegram is the source of truth: re-parse it to rebuild the
/// full reading (including objects that have no column of their own).
fn to_stored(row: &sqlx::postgres::PgRow) -> Result<StoredReading, sqlx::Error> {
    let id: i64 = row.try_get("id")?;
    let received_at: DateTime<Utc> = row.try_get("received_at")?;
    let raw: String = row.try_get("raw")?;
    let reading = telegram::parse(raw.as_bytes())
        .or_else(|_| telegram::parse_unchecked(raw.as_bytes()))
        .map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
    Ok(StoredReading { id, received_at, reading })
}
