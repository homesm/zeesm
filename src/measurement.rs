//! Measurement interpretation shared by every connector: Smart Energy metering and
//! electrical measurement scaling, battery percentages from the battery voltage, and which
//! devices need their measurements read periodically.
//!
//! Scaling follows zigbee-herdsman-converters (MIT, commit fff5ded) `fz.metering` and
//! `fz.electrical_measurement`: energy is summation × multiplier / divisor (kWh), power from
//! instantaneous demand is demand × multiplier / divisor × 1000 (W), and voltage, current and
//! power are the AC value × multiplier / divisor; a missing or zero multiplier or divisor
//! leaves the value as reported. Device constants that firmware gets wrong, battery voltage
//! curves and polling come from the generated `measurement_models.rs` (herdsman definitions,
//! with zha-device-handlers constants filling gaps). The code is original.

// Generated tables keep their generator layout; cargo fmt leaves them alone.
#[rustfmt::skip]
#[path = "measurement_models.rs"]
mod models;

pub const POWER_CONFIGURATION: u16 = 0x0001;
pub const METERING: u16 = 0x0702;
pub const ELECTRICAL: u16 = 0x0b04;
/// Power Configuration Battery Voltage (uint8, 100 mV units; 0xff unknown).
pub const BATTERY_VOLTAGE: u16 = 0x0020;
/// Power Configuration Battery Percentage Remaining (uint8, half-percent units).
pub const BATTERY_PERCENTAGE: u16 = 0x0021;
/// Mapping primitive of the battery voltage on a battery component (volts).
pub const VOLTAGE_PRIMITIVE: &str = "zcl.battery_voltage";
/// Decoded property of [`VOLTAGE_PRIMITIVE`]; it becomes a battery percentage.
pub const VOLTAGE_PROPERTY: &str = "battery_voltage";
/// Observation source of a battery percentage derived from the battery voltage.
pub const VOLTAGE_SOURCE: &str = "zigbee.battery_voltage";

/// Instantaneous demand is reported in mW rather than in the unit the factor gives.
pub const DEMAND_MILLI: u8 = 1;
/// The forced factors apply only where the device gave none.
pub const FALLBACK: u8 = 2;
/// The entry comes from zha-device-handlers (provenance only).
pub const ZHA: u8 = 4;

/// Poll reads: AC voltage, current and active power.
pub const POLL_ELECTRICAL: u8 = 1;
/// Poll reads: energy delivered.
pub const POLL_METERING: u8 = 2;
/// Not a read: the definition holds back zero voltage, current and power readings
/// (zigbee-herdsman-converters `tuya.fz.TS011F_electrical_measurement`).
pub const DELAYED_ZERO: u8 = 4;
/// Attributes a poll reads, per cluster (zigbee-herdsman-converters
/// `electricityMeasurementPoll`: rmsVoltage, rmsCurrent, activePower; currentSummDelivered).
pub const POLL_ELECTRICAL_ATTRIBUTES: [u16; 3] = [0x0505, 0x0508, 0x050b];
pub const POLL_METERING_ATTRIBUTES: [u16; 1] = [0x0000];

/// A battery voltage to percentage curve (zigbee-herdsman-converters
/// `batteryVoltageToPercentage`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Curve {
    /// Linear between minimum and maximum millivolts, after adding an offset.
    Linear(u16, u16, u16),
    /// `3V_2100`: a CR2032-style piecewise curve from 2100 mV (empty) to 3000 mV (full).
    V3_2100,
    /// `3V_1500_2800`: 235 − 370000 / (mV + 1), within 0-100.
    V3_1500_2800,
}

/// What one metering or electrical measurement attribute measures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quantity {
    /// Summation delivered or received.
    Energy,
    /// Instantaneous demand.
    Demand,
    Voltage,
    Current,
    /// Active or apparent power.
    Power,
}

/// Metering CurrentTier1SummationDelivered to CurrentTier3SummationReceived (0x0100-0x0105):
/// energy, which the device's multiplier and divisor scale like its summations where a
/// manufacturer table reads it as metered energy (BITUO meters read them as the phases' energy,
/// bituo_technik.ts `phase_energy`).
pub const TIERS_FIRST: u16 = 0x0100;
pub const TIERS_LAST: u16 = 0x0105;

