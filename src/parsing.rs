use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Read},
    path::Path,
    str::FromStr,
};

#[cfg(feature = "flate2")]
use flate2::read::GzDecoder;

use crate::{
    header::{
        line1::{is_header_line1, Line1},
        line2::{is_header_line2, Line2},
    },
    position::{position_entry, PositionEntry},
    prelude::{
        Constellation, Epoch, Error, Header, ParsingError, ProductionAttributes, SP3Entry, SP3Key,
        TimeScale, Version, SP3, SV,
    },
    velocity::{velocity_entry, VelocityEntry},
};

fn file_descriptor(content: &str) -> bool {
    content.starts_with("%c")
}

fn sp3_comment(content: &str) -> bool {
    content.starts_with("/*")
}

fn end_of_file(content: &str) -> bool {
    content.eq("EOF")
}

fn new_epoch(content: &str) -> bool {
    content.starts_with("*  ")
}

/// Parses [Epoch] from standard SP3 format
pub(crate) fn parse_epoch(content: &str, timescale: TimeScale) -> Result<Epoch, ParsingError> {
    let mut fields = content.split_ascii_whitespace();
    let mut next = || fields.next().ok_or(ParsingError::EpochParsing);
    let y = next()?.parse().or(Err(ParsingError::EpochParsing))?;
    let m = next()?.parse().or(Err(ParsingError::EpochParsing))?;
    let d = next()?.parse().or(Err(ParsingError::EpochParsing))?;
    let hh = next()?.parse().or(Err(ParsingError::EpochParsing))?;
    let mm = next()?.parse().or(Err(ParsingError::EpochParsing))?;

    // Older SP3-a products can omit the zero before the decimal point.
    let (whole, fraction) = next()?.split_once('.').ok_or(ParsingError::EpochParsing)?;
    let ss = if whole.is_empty() {
        0
    } else {
        whole.parse().or(Err(ParsingError::EpochParsing))?
    };

    // Scale the digits as written, without rounding the fraction through a float.
    if fraction.len() > 9 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ParsingError::EpochParsing);
    }
    let nanos = fraction
        .parse::<u32>()
        .or(Err(ParsingError::EpochParsing))?
        * 10_u32.pow(9 - fraction.len() as u32);

    Epoch::maybe_from_gregorian(y, m, d, hh, mm, ss, nanos, timescale).or(Err(ParsingError::Epoch))
}

impl SP3 {
    /// Parse [SP3] data from local file.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, Error> {
        let fd = File::open(&path).unwrap_or_else(|e| panic!("File open error: {}", e));
        let mut reader = BufReader::new(fd);
        let mut sp3 = Self::from_reader(&mut reader)?;

        if let Some(filename) = path.as_ref().file_name() {
            if let Ok(attributes) = ProductionAttributes::from_str(&filename.to_string_lossy()) {
                sp3.prod_attributes = Some(attributes);
            }
        }

