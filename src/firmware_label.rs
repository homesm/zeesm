//! Readable coordinator firmware names.
//!
//! Backends record a compact raw identity (for example `ZNP/1.1/2.7.1/20260310`) that restore and
//! recovery compare byte for byte, so it never changes format. This module derives the name a
//! user recognises from it for the API, UI and logs; unknown formats yield no label. It also
//! derives the Zigbee generation a network runs as, where the identity establishes one.

/// Zigbee 3.0 joining and security: the well-known joining key, install codes and the
/// trust-center link key update.
pub const ZIGBEE_3_0: &str = "3.0";
/// A Zigbee PRO stack released before Zigbee 3.0, without install codes or key update.
pub const ZIGBEE_PRE_3_0: &str = "pre-3.0";

/// The readable firmware name for a raw coordinator firmware identity.
pub fn label(raw: &str) -> Option<String> {
    let (kind, rest) = raw.split_once('/')?;
    let parts: Vec<&str> = rest.split('/').collect();
    match kind {
        "ZNP" => znp(&parts),
        "EZSP" => ezsp(&parts),
        "deCONZ" | "deconz" => deconz(&parts),
        "XBee" | "xbee" => xbee(&parts),
        "espzb" => espzb(&parts),
        "zhs" => zhs(rest),
        _ => None,
    }
}

/// The Zigbee generation a network on this firmware runs as: the joining and security baseline
/// zeesm forms and attaches, which is Zigbee 3.0 on every stack that supports it. Who runs the
/// Zigbee 4.0 key exchange on top of it is reported separately ([`zigbee4_keys`]). Families
/// whose identity does not establish the generation yield none.
pub fn zigbee_version(raw: &str) -> Option<&'static str> {
    label(raw)?;
    let (kind, rest) = raw.split_once('/')?;
    let parts: Vec<&str> = rest.split('/').collect();
    match kind {
        // Products 1 and 2 are Z-Stack 3; product 0 is Z-Stack 1.2 (Home Automation 1.2).
        "ZNP" => match znp_fields(&parts)?.0 {
            0 => Some(ZIGBEE_PRE_3_0),
            1 | 2 => Some(ZIGBEE_3_0),
            _ => None,
        },
        // Every EmberZNet release zeesm negotiates (EZSP 13 to 19), the ESP Zigbee SDK and
        // ZigbeeHostStack's own trust center are Zigbee 3.0 stacks.
        "EZSP" | "espzb" | "zhs" => Some(ZIGBEE_3_0),
        // ConBee II/RaspBee II and ConBee III firmware; the first ConBee and RaspBee are unknown.
        "deCONZ" | "deconz" => {
            matches!((deconz_firmware(&parts)? >> 8) & 0xff, 0x07 | 0x09).then_some(ZIGBEE_3_0)
        }
        // XBee 3 Zigbee 3.0 firmware is the 10xx line; S2C and earlier modules are unknown.
        "XBee" | "xbee" => (xbee_firmware(&parts)? >> 8 == 0x10).then_some(ZIGBEE_3_0),
        _ => None,
    }
}

/// Who runs Zigbee 4.0 key negotiation for this coordinator: EmberZNet 9 firmware built with
/// Zigbee 4.0 support runs it by itself (EZSP cannot report whether a build includes it), and
/// ZigbeeHostStack runs it on the host. Other stacks offer only the Zigbee 3.0 key exchange.
pub fn zigbee4_keys(raw: &str) -> Option<&'static str> {
    label(raw)?;
    let (kind, rest) = raw.split_once('/')?;
    match kind {
        "EZSP" => {
            let stack = u16::from_str_radix(rest.split('/').nth(1)?, 16).ok()?;
            (stack >> 12 >= 9).then_some(RADIO_FIRMWARE)
        }
        "zhs" => Some(HOST_STACK),
        _ => None,
    }
}
pub const RADIO_FIRMWARE: &str = "radio_firmware";
pub const HOST_STACK: &str = "host_stack";

