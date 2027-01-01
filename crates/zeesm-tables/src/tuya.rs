//! Tuya datapoint definitions (cluster 0xEF00) imported from zigbee-herdsman-converters.
// Generated tables keep their generator layout; cargo fmt leaves them alone.
#[rustfmt::skip]
#[path = "tuya_spec.rs"]
mod spec;
pub use spec::{DEVICES, FINGERPRINTS, ZIGBEE_MODELS};
handles!(spec::TEXT);

/// `Fingerprint::device` of a fingerprint that belongs to a definition without imported
/// datapoints: when it is the best match, the device is not a Tuya datapoint device.
pub const OTHER_DEFINITION: u16 = u16::MAX;

pub enum Conv {
    Raw,
    /// Device value divided by the factor.
    Scale(f64),
    /// Reads divide by the factor; writes send the value unscaled (upstream divideByFromOnly).
    ScaleFrom(f64),
    /// Device values above `above` read as value − `modulus`; negative writes add `modulus`
    /// (signed calibrations, negative power readings).
    Wrap {
        above: i64,
        modulus: i64,
    },
    /// Linear map: property range [0]..[1] corresponds to device range [2]..[3].
    Range([i64; 4]),
    /// 100 − device value.
    Inverted,
    /// Boolean negation.
    Invert,
    /// True when the device value equals this number (read-only).
    Equals(i64),
    /// Named device values.
    Lookup(List<(Str, i64)>),
    /// Named device values. Any other device value reads as the fallback name, or not at all
    /// without one. A text report reads through the text table: a listed text as its name,
    /// any other as the `"*"` entry's name.
    LookupOr(List<(Str, i64)>, Option<Str>, List<(Str, Str)>),
    /// True for any nonzero bitmap or value (fault flags).
    NonZero,
    /// One schedule day as raw bytes: day byte, then hour, minute and temperature
    /// (tenths, big endian) per transition; the property is "HH:MM/T.T …". `checked` reads a
    /// report only when every time is a time of day (TRV603 `trv603ScheduleConverter`).
    Schedule {
        day: u8,
        transitions: u8,
        checked: bool,
    },
    /// The TRV603-WZ's day schedule (raw): a metadata byte (7), the count of the bytes that
    /// follow and per transition a time byte (hour × 10 + minute / 10) and the temperature in
    /// half degrees; the property is "HH:MM/T.T …".
    SchedulePairs,
    /// Ten periods of a day (raw, read-only): per 3 bytes the end of the period in 10-minute
    /// segments and its temperature in tenths (big endian); a period ending at 24:00 is the
    /// last. The property is "HH:MM/T …".
    ScheduleSegments,
    /// A circuit breaker's fault bitmap (read-only): the names of the set bits; `true` names
    /// bit 14 negative power instead of magnetism.
    Faults(bool),
    /// Packed electrical readings (raw): voltage, current and power properties.
    Phase {
        layout: u8,
        names: [Str; 3],
    },
    /// UTF-16BE text (raw).
    Utf16,
    /// Every report of the datapoint reads as this value (read-only; one scene per button).
    Static(Str),
    /// Packed protection records (raw): per 4 bytes an id, a state (0 OFF, 1 ON) and a value
    /// (u16, big endian); per known record (id, state property, value property or "" when the
    /// record has none, transform: [`THRESHOLD_TENTHS`], [`THRESHOLD_HALVES`],
    /// [`THRESHOLD_BAUD`], [`THRESHOLD_FORMAT`] or 0). With `layout` [`THRESHOLDS_ONE`] a write
    /// sends one record at its position, after zero records, the first record's value in one
    /// byte; with [`THRESHOLDS_ALL`] it sends every record whose values are known.
    Thresholds {
        layout: u8,
        records: List<(u8, Str, Str, u8)>,
    },
    /// A value datapoint read and written by the rules of its one [`Number`] entry.
    Number(List<Number>),
    /// One report carries several properties, each read by its own entry (an upstream entry
    /// without a name whose converter returns an object). The entries are read-only; a later
    /// upstream entry writes a property they read.
    Many(List<Datapoint>),
    /// True when the device value is one of `yes` (read-only); when `known` is not empty, a
    /// value it does not list is no reading.
    Among {
        yes: List<i64>,
        known: List<i64>,
    },
    /// A fault bitmap (read-only): the names of its listed set bits joined by `separator`, or
    /// `none` when no listed bit is set.
    Bits {
        flags: List<(Str, i64)>,
        none: Str,
        separator: Str,
    },
    /// An unsigned number of `width` big-endian bytes at `offset` (from the end when negative)
    /// of a raw datapoint at least `min_len` bytes long, divided by `divisor` (read-only); a
    /// number reported instead reads divided as well. With `names` the number reads as its
    /// name, and a number they do not list is no reading.
    Field {
        offset: i8,
        width: u8,
        min_len: u8,
        divisor: f64,
        names: List<(Str, i64)>,
    },
    /// A string datapoint's text without NUL characters, trimmed (read-only).
    Text,
    /// Text the device keeps as bytes, by `encoding` ([`CHARS_HEX`], [`CHARS_UTF8`],
    /// [`CHARS_LATIN1`], [`CHARS_PREFIXED`]); a write keeps the first `max` characters
    /// (UTF-16 code units, as upstream slices them), all when 0.
    Chars {
        encoding: u8,
        max: u8,
    },
    /// A write-only command: each name writes its value; every report reads as the text.
    Action(List<(Str, i64)>, Str),
    /// A raw value whose write may not be 0 (a cover limit only a reset clears).
    Limit,
    /// A write-only raw datapoint: `prefix`, the value rounded and clamped to [`min`, `max`],
    /// times `factor`, as 16 bits big-endian, then `suffix` (hex).
    Template {
        prefix: Str,
        suffix: Str,
        min: u16,
        max: u16,
        factor: u8,
    },
    /// Names written and read as the texts of a string datapoint.
    Texts(List<(Str, Str)>),
    /// The power datapoint (Boolean) of a thermostat whose `system_mode` combines a power and
    /// a mode datapoint: off reads "off", on reads the mode the device last reported
    /// (`system_mode_device`) or, before any, this default.
    Power(Str),
    /// The mode datapoint of such a thermostat, read as `system_mode`: its mode, or "off"
    /// while the device last reported its power off; a value outside `modes` reads as
    /// `fallback`, or as nothing without one. A write of "off" switches the `power`
    /// datapoint off; a mode switches it on and sends the mode as an enum.
    Mode {
        power: u8,
        modes: List<(Str, i64)>,
        fallback: Option<Str>,
    },
    /// Schedule transitions as (hour, minute, half degrees) byte triples (raw), read as
    /// "HH:MM/T …"; a write takes exactly this many transitions.
    Triples(u8),
}
/// [`Conv::Chars`] encodings: UTF-8 bytes each written as four hexadecimal digits in a string
/// datapoint, UTF-8 bytes, one byte per character, and UTF-8 after a zero byte and a 16-bit
/// big-endian length (the last three in a raw datapoint).
pub const CHARS_HEX: u8 = 0;
pub const CHARS_UTF8: u8 = 1;
pub const CHARS_LATIN1: u8 = 2;
pub const CHARS_PREFIXED: u8 = 3;
/// A value datapoint read as `device / divisor + offset`, the arithmetic upstream's inline
/// converters apply. Writes invert it and round to a whole device value (half up, as
/// JavaScript's `Math.round`).
pub struct Number {
    pub divisor: f64,
    pub offset: f64,
    /// Device values above the first number read divided by the second instead (a sensor
    /// that reports a finer resolution above a threshold); such a number is read-only.
    pub above: Option<(i64, f64)>,
    /// Reads are rounded to this many decimals; negative: not rounded.
    pub decimals: i8,
    /// Device values outside this range are no reading.
    pub valid: Option<(i64, i64)>,
    /// A device value that is no reading (a 32-bit -1, a 0 meaning unset).
    pub skip: Option<i64>,
    /// Property limits applied by [`NUMBER_REFUSE`], [`NUMBER_CLAMP`] or
    /// [`NUMBER_CLAMP_BOTH`]; [`NUMBER_ANY`] applies none.
    pub min: f64,
    pub max: f64,
    pub limit: u8,
    /// [`STEP_ANY`], [`STEP_ROUND`] (writes round the property to a whole number first) or
    /// [`STEP_WHOLE`] (writes must be whole numbers).
    pub step: u8,
    /// Device values above 32767 are negative (16-bit two's complement).
    pub signed16: bool,
}
/// [`Number::limit`]: no limits, writes outside refused, writes clamped, reads and writes
/// clamped.
pub const NUMBER_ANY: u8 = 0;
pub const NUMBER_REFUSE: u8 = 1;
pub const NUMBER_CLAMP: u8 = 2;
pub const NUMBER_CLAMP_BOTH: u8 = 3;
/// [`Number::step`].
pub const STEP_ANY: u8 = 0;
pub const STEP_ROUND: u8 = 1;
pub const STEP_WHOLE: u8 = 2;
/// [`Conv::Thresholds`] write layouts (zigbee-herdsman-converters `threshold_2`/`threshold_3`
/// and `encodeThresholds`).
pub const THRESHOLDS_ONE: u8 = 0;
pub const THRESHOLDS_ALL: u8 = 1;
/// [`Conv::Thresholds`] value transforms: tenths, halves, an RS-485 baud rate (1200 × 2^value)
/// and an RS-485 data format (81 N81, 82 E81, 83 O81, 84 N82).
pub const THRESHOLD_TENTHS: u8 = 1;
pub const THRESHOLD_HALVES: u8 = 2;
pub const THRESHOLD_BAUD: u8 = 3;
pub const THRESHOLD_FORMAT: u8 = 4;
/// [`Device::base`]: the time is pushed to the device at most hourly when it reports
/// (`forceTimeUpdates`, only with a time epoch), its datapoints are queried when it announces
/// itself (`queryOnDeviceAnnounce`), and setup binds its Basic cluster
/// (`bindBasicOnConfigure`).
pub const BASE_FORCE_TIME: u8 = 1;
pub const BASE_QUERY_ON_ANNOUNCE: u8 = 2;
pub const BASE_BIND_BASIC: u8 = 4;
/// Datapoint wire type used for writes.
#[derive(Clone, Copy)]
pub enum Wire {
    Bool,
    Value,
    Enum,
    /// Text (UTF-8 bytes).
    String,
    /// Raw bytes (schedules).
    Raw,
}
/// Epoch of the device's time synchronization answers (`tuyaBase` `timeStart`); `Unset` is
/// upstream's "off".
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TimeStart {
    Unset,
    Y1970,
    Y2000,
}
pub struct Datapoint {
    pub dp: u8,
    pub name: Str,
    pub conv: Conv,
    pub write: Option<Wire>,
    pub unit: Str,
}
pub struct Device {
    pub key: Str,
    pub model: Str,
    pub vendor: Str,
    pub description: Str,
    /// Cluster command datapoint writes use: 0x00 (dataRequest) or 0x04 (sendData).
    pub write_command: u8,
    pub time_start: TimeStart,
    /// `tuyaBase` options: [`BASE_FORCE_TIME`], [`BASE_QUERY_ON_ANNOUNCE`], [`BASE_BIND_BASIC`].
    pub base: u8,
    /// Seconds between datapoint queries (`tuyaBase` `queryIntervalSeconds`); 0 for none.
    pub query_interval: u32,
    /// Datapoints that decode reports: the first upstream entry of each datapoint.
    pub datapoints: List<Datapoint>,
    /// Write-only properties: later upstream entries for a datapoint whose first entry
    /// decodes it (or leaves it undecoded); they write the datapoint and never read it.
    pub write_aliases: List<Datapoint>,
}
/// One upstream fingerprint. Besides the names it can require the Basic application and
/// hardware versions and the endpoint layout; among the matching fingerprints the highest
/// priority wins, and the table lists ties in upstream candidate order.
pub struct Fingerprint {
    pub manufacturer: Str,
    pub model: Str,
    /// Index into `DEVICES`, or `OTHER_DEFINITION`.
    pub device: u16,
    pub priority: i8,
    pub application_version: Option<u8>,
    pub hardware_version: Option<u8>,
    /// The device's endpoints, in order, when the fingerprint names them.
    pub endpoints: Option<List<FingerprintEndpoint>>,
}
pub struct FingerprintEndpoint {
    pub id: u8,
    pub profile_id: Option<u16>,
    pub device_id: Option<u16>,
    pub input_clusters: Option<List<u16>>,
    pub output_clusters: Option<List<u16>>,
}