        Ok(sp3)
    }

    #[cfg(feature = "flate2")]
    #[cfg_attr(docsrs, doc(cfg(feature = "flate2")))]
    /// Parse [SP3] data from gzip encoded local file.
    pub fn from_gzip_file(path: impl AsRef<Path>) -> Result<Self, Error> {
        let fd = File::open(&path).unwrap_or_else(|e| panic!("File open error: {}", e));
        let fd = GzDecoder::new(fd);
        let mut reader = BufReader::new(fd);

        let mut sp3 = Self::from_reader(&mut reader)?;

        if let Some(filename) = path.as_ref().file_name() {
            if let Ok(attributes) = ProductionAttributes::from_str(&filename.to_string_lossy()) {
                sp3.prod_attributes = Some(attributes);
            }
        }

        Ok(sp3)
    }

    /// Parse [SP3] data from [Read]able I/O.
    pub fn from_reader<R: Read>(reader: &mut BufReader<R>) -> Result<Self, Error> {
        let mut pc_count = 0_u8;
        let mut header = Header::default();
        let mut timescale = TimeScale::default();

        let mut vehicles: Vec<SV> = Vec::new();
        let mut comments = Vec::new();
        let mut data = BTreeMap::<SP3Key, SP3Entry>::new();

        let mut epoch = Epoch::default();

        for line in reader.lines() {
            let line = line?;
            let line = line.trim();

            if sp3_comment(line) {
                if line.len() > 4 {
                    comments.push(line[3..].to_string());
                }
                continue;
            }

            if end_of_file(line) {
                break;
            }

            if is_header_line1(line) && !is_header_line2(line) {
                let l1 = Line1::from_str(line)?;

                header.version = l1.version;
                header.data_type = l1.data_type;
                header.coord_system = l1.coord_system;
                header.orbit_type = l1.orbit_type;
                header.agency = l1.agency.to_string();
                header.num_epochs = l1.num_epochs;
                header.observables = l1.observables.to_string();
                header.release_epoch = l1.epoch;
            }

            if is_header_line2(line) {
                let l2 = Line2::from_str(line)?;
                header.week = l2.week;
                header.week_nanos = l2.week_nanos;

                header.sampling_period = l2.sampling_period;

                header.mjd = l2.mjd_fract.0;
                header.mjd_fraction = l2.mjd_fract.1;
            }

            if file_descriptor(line) {
                if line.len() < 60 {
                    return Err(Error::ParsingError(ParsingError::MalformedDescriptor(
                        line.to_string(),
                    )));
                }

                // no need to parse this line, since Rev-A is limited
                // to GPS-Only
                if header.version == Version::A {
                    header.constellation = Constellation::GPS;
                    header.timescale = TimeScale::GPST;
                    timescale = TimeScale::GPST;
                } else {
                    // Constellation identification needs to pass
                    if pc_count == 0 {
                        header.constellation = Constellation::from_str(line[3..5].trim())?;
                        timescale = TimeScale::from_str(line[9..12].trim())?;
                        header.timescale = timescale;
                    }
                }

                pc_count += 1;
            }

            if new_epoch(line) {
                epoch = parse_epoch(&line[3..], timescale)?;
            }

            if position_entry(line) {
                if line.len() < 60 {
                    // tolerates malformed position vectors
                    continue;
                }

                let entry = PositionEntry::parse(line, header.version)?;

                //TODO : move this into %c config frame
                if !vehicles.contains(&entry.sv) {
                    vehicles.push(entry.sv);
                }

                // verify entry validity
                if entry.x_km != 0.0_f64 && entry.y_km != 0.0_f64 && entry.z_km != 0.0_f64 {
                    let key = SP3Key {
                        epoch,
                        sv: entry.sv,
                    };

                    if let Some(e) = data.get_mut(&key) {
                        e.position_km = (entry.x_km, entry.y_km, entry.z_km);
                        e.maneuver = entry.maneuver;
                        e.predicted_orbit = entry.orbit_prediction;
                    } else if let Some(clk_us) = entry.clock_us {
                        let value = if entry.orbit_prediction {
                            SP3Entry::from_predicted_position_km((
                                entry.x_km, entry.y_km, entry.z_km,
                            ))
                        } else {
                            SP3Entry::from_position_km((entry.x_km, entry.y_km, entry.z_km))
                        };

                        let mut value = if entry.clock_prediction {
                            value.with_predicted_clock_offset_us(clk_us)
                        } else {
                            value.with_clock_offset_us(clk_us)
                        };

                        value.maneuver = entry.maneuver;
                        value.clock_event = entry.clock_event;

                        data.insert(key, value);
                    } else {
                        let mut value = if entry.orbit_prediction {
                            SP3Entry::from_predicted_position_km((
                                entry.x_km, entry.y_km, entry.z_km,
                            ))
                        } else {
                            SP3Entry::from_position_km((entry.x_km, entry.y_km, entry.z_km))
                        };

                        value.predicted_clock = entry.clock_prediction;
                        value.maneuver = entry.maneuver;
                        value.clock_event = entry.clock_event;

                        data.insert(key, value);
                    }
                }
            }

            if velocity_entry(line) {
                if line.len() < 60 {
                    // tolerates malformed velocity vectors
                    continue;
                }

                let entry = VelocityEntry::parse(line, header.version)?;

                // VelocityEntry already converts dm/s to km/s
                let (sv, (vel_x_km_s, vel_y_km_s, vel_z_km_s), clk_sub_ns) = entry.to_parts();

                //TODO : move this into %c config frame
                if !vehicles.contains(&sv) {
                    vehicles.push(sv);
                }

                // verify entry validity
                if vel_x_km_s != 0.0_f64 && vel_y_km_s != 0.0_f64 && vel_z_km_s != 0.0_f64 {
                    let key = SP3Key { epoch, sv };
                    if let Some(e) = data.get_mut(&key) {
                        // V lines do not have a prediction flag:
                        // preserve the flag of the P line
                        *e = if e.predicted_orbit {
                            e.with_predicted_velocity_km_s((vel_x_km_s, vel_y_km_s, vel_z_km_s))
                        } else {
                            e.with_velocity_km_s((vel_x_km_s, vel_y_km_s, vel_z_km_s))
                        };

                        if let Some(clk_sub_ns) = clk_sub_ns {
                            *e = e.with_clock_drift_ns(clk_sub_ns * 0.1);
                        }
                    } else {
                        // Entry does not exist (velocity prior position)
                        // Should not exist, but we tolerate
                        if let Some(clk_sub_ns) = clk_sub_ns {
                            data.insert(
                                key,
                                SP3Entry::from_position_km((0.0, 0.0, 0.0))
                                    .with_velocity_km_s((vel_x_km_s, vel_y_km_s, vel_z_km_s))
                                    .with_clock_drift_ns(clk_sub_ns * 0.1),
                            );
                        } else {
                            data.insert(
                                key,
                                SP3Entry::from_position_km((0.0, 0.0, 0.0))
                                    .with_velocity_km_s((vel_x_km_s, vel_y_km_s, vel_z_km_s)),
                            );
                        }
                    }
                }
            }
        }
        Ok(Self {
            header,
            data,
            comments,
            prod_attributes: None,
        })
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn fractional_epoch_seconds() {
        for (field, nanos) in [("  .1250000", 125_000_000), (" 0.12500001", 125_000_010)] {
            let epoch = parse_epoch(&format!("1997  1  9  0  0 {field}"), TimeScale::GPST).unwrap();
            assert_eq!(
                epoch,
                Epoch::from_gregorian(1997, 1, 9, 0, 0, 0, nanos, TimeScale::GPST)
            );
        }
        for field in ["x.00000000", ".", ".+125000", "0.0000000001"] {
            assert!(parse_epoch(&format!("1997  1  9  0  0 {field}"), TimeScale::GPST).is_err());
        }
    }
}