/// SYS_VERSION: transport revision, product, major, minor and maintenance release, build revision.
fn znp(parts: &[&str]) -> Option<String> {
    let (product, release, build) = znp_fields(parts)?;
    let product = match product {
        0 => "Z-Stack 1.2",
        1 => "Z-Stack 3.x.0",
        2 => "Z-Stack 3.0.x",
        _ => "Z-Stack",
    };
    Some(if build == 0 {
        format!("{product} ({release})")
    } else {
        format!("{product} build {build} ({release})")
    })
}

/// The product, `major.minor.maint` release and build revision of a ZNP identity.
fn znp_fields(parts: &[&str]) -> Option<(u8, String, u32)> {
    let (product, release, build) = match parts {
        // Attach and creation: `transport.product/major.minor.maint/revision`.
        [ids, release, build] => {
            let (_, product) = ids.split_once('.')?;
            (
                product.parse::<u8>().ok()?,
                release.to_string(),
                build.parse::<u32>().ok()?,
            )
        }
        // Earlier attach identity without the build revision: `product/major/minor/maint`.
        [product, major, minor, maint] => (
            product.parse::<u8>().ok()?,
            format!("{major}.{minor}.{maint}"),
            0,
        ),
        _ => return None,
    };
    if release.split('.').any(|v| v.parse::<u8>().is_err()) {
        return None;
    }
    Some((product, release, build))
}

/// EmberZNet packs its stack version as one nibble each: major, minor, patch, special.
fn ezsp(parts: &[&str]) -> Option<String> {
    let [protocol, stack] = parts else {
        return None;
    };
    let protocol: u8 = protocol.parse().ok()?;
    if stack.len() != 4 {
        return None;
    }
    let stack = u16::from_str_radix(stack, 16).ok()?;
    let [a, b, c, d] = [12, 8, 4, 0].map(|shift| (stack >> shift) & 0xf);
    Some(format!("EmberZNet {a}.{b}.{c}.{d} (EZSP {protocol})"))
}

/// deCONZ firmware is shown as its 32-bit hex identity; byte 1 names the radio platform.
fn deconz(parts: &[&str]) -> Option<String> {
    let firmware = deconz_firmware(parts)?;
    let platform = match (firmware >> 8) & 0xff {
        0x05 => " (ConBee/RaspBee)",
        0x07 => " (ConBee II/RaspBee II)",
        0x09 => " (ConBee III)",
        _ => "",
    };
    Some(format!("deCONZ 0x{firmware:08x}{platform}"))
}

fn deconz_firmware(parts: &[&str]) -> Option<u32> {
    let value = parts.first()?;
    let value = value.strip_prefix("0x").unwrap_or(value);
    if value.len() != 8 {
        return None;
    }
    u32::from_str_radix(value, 16).ok()
}

/// XBee `VR` is conventionally written as four hex digits.
fn xbee(parts: &[&str]) -> Option<String> {
    xbee_firmware(parts).map(|v| format!("XBee {v:04X}"))
}

fn xbee_firmware(parts: &[&str]) -> Option<u16> {
    let value = parts.first()?;
    let value = value.strip_prefix("0x").unwrap_or(value);
    if value.len() != 4 {
        return None;
    }
    u16::from_str_radix(value, 16).ok()
}

/// ESP Zigbee NCP: protocol `major.minor` and firmware `a.b.c`.
fn espzb(parts: &[&str]) -> Option<String> {
    let [protocol, firmware] = parts else {
        return None;
    };
    let numeric = |v: &str, n| {
        let fields: Vec<&str> = v.split('.').collect();
        fields.len() == n && fields.iter().all(|f| f.parse::<u8>().is_ok())
    };
    (numeric(protocol, 2) && numeric(firmware, 3))
        .then(|| format!("ESP Zigbee NCP {firmware} (protocol {protocol})"))
}

/// The RCP reports a free-form NCP version string; `rcp` means it reported none.
fn zhs(version: &str) -> Option<String> {
    Some(if version == "rcp" {
        "ZigbeeHostStack on RCP".into()
    } else {
        format!("ZigbeeHostStack on {version}")
    })
}