impl Quantity {
    /// The quantity of a friendly metering or electrical measurement attribute, or of a
    /// metering tier ([`TIERS_FIRST`] to [`TIERS_LAST`]) a manufacturer table reads.
    pub fn of(cluster: u16, attribute: u16) -> Option<Self> {
        Some(match (cluster, attribute) {
            (METERING, 0x0000 | 0x0001) | (METERING, TIERS_FIRST..=TIERS_LAST) => Self::Energy,
            (METERING, 0x0400) => Self::Demand,
            (ELECTRICAL, 0x0505) => Self::Voltage,
            (ELECTRICAL, 0x0508) => Self::Current,
            (ELECTRICAL, 0x050b | 0x050f) => Self::Power,
            _ => return None,
        })
    }
    /// Generic attribute names of the multiplier and divisor that scale this quantity.
    pub fn factor_names(self) -> (&'static str, &'static str) {
        match self {
            Self::Energy | Self::Demand => ("multiplier", "divisor"),
            Self::Voltage => ("ac_voltage_multiplier", "ac_voltage_divisor"),
            Self::Current => ("ac_current_multiplier", "ac_current_divisor"),
            Self::Power => ("ac_power_multiplier", "ac_power_divisor"),
        }
    }
    /// Slots of the multiplier and divisor in a model's forced factors.
    fn slots(self) -> (usize, usize) {
        match self {
            Self::Energy | Self::Demand => (0, 1),
            Self::Voltage => (2, 3),
            Self::Current => (4, 5),
            Self::Power => (6, 7),
        }
    }
}

/// A model's metering constants: forced multipliers and divisors (0 keeps the device's own)
/// and flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Meter {
    pub factors: [u32; 8],
    pub flags: u8,
}

fn trim(text: &str) -> &str {
    text.trim_end_matches('\0')
}
/// The row for (model, manufacturer), or the model's row for any manufacturer.
fn lookup<T>(
    rows: &'static [T],
    key: impl Fn(&T) -> (&str, &str),
    manufacturer: &str,
    model: &str,
) -> Option<&'static T> {
    let (manufacturer, model) = (trim(manufacturer), trim(model));
    let find = |m: &str| {
        rows.binary_search_by(|row| key(row).cmp(&(model, m)))
            .ok()
            .map(|i| &rows[i])
    };
    find(manufacturer).or_else(|| find(""))
}

/// The metering constants of an interviewed device, if its model has any.
pub fn meter(manufacturer: &str, model: &str) -> Option<Meter> {
    lookup(models::METER, |r| (r.0, r.1), manufacturer, model).map(|r| Meter {
        factors: r.2,
        flags: r.3,
    })
}

/// The factor a decoded value of `quantity` is multiplied by, from the multiplier and
/// divisor the device reported (`own`) and its model's constants. Constants the model forces
/// win over the device's values unless they are only a fallback.
pub fn factor(quantity: Quantity, own: (Option<f64>, Option<f64>), meter: Option<Meter>) -> f64 {
    let (m, d) = quantity.slots();
    let usable = |v: f64| (v.is_finite() && v > 0.0).then_some(v);
    let pick = |slot: usize, own: Option<f64>| {
        let forced = meter
            .map(|meter| meter.factors[slot])
            .filter(|v| *v > 0)
            .map(f64::from);
        let own = own.and_then(usable);
        if meter.is_some_and(|meter| meter.flags & FALLBACK != 0) {
            own.or(forced)
        } else {
            forced.or(own)
        }
    };
    let ratio = pick(m, own.0).zip(pick(d, own.1)).map(|(m, d)| m / d);
    let milli = meter.is_some_and(|meter| meter.flags & DEMAND_MILLI != 0);
    match quantity {
        // Demand in kW (the metering unit) becomes W; without a factor it stays as reported.
        Quantity::Demand => {
            let w = ratio.map_or(1.0, |r| r * 1000.0);
            if milli { w / 1000.0 } else { w }
        }
        _ => ratio.unwrap_or(1.0),
    }
}

/// The battery voltage curve of an interviewed device's model, if its definition derives
/// the battery percentage from the voltage.
pub fn battery_curve(manufacturer: &str, model: &str) -> Option<Curve> {
    lookup(models::BATTERY, |r| (r.0, r.1), manufacturer, model).map(|r| r.2)
}

