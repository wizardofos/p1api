//! DSMR 5.0.2 P1 telegram parsing.
//!
//! A telegram looks like:
//!
//! ```text
//! /XXX5Identification CR LF
//! CR LF
//! <data lines, each "OBIS(value)(value)..." CR LF>
//! !CRC CR LF
//! ```
//!
//! The CRC covers every byte from `/` up to and including `!`.

use chrono::{DateTime, FixedOffset, NaiveDate, TimeZone};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::crc::crc16;

#[derive(Debug, Error, PartialEq)]
pub enum ParseError {
    #[error("telegram does not start with '/'")]
    MissingStart,
    #[error("telegram has no '!' end marker")]
    MissingEnd,
    #[error("telegram CRC is missing or not 4 hex digits")]
    InvalidCrcField,
    #[error("CRC mismatch: telegram says {expected:04X}, computed {computed:04X}")]
    CrcMismatch { expected: u16, computed: u16 },
    #[error("telegram is not valid ASCII/UTF-8")]
    Encoding,
    #[error("malformed data line: {0}")]
    MalformedLine(String),
}

/// A raw COSEM object line: OBIS reference plus the values between parentheses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CosemObject {
    pub obis: String,
    pub values: Vec<String>,
}

/// One entry of the power failure event log (1-0:99.97.0).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PowerFailure {
    /// End of the failure.
    pub end: DateTime<FixedOffset>,
    pub duration_seconds: i64,
}

/// An M-Bus device (gas, water, heat, slave E meter) on channel 1..4.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MbusReading {
    pub channel: i16,
    /// Device type per EN 13757-3, e.g. 3 = gas, 7 = water.
    pub device_type: Option<i16>,
    pub equipment_id: Option<String>,
    pub captured_at: Option<DateTime<FixedOffset>>,
    pub value: Option<f64>,
    pub unit: Option<String>,
}

/// EN 13757-3 device type of a gas meter (0-n:24.1.0).
pub const MBUS_DEVICE_TYPE_GAS: i16 = 3;

impl MbusReading {
    /// True for a gas meter: device type 3, or, when the meter does not
    /// send a device type, a value in m3. (Water meters also report m3, but
    /// they send device type 7.)
    pub fn is_gas(&self) -> bool {
        match self.device_type {
            Some(t) => t == MBUS_DEVICE_TYPE_GAS,
            None => self.unit.as_deref().is_some_and(|u| u.eq_ignore_ascii_case("m3")),
        }
    }
}

/// A fully parsed DSMR reading. Units: energy in kWh, power in kW,
/// voltage in V, current in A.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    pub header: String,
    pub dsmr_version: Option<String>,
    pub meter_timestamp: Option<DateTime<FixedOffset>>,
    pub equipment_id: Option<String>,

    pub energy_delivered_tariff1: Option<f64>,
    pub energy_delivered_tariff2: Option<f64>,
    pub energy_returned_tariff1: Option<f64>,
    pub energy_returned_tariff2: Option<f64>,
    pub tariff_indicator: Option<i16>,

    pub power_delivered: Option<f64>,
    pub power_returned: Option<f64>,

    pub power_failures: Option<i32>,
    pub long_power_failures: Option<i32>,
    pub power_failure_log: Vec<PowerFailure>,

    pub voltage_sags_l1: Option<i32>,
    pub voltage_sags_l2: Option<i32>,
    pub voltage_sags_l3: Option<i32>,
    pub voltage_swells_l1: Option<i32>,
    pub voltage_swells_l2: Option<i32>,
    pub voltage_swells_l3: Option<i32>,

    pub text_message: Option<String>,

    pub voltage_l1: Option<f64>,
    pub voltage_l2: Option<f64>,
    pub voltage_l3: Option<f64>,
    pub current_l1: Option<f64>,
    pub current_l2: Option<f64>,
    pub current_l3: Option<f64>,

    pub power_delivered_l1: Option<f64>,
    pub power_delivered_l2: Option<f64>,
    pub power_delivered_l3: Option<f64>,
    pub power_returned_l1: Option<f64>,
    pub power_returned_l2: Option<f64>,
    pub power_returned_l3: Option<f64>,

    pub mbus: Vec<MbusReading>,

    /// Every object in the telegram, including ones not mapped above.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub objects: Vec<CosemObject>,
    pub crc: u16,
}