/// Each datapoint decodes once. Several datapoints may report one property (a curtain's
/// target and current position, one action per button); only the property's first upstream
/// entry, which may be a write alias, carries `write`.
impl Device {
    pub fn datapoint(&self, dp: u8) -> Option<&'static Datapoint> {
        self.datapoints.get().iter().find(|d| d.dp == dp)
    }
    /// The datapoint entry that writes a property, or its first source when it is read-only.
    pub fn named(&self, name: &str) -> Option<&'static Datapoint> {
        self.datapoints
            .get()
            .iter()
            .chain(self.write_aliases)
            .find(|d| d.name == name && d.write.is_some())
            .or_else(|| self.readers().find(|d| d.name == name))
    }
    /// Every entry that reads a property: the datapoints, with the entries of a datapoint
    /// read as several properties ([`Conv::Many`]) in its place.
    pub fn readers(&self) -> impl Iterator<Item = &'static Datapoint> {
        self.datapoints.get().iter().flat_map(|d| match d.conv {
            Conv::Many(entries) => entries.get(),
            _ => core::slice::from_ref(d),
        })
    }
    /// Every entry that reports a property.
    pub fn sources(&self, name: &str) -> impl Iterator<Item = &'static Datapoint> {
        self.readers().filter(move |d| d.name == name)
    }
}