/// The battery percentage of a battery voltage in millivolts, rounded to a whole percent.
pub fn battery_percentage(curve: Curve, millivolts: f64) -> Option<f64> {
    if !millivolts.is_finite() || millivolts < 0.0 {
        return None;
    }
    let percentage = match curve {
        Curve::Linear(min, max, offset) => {
            if max <= min {
                return None;
            }
            let (min, max) = (f64::from(min), f64::from(max));
            let v = (millivolts + f64::from(offset)).clamp(min, max);
            (v - min) / (max - min) * 100.0
        }
        Curve::V3_2100 => {
            let v = millivolts;
            if v < 2100.0 {
                0.0
            } else if v < 2440.0 {
                6.0 - (2440.0 - v) * 6.0 / 340.0
            } else if v < 2740.0 {
                18.0 - (2740.0 - v) * 12.0 / 300.0
            } else if v < 2900.0 {
                42.0 - (2900.0 - v) * 24.0 / 160.0
            } else if v < 3000.0 {
                100.0 - (3000.0 - v) * 58.0 / 100.0
            } else {
                100.0
            }
        }
        Curve::V3_1500_2800 => (235.0 - 370_000.0 / (millivolts + 1.0)).clamp(0.0, 100.0),
    };
    Some(percentage.round())
}

/// The application version an interview read from Basic (attribute 0x0001).
pub fn application_version(descriptor: &crate::radio::Descriptor) -> Option<u8> {
    descriptor
        .interview_attributes
        .iter()
        .find(|a| a.cluster == 0 && a.attribute == 1 && a.data_type == 0x20)
        .and_then(|a| u8::try_from(a.value).ok())
}