impl Reading {
    /// Gas meters among the M-Bus devices that carry a capture time and a
    /// value. Gas meters report every 5 minutes, so the same capture is
    /// repeated in every telegram until the next one.
    pub fn gas(&self) -> impl Iterator<Item = &MbusReading> {
        self.mbus.iter().filter(|m| m.is_gas() && m.captured_at.is_some() && m.value.is_some())
    }
}

/// Verify the CRC of a complete telegram (from `/` to the CRC digits).
/// Returns the CRC on success.
pub fn verify_crc(raw: &[u8]) -> Result<u16, ParseError> {
    let start = raw.iter().position(|&b| b == b'/').ok_or(ParseError::MissingStart)?;
    let bang = raw[start..]
        .iter()
        .position(|&b| b == b'!')
        .map(|p| p + start)
        .ok_or(ParseError::MissingEnd)?;
    let crc_field = raw.get(bang + 1..bang + 5).ok_or(ParseError::InvalidCrcField)?;
    let crc_str = std::str::from_utf8(crc_field).map_err(|_| ParseError::InvalidCrcField)?;
    if !crc_str.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(ParseError::InvalidCrcField);
    }
    let expected = u16::from_str_radix(crc_str, 16).map_err(|_| ParseError::InvalidCrcField)?;
    let computed = crc16(&raw[start..=bang]);
    if expected != computed {
        return Err(ParseError::CrcMismatch { expected, computed });
    }
    Ok(expected)
}

/// Verify the CRC and parse a telegram.
pub fn parse(raw: &[u8]) -> Result<Reading, ParseError> {
    let crc = verify_crc(raw)?;
    let mut reading = parse_unchecked(raw)?;
    reading.crc = crc;
    Ok(reading)
}

/// Parse a telegram without checking its CRC.
pub fn parse_unchecked(raw: &[u8]) -> Result<Reading, ParseError> {
    let text = std::str::from_utf8(raw).map_err(|_| ParseError::Encoding)?;
    let start = text.find('/').ok_or(ParseError::MissingStart)?;
    let text = &text[start..];
    let bang = text.find('!').ok_or(ParseError::MissingEnd)?;
    let body = &text[..bang];

    let mut lines = body.lines();
    let header = lines.next().unwrap_or_default().trim_start_matches('/').trim().to_string();

    let objects = parse_objects(lines)?;
    let crc = text
        .get(bang + 1..bang + 5)
        .and_then(|s| u16::from_str_radix(s, 16).ok())
        .unwrap_or(0);

    let mut r = Reading { header, crc, ..Default::default() };
    for obj in &objects {
        apply_object(&mut r, obj);
    }
    r.objects = objects;
    Ok(r)
}

/// Split data lines into COSEM objects. A line that does not begin with an
/// OBIS reference is treated as a continuation of the previous line.
fn parse_objects<'a>(lines: impl Iterator<Item = &'a str>) -> Result<Vec<CosemObject>, ParseError> {
    let mut joined: Vec<String> = Vec::new();
    for line in lines {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        match joined.last_mut() {
            Some(prev) if !looks_like_obis_start(line) || !prev.ends_with(')') => prev.push_str(line.trim()),
            _ => joined.push(line.trim().to_string()),
        }
    }
    joined.iter().map(|l| parse_line(l)).collect()
}

fn looks_like_obis_start(line: &str) -> bool {
    let first = line.split('(').next().unwrap_or("");
    first.contains(':') && first.contains('-') && first.chars().next().is_some_and(|c| c.is_ascii_digit())
}

fn parse_line(line: &str) -> Result<CosemObject, ParseError> {
    let open = line.find('(').ok_or_else(|| ParseError::MalformedLine(line.to_string()))?;
    let obis = line[..open].trim().to_string();
    if obis.is_empty() {
        return Err(ParseError::MalformedLine(line.to_string()));
    }
    let mut values = Vec::new();
    let mut rest = &line[open..];
    while !rest.is_empty() {
        if !rest.starts_with('(') {
            return Err(ParseError::MalformedLine(line.to_string()));
        }
        let close = rest.find(')').ok_or_else(|| ParseError::MalformedLine(line.to_string()))?;
        values.push(rest[1..close].to_string());
        rest = &rest[close + 1..];
    }
    Ok(CosemObject { obis, values })
}

