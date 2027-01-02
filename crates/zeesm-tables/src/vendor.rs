//! Manufacturer-specific attribute definitions imported from zigbee-herdsman-converters.
// Generated tables keep their generator layout; cargo fmt leaves them alone.
#[rustfmt::skip]
#[path = "vendor_spec.rs"]
mod spec;
pub use spec::{DEVICES, FINGERPRINTS};
handles!(spec::TEXT);

pub enum Conv {
    /// Device value divided by the scale.
    Numeric(f64),
    /// Named on and off device values.
    Binary((Str, i64), (Str, i64)),
    Lookup(List<(Str, i64)>),
    /// Named bits of a read-only status bitmap, read as "a | b", or "normal" when none is set.
    Flags(List<(u8, Str)>),
    /// A write-only on/off setting sent as fixed octet-string frames (hex), one write each:
    /// older Aqara plugs and relays configure through Basic 0xFFF0 this way.
    Frames(List<Str>, List<Str>),
    /// A choice whose options each send their own writes (a buzzer's mute and alarm, a
    /// curtain's recalibration and limit moves); see [`Step`].
    Steps(List<Step>),
    /// An unsigned mask of `width` bytes after a fixed prefix (hex) in an octet string:
    /// the Aqara presence radars' detection zones.
    Bits(Str, u8),
    /// The same mask read as the distance its low zones cover, `step` metres per zone.
    Reach(Str, u8, f64),
    /// One end of a daily time window ("HH:MM") in a uint32 of start hour, start minute, end
    /// hour and end minute bytes; `true` is the end. Writing one end keeps the other.
    Clock(bool),
    /// A write-only list of up to this many colours ("#rrggbb,#rrggbb"), sent as an octet
    /// string of a zero byte, the count and each colour's CIE xy scaled to 16 bits, big-endian.
    Colors(u8),
    /// The W500 thermostat's external NTC sensor: its resistance at 25 °C in kΩ (`false`,
    /// reported in Ω from 1,000 up) or its beta value (`true`), which the device keeps in the
    /// low 16 bits of a single-precision float.
    Ntc(bool),
    /// Write-only colours of light segments 1 to this many: groups "1-5,7=#ff0000;8=#00ff00",
    /// one write per colour of a 4-byte segment mask (segment 1 the top bit), four zero bytes
    /// and the colour's 16-bit CIE xy, big-endian (the T1M ceiling light's ring).
    Segments(u8),
    /// The T1 light strip's write-only segment colours (`false`, same groups, with its observed
    /// level and an 8-byte mask) or effect segments (`true`, "1-5,7", odd, even, halves and
    /// thirds), sized from its observed length, five segments per metre.
    Strip(bool),
    /// One field of the bath heater T1's packed uint64 state (0xFCC0 0x024F): see
    /// [`BATH_FIELDS`]. Writes fill the fields they leave alone with ones.
    Bath(u8),
    /// One end of a daily window in minutes since midnight: start in the low 16 bits of a
    /// uint32, end (`true`) in the high 16 bits ("HH:MM"). Writing one end keeps the other.
    Minutes(bool),
    /// One value of the Lumi message protocol on 0xFCC0 0xFFF1 (pet feeder, smart toilet): an
    /// octet string of 0x00, 0x02, a sequence number, the value's 32-bit code, its length and
    /// the value, big-endian. (code, width, named values): widths 1, 2 and 4 are numbers, named
    /// when values are given; [`MESSAGE_SCHEDULE`], [`MESSAGE_SOURCE`] and [`MESSAGE_SIZE`]
    /// are the feeder's schedule text and feeding report fields.
    Message(u32, u8, List<(Str, i64)>),
    /// A smart panel switch label: an octet string of the icon (1-11) and the text; `true` is
    /// the text. Writing one keeps the other's observed value.
    Label(bool),
    /// Settings Aqara hubs send as framed messages to 0xFCC0 0xFFF2: the external sensor
    /// (0 sensor, 1 external temperature, 2 external humidity) and the W100 thermostat (3
    /// thermostat mode, 4 system mode, 5 setpoint, 6 fan mode, 7 the unused D field); see
    /// [`FRAME_FIELDS`].
    Frame(u8),
    /// A running state from a valve position: "heat" while open at all, "idle" when closed.
    Running,
    /// A read-only state: the first name from this value of the attribute up, the second below
    /// it; "true" and "false" are a boolean (Stelpro, Sinopé and Eurotronic thermostats heat
    /// while their heating demand is 10 % or more; a Legrand power alarm is active above 0;
    /// Schneider heaters run while their demand is above 0).
    AtLeast(f64, Str, Str),
    /// Energy a meter keeps in a Metering attribute, read as reported and scaled by the
    /// multiplier and divisor its endpoint's Metering capability observed, unscaled until they
    /// are known (BITUO phase energy in the tier summations, bituo_technik.ts `phase_energy`);
    /// read-only.
    Metered,
    /// A number divided by the scale, except one raw value that reads and writes as a name
    /// (Sinopé floor limits read -32768 as "off", the auxiliary load 65535 as "disabled").
    Sentinel(f64, i64, Str),
    /// A write-only colour, "#rrggbb", sent as the 24-bit number red + green × 256 + blue ×
    /// 65536 (Sinopé LED colours).
    Rgb,
    /// A write-only clock: seconds since 2000-01-01 in local time, the gateway's own time when
    /// written as "now" or empty (Sinopé thermostats' displayed time).
    LocalTime,
    /// A time of day kept as seconds, read and written as "HH:MM" (the seconds past midnight
    /// of the value; Bacchus presence sensors' Time cluster local time and day window).
    DayTime,
    /// An attribute whose reports are presses, which the device's press component decodes:
    /// the entry only carries the reporting its definition configures (Sinopé switches'
    /// action report). It is no setting, is never read and decodes to nothing.
    Press,
    /// One value of the IKEA STARKVIND air purifier (cluster 0xFC7D) that upstream derives
    /// from a raw attribute; see [`PURIFIER_FIELDS`].
    Purifier(u8),
    /// A setting written with a cluster-specific command; see [`Command`].
    Command(Command),
    /// A number in the high byte of a 16-bit attribute, written with 0xFF in the low byte:
    /// the minimum brightness of Tuya lights (Level Control 0xFC00).
    HighByte,
    /// One endpoint's inching of Tuya switches (1-6): its enable flag (`false`, ENABLE or
    /// DISABLE) or its seconds (`true`). The device keeps three-byte records (state byte, then
    /// the seconds big-endian) as base64 text in cluster 0xE000 0xD003 and takes a record as
    /// that text in command 0xFB; the state byte is 2^(n-1) for endpoint n > 1, plus 1 when
    /// enabled.
    Inching(u8, bool),
    /// A whole number from the minimum to the maximum that the device keeps as
    /// `round(offset + value × scale)`, read back as `round((raw − offset) / scale)` (Candeo
    /// dimmers' minimum brightness level, Tuya TS110E dimmers' brightness limits): (scale,
    /// offset, minimum, maximum).
    Affine(f64, f64, u16, u16),
    /// A read-only version kept as an octet string: its bytes joined with dots ("1.4.2"), or
    /// with `true` their decimal digits read as one number (Develco and frient primary
    /// software and hardware versions).
    Version(bool),
    /// One bit of a bitmap attribute, read as the first name when set and the second when
    /// clear. A write sends the whole bitmap with the other bits as their settings were
    /// observed, clear where unknown (SONOFF detached relay outlets).
    MaskBit(u8, Str, Str),
    /// One field of a SONOFF channel's inching, which the device takes in one eWeLink
    /// protocol command and never reports ([`EWELINK_CONTROL`], [`EWELINK_TIME`] or
    /// [`EWELINK_MODE`]; the channel, 0 or 1; the longest time in half seconds). The three
    /// fields of a channel are written together.
    Ewelink(u8, u8, u32),
}
/// [`Conv::Ewelink`] fields: inching on or off (ENABLE, DISABLE), its time in seconds (half
/// second steps) and whether the relay switches off or on after it (ON, OFF).
pub const EWELINK_CONTROL: u8 = 0;
pub const EWELINK_TIME: u8 = 1;
pub const EWELINK_MODE: u8 = 2;
/// A setting sent as a cluster-specific command of the entry's cluster (Tuya lights' do not
/// disturb and start-up colour, the countdown's On With Timed Off): the payload is `prefix`,
/// the value as `width` little-endian bytes `repeat` times, then `suffix` (hex).
#[derive(Clone, Copy)]
pub struct Command {
    pub id: u8,
    pub prefix: Str,
    pub width: u8,
    pub repeat: u8,
    pub suffix: Str,
    /// The largest value the device accepts; 0 allows the whole width.
    pub maximum: u32,
    /// Named values (a boolean's are "true" and "false"); empty for a number.
    pub values: List<(Str, i64)>,
    /// Whether the entry's attribute reports the value; otherwise the setting is write-only
    /// and its attribute is 0xFFFF, which no cluster defines.
    pub read: bool,
}
/// [`Conv::Purifier`] values by number: the fan's on/off state (fan mode 0 is off; on starts
/// auto mode), the running fan speed 0-9 from the fan speed attribute, the PM2.5 reading
/// (65535 unknown), the air quality it gives and whether the filter has run six months.
pub const PURIFIER_FIELDS: [&str; 5] = [
    "fan_state",
    "fan_speed",
    "pm25",
    "air_quality",
    "replace_filter",
];
/// [`Conv::Frame`] settings by number; 8 and 9 are the W600's temperature source (read from
/// 0xFCC0 0x0280) and its external temperature input, 10 and 11 the E1 radiator valve's
/// temperature source (read from 0xFCC0 0x027E) and its schedule (0xFCC0 0x0276).
pub const FRAME_FIELDS: [&str; 12] = [
    "sensor",
    "external_temperature",
    "external_humidity",
    "thermostat_mode",
    "system_mode",
    "occupied_heating_setpoint",
    "fan_mode",
    "unused",
    "sensor",
    "external_temperature_input",
    "sensor",
    "schedule_settings",
];
/// [`Conv::Message`] widths of the feeder's schedule ("everyday 07:30 2; workdays 18:00 1")
/// and of the source and size in its feeding report.
pub const MESSAGE_SCHEDULE: u8 = 0xfd;
pub const MESSAGE_SOURCE: u8 = 0xfe;
pub const MESSAGE_SIZE: u8 = 0xff;
/// [`Conv::Bath`] fields: target temperature, current temperature, operating mode, system
/// mode, running state, power, fan speed and swing.
pub const BATH_FIELDS: [&str; 8] = [
    "current_heating_setpoint",
    "local_temperature",
    "operating_mode",
    "system_mode",
    "running_state",
    "heater_power",
    "fan_mode",
    "swing_mode",
];
/// One option of a [`Conv::Steps`] choice: its name, the raw value it reads as when the
/// device reports the attribute (`None` when it is only written), and its writes in order as
/// (cluster, attribute, ZCL type, little-endian value hex) with the attribute's manufacturer
/// code. An option without writes is a reported state, not something to set.
pub type Step = (Str, Option<i64>, List<(u16, u16, u8, Str)>);
pub struct Attribute {
    pub name: Str,
    pub cluster: u16,
    pub attribute: u16,
    /// ZCL data type.
    pub kind: u8,
    pub manufacturer: Option<u16>,
    pub write: bool,
    pub unit: Str,
    pub conv: Conv,
    /// Reporting the definition configures: minimum and maximum interval (s), raw change.
    pub reporting: Option<(u16, u16, u32)>,
    /// Decimal places a scaled reading is rounded to.
    pub precision: Option<u8>,
    /// The endpoint of a per-endpoint setting (a multi-gang switch's decoupled mode);
    /// otherwise the vendor component's endpoint.
    pub endpoint: Option<u8>,
    /// The length in bytes of the upstream endpoint name (`left`, `l2`) that ends a
    /// per-endpoint setting's name after an underscore; 0 without one.
    pub endpoint_name: u8,
    /// Whether the attribute is read and its reports decoded. A write-only setting (upstream
    /// writes it and never decodes it) is `false`: it has no reported state, and its writes
    /// are the only evidence of its value.
    pub read: bool,
    /// Whether this is a property of the standard capability of the attribute's cluster that
    /// the device reads its own way rather than a manufacturer setting: it is decoded onto the
    /// standard component under this name and replaces the standard decoding of that name from
    /// the attribute (Acova's system modes in Thermostat 0x001C, Stelpro's own mode 0x401C whose
    /// 5 is `system_mode` auto, the heating Stelpro and Sinopé thermostats derive from their
    /// heating demand). A lookup without values hides a standard reading the device fills with
    /// nonsense (the Acova ALCANTARA2's local temperature).
    pub standard: bool,
}
impl Attribute {
    /// The upstream name of a per-endpoint setting's endpoint (`left` in
    /// `operation_mode_left`).
    pub fn endpoint_label(&self) -> Option<&'static str> {
        let name = self.name.get();
        let len = usize::from(self.endpoint_name);
        (len > 0 && len < name.len()).then(|| &name[name.len() - len..])
    }
}
pub struct Device {
    pub key: Str,
    pub model: Str,
    pub vendor: Str,
    pub description: Str,
    pub attributes: List<Attribute>,
    /// How the device's light takes its level: [`LIGHT_STANDARD`], [`LIGHT_ON_FIRST`] or
    /// [`LIGHT_TUYA_LEVEL`].
    pub light: u8,
}
/// [`Device::light`]: the standard Level Control commands and Current Level.
pub const LIGHT_STANDARD: u8 = 0;
/// Standard commands, with On sent before a level change that switches the light on (Tuya
/// TS110E dimmers that do not switch off with their own button otherwise).
pub const LIGHT_ON_FIRST: u8 = 1;
/// Tuya's Move To Level (Level Control command 0xF0, level 0-1000) and the level reported in
/// attribute 0xF000 (0-1000) instead of Current Level.
pub const LIGHT_TUYA_LEVEL: u8 = 2;
