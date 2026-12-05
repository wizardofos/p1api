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

    /// Store a reading and its M-Bus values. Returns the new reading id.
    pub async fn insert(&self, r: &Reading, raw: &str, received_at: DateTime<Utc>) -> Result<i64, sqlx::Error> {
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
        tx.commit().await?;
        Ok(id)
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