fn apply_object(r: &mut Reading, obj: &CosemObject) {
    let v0 = obj.values.first().map(String::as_str);
    match obj.obis.as_str() {
        "1-3:0.2.8" => r.dsmr_version = v0.map(str::to_string),
        "0-0:1.0.0" => r.meter_timestamp = v0.and_then(parse_tst),
        "0-0:96.1.1" => r.equipment_id = v0.map(decode_octet_string),
        "1-0:1.8.1" => r.energy_delivered_tariff1 = v0.and_then(parse_number),
        "1-0:1.8.2" => r.energy_delivered_tariff2 = v0.and_then(parse_number),
        "1-0:2.8.1" => r.energy_returned_tariff1 = v0.and_then(parse_number),
        "1-0:2.8.2" => r.energy_returned_tariff2 = v0.and_then(parse_number),
        "0-0:96.14.0" => r.tariff_indicator = v0.and_then(|v| v.parse().ok()),
        "1-0:1.7.0" => r.power_delivered = v0.and_then(parse_number),
        "1-0:2.7.0" => r.power_returned = v0.and_then(parse_number),
        "0-0:96.7.21" => r.power_failures = v0.and_then(parse_int),
        "0-0:96.7.9" => r.long_power_failures = v0.and_then(parse_int),
        "1-0:99.97.0" => r.power_failure_log = parse_failure_log(&obj.values),
        "1-0:32.32.0" => r.voltage_sags_l1 = v0.and_then(parse_int),
        "1-0:52.32.0" => r.voltage_sags_l2 = v0.and_then(parse_int),
        "1-0:72.32.0" => r.voltage_sags_l3 = v0.and_then(parse_int),
        "1-0:32.36.0" => r.voltage_swells_l1 = v0.and_then(parse_int),
        "1-0:52.36.0" => r.voltage_swells_l2 = v0.and_then(parse_int),
        "1-0:72.36.0" => r.voltage_swells_l3 = v0.and_then(parse_int),
        "0-0:96.13.0" => {
            r.text_message = v0.filter(|v| !v.is_empty()).map(decode_octet_string);
        }
        "1-0:32.7.0" => r.voltage_l1 = v0.and_then(parse_number),
        "1-0:52.7.0" => r.voltage_l2 = v0.and_then(parse_number),
        "1-0:72.7.0" => r.voltage_l3 = v0.and_then(parse_number),
        "1-0:31.7.0" => r.current_l1 = v0.and_then(parse_number),
        "1-0:51.7.0" => r.current_l2 = v0.and_then(parse_number),
        "1-0:71.7.0" => r.current_l3 = v0.and_then(parse_number),
        "1-0:21.7.0" => r.power_delivered_l1 = v0.and_then(parse_number),
        "1-0:41.7.0" => r.power_delivered_l2 = v0.and_then(parse_number),
        "1-0:61.7.0" => r.power_delivered_l3 = v0.and_then(parse_number),
        "1-0:22.7.0" => r.power_returned_l1 = v0.and_then(parse_number),
        "1-0:42.7.0" => r.power_returned_l2 = v0.and_then(parse_number),
        "1-0:62.7.0" => r.power_returned_l3 = v0.and_then(parse_number),
        other => apply_mbus(r, other, &obj.values),
    }
}

/// M-Bus objects: 0-n:24.1.0 (device type), 0-n:96.1.0 (equipment id),
/// 0-n:24.2.1 (capture time + value), for n = 1..4.
fn apply_mbus(r: &mut Reading, obis: &str, values: &[String]) {
    let Some(rest) = obis.strip_prefix("0-") else { return };
    let Some((channel, code)) = rest.split_once(':') else { return };
    let Ok(channel) = channel.parse::<i16>() else { return };
    if !(1..=4).contains(&channel) {
        return;
    }
    let idx = match r.mbus.iter().position(|m| m.channel == channel) {
        Some(i) => i,
        None => {
            r.mbus.push(MbusReading {
                channel,
                device_type: None,
                equipment_id: None,
                captured_at: None,
                value: None,
                unit: None,
            });
            r.mbus.len() - 1
        }
    };
    let dev = &mut r.mbus[idx];
    match code {
        "24.1.0" => dev.device_type = values.first().and_then(|v| v.parse().ok()),
        "96.1.0" => dev.equipment_id = values.first().map(|v| decode_octet_string(v)),
        "24.2.1" => {
            dev.captured_at = values.first().and_then(|v| parse_tst(v));
            if let Some(v) = values.get(1) {
                dev.value = parse_number(v);
                dev.unit = v.split_once('*').map(|(_, u)| u.to_string());
            }
        }
        _ => {}
    }
}

