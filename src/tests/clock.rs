use crate::prelude::*;
use std::io::BufReader;
use std::str::FromStr;

/// Absent clocks (999999.999999) are not clock offsets
#[test]
fn absent_clocks() {
    let sp3 = SP3::from_gzip_file("data/SP3/C/EMR0OPSULT_20232391800_02D_15M_ORB.SP3.gz").unwrap();

    // *  2023  8 27 20  0  0.00000000
    // PG11  12944.816724  10605.303701 -20624.068428 999999.999999
    let key = SP3Key {
        sv: SV::from_str("G11").unwrap(),
        epoch: Epoch::from_str("2023-08-27T20:00:00 GPST").unwrap(),
    };

    let entry = sp3.data.get(&key).expect("position should be preserved");
    assert_eq!(
        entry.position_km,
        (12944.816724, 10605.303701, -20624.068428)
    );
    assert_eq!(entry.clock_us, None);

    // 27 out of 10176
    assert_eq!(sp3.data.len(), 10_176);
    assert_eq!(sp3.satellites_clock_offset_sec_iter().count(), 10_176 - 27);

    for (t, sv, offset_s) in sp3.satellites_clock_offset_sec_iter() {
        assert!(offset_s.abs() < 1.0E-2, "{}({}) - {} s", t, sv, offset_s);
    }

    // satellites without clock are preserved when formatting
    sp3.to_file("test-absent-clocks.sp3").unwrap();
    let parsed = SP3::from_file("test-absent-clocks.sp3").unwrap();
    assert_eq!(parsed.data, sp3.data);
}

/// The flags of a satellite are preserved when its clock is absent
#[test]
fn absent_clock_flags() {
    let content = std::fs::read_to_string("data/SP3/D/example.txt").unwrap();
    let absent = content.replace(
        "   -176.397152 10  9 11 102 EP  MP",
        " 999999.999999 10  9 11 102 EP  MP",
    );
    assert_ne!(absent, content);

    let sp3 = SP3::from_reader(&mut BufReader::new(absent.as_bytes())).unwrap();
    let g01 = SV::from_str("G01").unwrap();
    let (_, entry) = sp3.data.iter().find(|(k, _)| k.sv == g01).unwrap();

    assert_eq!(entry.clock_us, None);
    assert!(entry.clock_event);
    assert!(entry.predicted_clock);
    assert!(entry.maneuver);
    assert!(entry.predicted_orbit);
}