/// The measurement reads ([`POLL_ELECTRICAL`], [`POLL_METERING`]) a device needs every minute
/// because it does not report them. Upstream picks the device definition by fingerprint: a
/// manufacturer-specific fingerprint outranks one naming only an application version or
/// software build, which outranks the model ID alone.
pub fn poll(
    manufacturer: &str,
    model: &str,
    application_version: Option<u8>,
    firmware: Option<&str>,
) -> u8 {
    poll_row(manufacturer, model, application_version, firmware) & (POLL_ELECTRICAL | POLL_METERING)
}
/// Whether the device's definition holds back zero voltage, current and power readings
/// ([`DELAYED_ZERO`]), chosen like [`poll`].
pub fn delays_zero(
    manufacturer: &str,
    model: &str,
    application_version: Option<u8>,
    firmware: Option<&str>,
) -> bool {
    poll_row(manufacturer, model, application_version, firmware) & DELAYED_ZERO != 0
}
fn poll_row(
    manufacturer: &str,
    model: &str,
    application_version: Option<u8>,
    firmware: Option<&str>,
) -> u8 {
    let (manufacturer, model) = (trim(manufacturer), trim(model));
    let firmware = firmware.map(trim);
    let rows = models::POLL;
    let start = rows.partition_point(|r| r.0 < model);
    rows[start..]
        .iter()
        .take_while(|r| r.0 == model)
        .filter(|r| {
            (r.1.is_empty() || r.1 == manufacturer)
                && (r.2 < 0 || application_version.is_some_and(|v| i16::from(v) == r.2))
                && (r.3.is_empty() || firmware == Some(r.3))
        })
        .max_by_key(|r| (!r.1.is_empty(), r.2 >= 0, !r.3.is_empty()))
        .map_or(0, |r| r.4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_tables_are_sorted_for_lookup() {
        assert!(
            models::METER
                .windows(2)
                .all(|w| (w[0].0, w[0].1) < (w[1].0, w[1].1))
        );
        assert!(
            models::BATTERY
                .windows(2)
                .all(|w| (w[0].0, w[0].1) < (w[1].0, w[1].1))
        );
        assert!(
            models::POLL
                .windows(2)
                .all(|w| (w[0].0, w[0].1, w[0].2, w[0].3) < (w[1].0, w[1].1, w[1].2, w[1].3))
        );
        assert!(
            models::METER
                .iter()
                .all(|r| r.2.iter().all(|v| *v <= 0xff_ffff))
        );
    }

    #[test]
    fn metering_tiers_are_energy_like_the_summations() {
        for attribute in [0x0000, 0x0001, TIERS_FIRST, 0x0103, TIERS_LAST] {
            assert!(
                matches!(Quantity::of(METERING, attribute), Some(Quantity::Energy)),
                "{attribute:#06x}"
            );
        }
        assert!(Quantity::of(METERING, TIERS_LAST + 1).is_none());
        assert!(matches!(
            Quantity::of(METERING, 0x0400),
            Some(Quantity::Demand)
        ));
    }

    #[test]
    fn device_factors_scale_energy_power_and_ac_measurements() {
        let own = |m: f64, d: f64| (Some(m), Some(d));
        assert_eq!(factor(Quantity::Energy, own(1.0, 1000.0), None), 0.001);
        // Demand in kW at the factor's scale becomes W.
        assert_eq!(factor(Quantity::Demand, own(1.0, 1000.0), None), 1.0);
        assert_eq!(factor(Quantity::Voltage, own(1.0, 10.0), None), 0.1);
        // Missing or zero factors leave values as reported.
        assert_eq!(factor(Quantity::Energy, (None, Some(1000.0)), None), 1.0);
        assert_eq!(factor(Quantity::Demand, own(0.0, 1000.0), None), 1.0);
        assert_eq!(factor(Quantity::Current, (None, None), None), 1.0);
        assert_eq!(factor(Quantity::Power, own(f64::NAN, 10.0), None), 1.0);
    }

    #[test]
    fn model_constants_replace_wrong_device_factors() {
        // Tuya plugs: energy divisor 100 and current divisor 1000 whatever the device says
        // (tuya.ts TS011F_plug_1, TS0121_plug; ZHA TuyaZBMeteringCluster agrees).
        let plug = meter("_TZ3000_abcdefgh", "TS011F").unwrap();
        let own = |m: f64, d: f64| (Some(m), Some(d));
        assert_eq!(factor(Quantity::Energy, own(1.0, 1000.0), Some(plug)), 0.01);
        assert_eq!(factor(Quantity::Current, own(1.0, 1.0), Some(plug)), 0.001);
        // Voltage and power keep the device's own factors.
        assert_eq!(factor(Quantity::Voltage, own(1.0, 10.0), Some(plug)), 0.1);
        assert_eq!(
            meter("_TZ3000_typdpbpg", "TS011F").unwrap().factors[5],
            2000
        );
        // These plugs report their current scale correctly: it is read, not forced.
        assert_eq!(meter("_TZ3008_tary5dvv", "TS011F").unwrap().factors[5], 0);
        // A definition that reads every factor from the device shadows the model's row.
        assert_eq!(meter("_TZ3000_bep7ccew", "TS011F").unwrap().factors, [0; 8]);
        let ts0121 = meter("_TZ3000_any", "TS0121").unwrap();
        assert_eq!(ts0121.factors, [1, 100, 1, 1, 1, 1000, 1, 1]);
        // TS0001 switches with power monitoring (tuya.ts TS0001_power; ZHA ts0001_switch.py).
        assert_eq!(
            meter("_TZ3000_xkap8wtb", "TS0001").unwrap().factors[5],
            1000
        );
        // Innr SP 120 and SP 234 (innr.ts; ZHA innr quirks agree).
        let innr = meter("innr", "SP 234").unwrap();
        assert_eq!(innr.factors, [1, 100, 1, 1, 1, 1000, 1, 1]);
        // frient EMI HAN (develco.ts EMIZB-132; ZHA emi_han.py divisor 1000).
        assert_eq!(meter("frient A/S", "EMIZB-132").unwrap().factors[1], 1000);
        assert_eq!(meter("zeesm emulator", "Emulated switch"), None);
    }

    #[test]
    fn schneider_sockets_report_demand_in_milliwatts_and_fallbacks_yield_to_the_device() {
        let socket = meter("Schneider Electric", "SOCKET/OUTLET/2");
        assert_eq!(socket.unwrap().flags & DEMAND_MILLI, DEMAND_MILLI);
        let own = (Some(1.0), Some(1000.0));
        assert_eq!(factor(Quantity::Demand, own, socket), 0.001);
        assert_eq!(factor(Quantity::Demand, (None, None), socket), 0.001);
        // Centralite's constants apply only when reading the device's own fails.
        let outlet = meter("CentraLite", "4257050-RZHAC");
        assert_eq!(outlet.unwrap().flags & FALLBACK, FALLBACK);
        assert_eq!(factor(Quantity::Current, (None, None), outlet), 0.001);
        let own = (Some(1.0), Some(100.0));
        assert_eq!(factor(Quantity::Current, own, outlet), 0.01);
    }

    #[test]
    fn battery_curves_follow_the_upstream_formulas() {
        let linear = Curve::Linear(2500, 3000, 0);
        assert_eq!(battery_percentage(linear, 2750.0), Some(50.0));
        assert_eq!(battery_percentage(linear, 3200.0), Some(100.0));
        assert_eq!(battery_percentage(linear, 2000.0), Some(0.0));
        let offset = Curve::Linear(3200, 4100, 1000);
        assert_eq!(battery_percentage(offset, 2750.0), Some(61.0));
        let empty = Curve::Linear(3000, 3000, 0);
        assert_eq!(battery_percentage(empty, 3000.0), None);
        assert_eq!(battery_percentage(Curve::V3_2100, 3100.0), Some(100.0));
        assert_eq!(battery_percentage(Curve::V3_2100, 2950.0), Some(71.0));
        assert_eq!(battery_percentage(Curve::V3_2100, 2800.0), Some(27.0));
        assert_eq!(battery_percentage(Curve::V3_2100, 2600.0), Some(12.0));
        assert_eq!(battery_percentage(Curve::V3_2100, 2300.0), Some(4.0));
        assert_eq!(battery_percentage(Curve::V3_2100, 2000.0), Some(0.0));
        assert_eq!(battery_percentage(Curve::V3_1500_2800, 2500.0), Some(87.0));
        assert_eq!(battery_percentage(Curve::V3_1500_2800, 3000.0), Some(100.0));
        assert_eq!(battery_percentage(Curve::V3_1500_2800, 1500.0), Some(0.0));
        assert_eq!(battery_percentage(linear, f64::NAN), None);
    }

    #[test]
    fn battery_curves_come_from_herdsman_with_zha_filling_gaps() {
        let tuya = battery_curve("_TZ3000_any", "TS0203");
        assert_eq!(tuya, Some(Curve::V3_1500_2800));
        // herdsman's 2.5-3.0 V range for the Bosch motion sensor wins over ZHA's 1.9-3.0 V.
        assert_eq!(
            battery_curve("Bosch", "ISW-ZPR1-WP13"),
            Some(Curve::Linear(2500, 3000, 0))
        );
        // Develco/frient MOSZB-141 has no herdsman curve: ZHA's DevelcoPowerConfiguration.
        assert_eq!(
            battery_curve("frient A/S", "MOSZB-141"),
            Some(Curve::Linear(2600, 3000, 0))
        );
        assert_eq!(battery_curve("zeesm emulator", "Emulated switch"), None);
    }

    #[test]
    fn polling_follows_the_definition_a_fingerprint_selects() {
        let both = POLL_ELECTRICAL | POLL_METERING;
        // TS011F_plug_3 by application version: electrical always, metering for 100/160/192.
        assert_eq!(poll("_TZ3000_any", "TS011F", Some(160), None), both);
        assert_eq!(
            poll("_TZ3000_any", "TS011F", Some(64), None),
            POLL_ELECTRICAL
        );
        let build = poll("_TZ3000_cehuw1lw", "TS011F", None, Some("1.0.5"));
        assert_eq!(build, both);
        // A manufacturer fingerprint of a reporting plug outranks the version fingerprint.
        assert_eq!(poll("_TZ3008_tary5dvv", "TS011F", Some(160), None), 0);
        // TS011F_plug_1 (model ID only) reports by itself.
        assert_eq!(poll("_TZ3000_any", "TS011F", Some(77), None), 0);
        assert_eq!(poll("_TZ3000_any", "TS011F", None, None), 0);
        // TS0001_power polls only for named manufacturer and application version pairs.
        assert_eq!(poll("_TZ3000_x3ewpzyr", "TS0001", Some(162), None), both);
        assert_eq!(poll("_TZ3000_x3ewpzyr", "TS0001", Some(1), None), 0);
        assert_eq!(poll("_TZ3000_tgddllx4", "TS0001", None, None), both);
        assert_eq!(poll("_TZ3000_any", "TS0121", None, None), POLL_ELECTRICAL);
        assert_eq!(
            poll("_TZ3000_3uimvkn6", "TS011F", None, None),
            POLL_METERING
        );
        assert_eq!(
            poll("zeesm emulator", "Emulated switch", Some(160), None),
            0
        );
    }

    #[test]
    fn tuya_plugs_hold_back_zero_readings_by_their_definition() {
        // TS011F_plug_1 (model ID only and its own manufacturers) and TS011F_with_threshold.
        assert!(delays_zero("_TZ3000_any", "TS011F", None, None));
        assert!(delays_zero("_TZ3008_tary5dvv", "TS011F", Some(160), None));
        assert!(delays_zero("_TZ3000_303avxxt", "TS011F", None, None));
        // Holding back is no read.
        assert_eq!(poll("_TZ3000_303avxxt", "TS011F", None, None), 0);
        // TS011F_plug_3 by application version, another definition's manufacturer and other
        // models decode zero readings at once.
        assert!(!delays_zero("_TZ3000_any", "TS011F", Some(160), None));
        assert!(!delays_zero("_TZ3000_00mk2xzy", "TS011F", None, None));
        assert!(!delays_zero("_TZ3000_any", "TS0121", None, None));
    }
}