fn parse_failure_log(values: &[String]) -> Vec<PowerFailure> {
    // (count)(0-0:96.7.19)(end TST)(duration*s)...
    let count: usize = values.first().and_then(|v| v.parse().ok()).unwrap_or(0);
    values
        .iter()
        .skip(2)
        .collect::<Vec<_>>()
        .chunks(2)
        .take(count)
        .filter_map(|pair| {
            let end = parse_tst(pair.first()?)?;
            let duration_seconds = pair.get(1)?.split('*').next()?.parse().ok()?;
            Some(PowerFailure { end, duration_seconds })
        })
        .collect()
}

/// Parse "123456.789*kWh" or "01.193" into a number, dropping the unit.
pub fn parse_number(v: &str) -> Option<f64> {
    v.split('*').next()?.trim().parse().ok()
}

fn parse_int(v: &str) -> Option<i32> {
    v.split('*').next()?.trim().parse().ok()
}

/// Decode a hex-encoded octet string (tag 9) to text when it is printable
/// ASCII; otherwise return it as-is.
pub fn decode_octet_string(v: &str) -> String {
    if !v.len().is_multiple_of(2) || !v.chars().all(|c| c.is_ascii_hexdigit()) {
        return v.to_string();
    }
    let bytes: Option<Vec<u8>> = (0..v.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&v[i..i + 2], 16).ok())
        .collect();
    match bytes.and_then(|b| String::from_utf8(b).ok()) {
        Some(s) if s.chars().all(|c| !c.is_control() || c == '\n' || c == '\r' || c == '\t') => s,
        _ => v.to_string(),
    }
}

/// Parse a DSMR timestamp "YYMMDDhhmmssX", where X is S (summer time,
/// UTC+2) or W (winter time, UTC+1).
pub fn parse_tst(v: &str) -> Option<DateTime<FixedOffset>> {
    if v.len() != 13 || !v.is_ascii() {
        return None;
    }
    let n = |r: std::ops::Range<usize>| v[r].parse::<u32>().ok();
    let offset_hours = match &v[12..13] {
        "S" => 2,
        "W" => 1,
        _ => return None,
    };
    let date = NaiveDate::from_ymd_opt(2000 + n(0..2)? as i32, n(2..4)?, n(4..6)?)?;
    let naive = date.and_hms_opt(n(6..8)?, n(8..10)?, n(10..12)?)?;
    let tz = FixedOffset::east_opt(offset_hours * 3600)?;
    tz.from_local_datetime(&naive).single()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_winter_and_summer_timestamps() {
        let w = parse_tst("101209113020W").unwrap();
        assert_eq!(w.to_rfc3339(), "2010-12-09T11:30:20+01:00");
        let s = parse_tst("230615120000S").unwrap();
        assert_eq!(s.to_rfc3339(), "2023-06-15T12:00:00+02:00");
        assert!(parse_tst("101209113020X").is_none());
        assert!(parse_tst("1012091130").is_none());
    }

    #[test]
    fn numbers_drop_units() {
        assert_eq!(parse_number("123456.789*kWh"), Some(123456.789));
        assert_eq!(parse_number("01.193*kW"), Some(1.193));
        assert_eq!(parse_number("001*A"), Some(1.0));
    }

    #[test]
    fn octet_strings_decode_to_ascii() {
        assert_eq!(decode_octet_string("4B384547303034303436333935353037"), "K8EG004046395507");
        // Not printable: kept as hex.
        assert_eq!(decode_octet_string("0001"), "0001");
    }

    #[test]
    fn line_with_multiple_values() {
        let o = parse_line("0-1:24.2.1(101209112500W)(12785.123*m3)").unwrap();
        assert_eq!(o.obis, "0-1:24.2.1");
        assert_eq!(o.values, vec!["101209112500W", "12785.123*m3"]);
    }

    #[test]
    fn malformed_line_is_an_error() {
        assert!(parse_line("1-0:1.8.1(123").is_err());
        assert!(parse_line("1-0:1.8.1").is_err());
    }
}