#[cfg(test)]
mod tests {
    use super::{
        HOST_STACK, RADIO_FIRMWARE, ZIGBEE_3_0, ZIGBEE_PRE_3_0, label, zigbee_version, zigbee4_keys,
    };

    #[test]
    fn emberznet_9_firmware_and_the_host_stack_run_the_zigbee_4_key_exchange() {
        assert_eq!(zigbee4_keys("EZSP/19/9110"), Some(RADIO_FIRMWARE));
        assert_eq!(zigbee4_keys("EZSP/18/9000"), Some(RADIO_FIRMWARE));
        assert_eq!(zigbee4_keys("EZSP/14/8020"), None);
        assert_eq!(zigbee4_keys("EZSP/19/8432"), None);
        assert_eq!(zigbee4_keys("EZSP/19/zzzz"), None);
        assert_eq!(zigbee4_keys("zhs/rcp"), Some(HOST_STACK));
        assert_eq!(zigbee4_keys("ZNP/1.1/2.7.1/20260310"), None);
    }

    #[test]
    fn labels_each_backend() {
        for (raw, expected) in [
            (
                "ZNP/2.1/2.7.1/20260310",
                "Z-Stack 3.x.0 build 20260310 (2.7.1)",
            ),
            ("ZNP/1/2/7/1", "Z-Stack 3.x.0 (2.7.1)"),
            ("ZNP/2.0/2.6.3/0", "Z-Stack 1.2 (2.6.3)"),
            ("EZSP/13/7410", "EmberZNet 7.4.1.0 (EZSP 13)"),
            (
                "deCONZ/26780700",
                "deCONZ 0x26780700 (ConBee II/RaspBee II)",
            ),
            ("deconz/0x26520900/0x010b", "deCONZ 0x26520900 (ConBee III)"),
            ("XBee/1012", "XBee 1012"),
            ("xbee/0x101a", "XBee 101A"),
            ("espzb/1.0/1.2.3", "ESP Zigbee NCP 1.2.3 (protocol 1.0)"),
            ("zhs/rcp", "ZigbeeHostStack on RCP"),
            (
                "zhs/SL-OPENTHREAD/2.4.0",
                "ZigbeeHostStack on SL-OPENTHREAD/2.4.0",
            ),
        ] {
            assert_eq!(label(raw).as_deref(), Some(expected), "{raw}");
        }
    }

    #[test]
    fn rejects_unknown_or_malformed() {
        for raw in [
            "",
            "test@1",
            "ZNP/x/2/7/1",
            "ZNP/2.1/2.7/x",
            "EZSP/13/74",
            "deCONZ/zz",
            "XBee/1",
        ] {
            assert_eq!(label(raw), None, "{raw}");
            assert_eq!(zigbee_version(raw), None, "{raw}");
        }
    }

    #[test]
    fn derives_the_zigbee_generation_only_where_the_identity_establishes_it() {
        for (raw, expected) in [
            ("ZNP/2.1/2.7.1/20260310", Some(ZIGBEE_3_0)),
            ("ZNP/1/2/7/1", Some(ZIGBEE_3_0)),
            ("ZNP/2.2/2.7.2/20230507", Some(ZIGBEE_3_0)),
            ("ZNP/2.0/2.6.3/0", Some(ZIGBEE_PRE_3_0)),
            ("ZNP/2.7/2.7.1/1", None),
            ("EZSP/14/8020", Some(ZIGBEE_3_0)),
            ("EZSP/19/9000", Some(ZIGBEE_3_0)),
            ("deCONZ/26780700", Some(ZIGBEE_3_0)),
            ("deconz/0x26520900/0x010b", Some(ZIGBEE_3_0)),
            ("deCONZ/26330500", None),
            ("XBee/1012", Some(ZIGBEE_3_0)),
            ("xbee/0x4061", None),
            ("espzb/1.0/1.2.3", Some(ZIGBEE_3_0)),
            ("zhs/rcp", Some(ZIGBEE_3_0)),
        ] {
            assert_eq!(zigbee_version(raw), expected, "{raw}");
        }
    }
}
