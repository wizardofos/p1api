//! Parser tests against sample telegrams in tests/telegrams/.

use p1api::framer::Framer;
use p1api::telegram::{self, ParseError};

fn load(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/telegrams/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

#[test]
fn spec_example_parses_every_field() {
    let r = telegram::parse(&load("spec_example.txt")).expect("valid telegram");
    assert_eq!(r.header, "ISk5\\2MT382-1000");
    assert_eq!(r.dsmr_version.as_deref(), Some("50"));
    assert_eq!(r.meter_timestamp.unwrap().to_rfc3339(), "2010-12-09T11:30:20+01:00");
    assert_eq!(r.equipment_id.as_deref(), Some("K8EG004046395507"));
    assert_eq!(r.energy_delivered_tariff1, Some(123456.789));
    assert_eq!(r.energy_delivered_tariff2, Some(123456.789));
    assert_eq!(r.energy_returned_tariff1, Some(123456.789));
    assert_eq!(r.energy_returned_tariff2, Some(123456.789));
    assert_eq!(r.tariff_indicator, Some(2));
    assert_eq!(r.power_delivered, Some(1.193));
    assert_eq!(r.power_returned, Some(0.0));
    assert_eq!(r.power_failures, Some(4));
    assert_eq!(r.long_power_failures, Some(2));

    assert_eq!(r.power_failure_log.len(), 2);
    assert_eq!(r.power_failure_log[0].end.to_rfc3339(), "2010-12-08T15:24:15+01:00");
    assert_eq!(r.power_failure_log[0].duration_seconds, 240);
    assert_eq!(r.power_failure_log[1].duration_seconds, 301);

    assert_eq!(
        (r.voltage_sags_l1, r.voltage_sags_l2, r.voltage_sags_l3),
        (Some(2), Some(1), Some(0))
    );
    assert_eq!(
        (r.voltage_swells_l1, r.voltage_swells_l2, r.voltage_swells_l3),
        (Some(0), Some(3), Some(0))
    );
    assert_eq!(r.text_message.as_deref(), Some("0123456789:;<=>?".repeat(5).as_str()));

    assert_eq!((r.voltage_l1, r.voltage_l2, r.voltage_l3), (Some(220.1), Some(220.2), Some(220.3)));
    assert_eq!((r.current_l1, r.current_l2, r.current_l3), (Some(1.0), Some(2.0), Some(3.0)));
    assert_eq!(
        (r.power_delivered_l1, r.power_delivered_l2, r.power_delivered_l3),
        (Some(1.111), Some(2.222), Some(3.333))
    );
    assert_eq!(
        (r.power_returned_l1, r.power_returned_l2, r.power_returned_l3),
        (Some(4.444), Some(5.555), Some(6.666))
    );

    assert_eq!(r.mbus.len(), 1);
    let gas = &r.mbus[0];
    assert_eq!(gas.channel, 1);
    assert_eq!(gas.device_type, Some(3));
    assert_eq!(gas.equipment_id.as_deref(), Some("2222ABCD123456789"));
    assert_eq!(gas.captured_at.unwrap().to_rfc3339(), "2010-12-09T11:25:00+01:00");
    assert_eq!(gas.value, Some(12785.123));
    assert_eq!(gas.unit.as_deref(), Some("m3"));

    assert_eq!(r.objects.len(), 35);
    assert_eq!(r.crc, 0xE47C);
}

/// The CRC printed in the standard (EF2F) does not match the example text as
/// printed, so a strict parser must reject it; it still parses unchecked.
#[test]
fn spec_example_with_published_crc_is_rejected() {
    let raw = load("spec_example_published_crc.txt");
    assert_eq!(
        telegram::parse(&raw).unwrap_err(),
        ParseError::CrcMismatch { expected: 0xEF2F, computed: 0xE47C }
    );
    assert!(telegram::parse_unchecked(&raw).is_ok());
}

#[test]
fn single_phase_meter_with_summer_time() {
    let r = telegram::parse(&load("single_phase.txt")).unwrap();
    assert_eq!(r.header, "Ene5\\T210-D ESMR5.0");
    assert_eq!(r.meter_timestamp.unwrap().to_rfc3339(), "2023-06-15T14:30:12+02:00");
    assert_eq!(r.power_returned, Some(2.315));
    assert_eq!(r.voltage_l1, Some(236.4));
    assert_eq!(r.current_l1, Some(9.0));
    assert!(r.voltage_l2.is_none() && r.voltage_l3.is_none());
    assert!(r.text_message.is_none(), "empty text message is None");
    assert_eq!(r.power_failure_log.len(), 1);
    assert_eq!(r.power_failure_log[0].duration_seconds, 3612);
    assert_eq!(r.mbus[0].value, Some(2345.678));
    assert_eq!(r.mbus[0].captured_at.unwrap().to_rfc3339(), "2023-06-15T14:30:05+02:00");
}

#[test]
fn corrupted_telegram_fails_crc() {
    let err = telegram::parse(&load("bad_crc.txt")).unwrap_err();
    assert!(matches!(err, ParseError::CrcMismatch { .. }), "{err:?}");
}

#[test]
fn missing_or_bad_crc_field() {
    assert_eq!(telegram::parse(b"/X\r\n\r\n1-3:0.2.8(50)\r\n").unwrap_err(), ParseError::MissingEnd);
    assert_eq!(telegram::parse(b"/X\r\n\r\n1-3:0.2.8(50)\r\n!").unwrap_err(), ParseError::InvalidCrcField);
    assert_eq!(telegram::parse(b"/X\r\n\r\n1-3:0.2.8(50)\r\n!ZZZZ\r\n").unwrap_err(), ParseError::InvalidCrcField);
    assert_eq!(telegram::parse(b"no start").unwrap_err(), ParseError::MissingStart);
}

#[test]
fn line_wrapped_object_is_joined() {
    // Same layout as the PDF, where the long text message wraps.
    let raw = b"/X5\r\n\r\n0-0:96.13.0(3031\r\n3233)\r\n1-0:32.7.0(230.0*V)\r\n!0000\r\n";
    let r = telegram::parse_unchecked(raw).unwrap();
    assert_eq!(r.text_message.as_deref(), Some("0123"));
    assert_eq!(r.voltage_l1, Some(230.0));
}

#[test]
fn unknown_objects_are_kept() {
    let raw = b"/X5\r\n\r\n1-0:99.1.0(42*kvar)\r\n!0000\r\n";
    let r = telegram::parse_unchecked(raw).unwrap();
    assert_eq!(r.objects[0].obis, "1-0:99.1.0");
    assert_eq!(r.objects[0].values, vec!["42*kvar"]);
}

#[test]
fn capture_stream_yields_three_valid_telegrams() {
    let data = load("capture.txt");
    let mut framer = Framer::new();
    // Feed in uneven chunks as a serial port would.
    let mut frames = Vec::new();
    for chunk in data.chunks(37) {
        frames.extend(framer.push(chunk));
    }
    assert_eq!(frames.len(), 3);
    assert!(framer.discarded > 0, "partial leading telegram is discarded");
    let powers: Vec<_> = frames
        .iter()
        .map(|f| telegram::parse(f).unwrap().power_returned.unwrap())
        .collect();
    assert_eq!(powers, vec![2.315, 2.316, 2.317]);
}

#[test]
fn gas_capture_repeats_until_the_next_five_minute_value() {
    let data = load("gas_capture.txt");
    let frames = Framer::new().push(&data);
    assert_eq!(frames.len(), 6);
    let gas: Vec<_> = frames
        .iter()
        .map(|f| {
            let r = telegram::parse(f).expect("valid CRC");
            let g: Vec<_> = r.gas().cloned().collect();
            assert_eq!(g.len(), 1, "one gas meter");
            assert_eq!(g[0].equipment_id.as_deref(), Some("G0039001950217518"));
            (g[0].captured_at.unwrap().to_rfc3339(), g[0].value.unwrap())
        })
        .collect();
    assert_eq!(
        gas,
        vec![
            ("2023-12-01T09:55:00+01:00".to_string(), 1000.0),
            ("2023-12-01T10:00:00+01:00".to_string(), 1000.25),
            ("2023-12-01T10:00:00+01:00".to_string(), 1000.25),
            ("2023-12-01T10:05:00+01:00".to_string(), 1000.4),
            ("2023-12-01T10:10:00+01:00".to_string(), 1000.4),
            ("2023-12-01T11:00:00+01:00".to_string(), 1001.0),
        ]
    );
}

#[test]
fn water_meter_is_not_gas() {
    // The second telegram also carries a water meter (device type 7, m3) on channel 2.
    let frames = Framer::new().push(&load("gas_capture.txt"));
    let r = telegram::parse(&frames[1]).unwrap();
    assert_eq!(r.mbus.len(), 2);
    let water = r.mbus.iter().find(|m| m.channel == 2).unwrap();
    assert_eq!((water.device_type, water.unit.as_deref()), (Some(7), Some("m3")));
    assert!(!water.is_gas());
    assert_eq!(r.gas().map(|g| g.channel).collect::<Vec<_>>(), vec![1]);
}

#[test]
fn gas_meter_without_device_type_is_recognised_by_unit() {
    let raw = b"/X5\r\n\r\n0-1:24.2.1(231201100000W)(01000.250*m3)\r\n!0000\r\n";
    let r = telegram::parse_unchecked(raw).unwrap();
    assert!(r.mbus[0].device_type.is_none());
    assert_eq!(r.gas().count(), 1);
}
