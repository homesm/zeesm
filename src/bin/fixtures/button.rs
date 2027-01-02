//! Independent fixture commands: repeated sequence numbers, valid level data,
//! malformed payloads and wrong direction/manufacturer/endpoint boundaries.
pub fn command(index: usize, ieee: String) -> zeesm::device_events::ClusterCommand {
    use zeesm::device_events::ClusterCommand;
    let mut command = ClusterCommand {
        ieee,
        endpoint: 1,
        cluster: 6,
        command: 1,
        sequence: 42,
        server_to_client: false,
        manufacturer: None,
        payload: vec![],
    };
    match index % 10 {
        0 | 1 => {}
        2 => {
            command.cluster = 8;
            command.command = 1;
            command.payload = vec![0, 30];
        }
        3 => {
            command.cluster = 8;
            command.command = 3;
        }
        4 => command.payload = vec![0],
        5 => command.server_to_client = true,
        6 => command.manufacturer = Some(0x117c),
        7 => command.endpoint = 2,
        8 => {
            command.cluster = 8;
            command.command = 1;
            command.payload = vec![2, 30];
        }
        _ => {
            command.cluster = 8;
            command.command = 2;
            command.payload = vec![1, 25, 5, 0];
        }
    }
    command
}

/// One round of fixture frames, sent after a global Read of OnOff on endpoint 1. The frames of a
/// round carry a sequence number of its own, and the trailing Default Response the one after it.
/// The round is recorded in the audit under that number before any of its frames leaves, so a
/// reader knows which round a Default Response answers.
#[allow(dead_code)] // The normalized emulator needs only command(); native ones need frames().
pub fn frames(
    requested: bool,
    audit: Option<&std::path::Path>,
) -> anyhow::Result<Vec<(u16, u8, Vec<u8>)>> {
    static SEQUENCE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(42);
    let sequence = SEQUENCE.fetch_add(2, std::sync::atomic::Ordering::Relaxed);
    if let Some(path) = audit {
        append(path, &serde_json::json!({"round": sequence}))?;
    }
    let mut frames: Vec<_> = (0..10)
        .map(|index| {
            let c = command(index, "0x00124b0000000001".into());
            let mut bytes = vec![
                (if requested { 1 } else { 0x11 })
                    | if c.server_to_client { 8 } else { 0 }
                    | if c.manufacturer.is_some() { 4 } else { 0 },
            ];
            if let Some(manufacturer) = c.manufacturer {
                bytes.extend(manufacturer.to_le_bytes());
            }
            bytes.extend([sequence, c.command]);
            bytes.extend(c.payload);
            // Wrong endpoint is absent from the synthetic interview in normalized
            // fixtures; native fixtures have endpoint 2, so use endpoint 240 instead.
            (
                c.cluster,
                if c.endpoint == 2 { 240 } else { c.endpoint },
                bytes,
            )
        })
        .collect();
    // A Default Response must never produce another Default Response.
    frames.push((6, 1, vec![0x08, sequence.wrapping_add(1), 0x0b, 1, 0]));
    Ok(frames)
}

#[allow(dead_code)]
fn append(path: &std::path::Path, record: &serde_json::Value) -> anyhow::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)?;
    writeln!(file, "{record}")?;
    Ok(())
}

#[allow(dead_code)]
pub fn response(
    path: Option<&std::path::Path>,
    cluster: u16,
    endpoint: u8,
    bytes: &[u8],
) -> anyhow::Result<bool> {
    let header = if bytes.first().is_some_and(|b| b & 4 != 0) {
        5
    } else {
        3
    };
    if bytes.len() < header || bytes[0] & 3 != 0 || bytes[header - 1] != 0x0b {
        return Ok(false);
    }
    anyhow::ensure!(
        bytes.len() == header + 2 && bytes[0] & 0x10 != 0,
        "malformed default response fixture"
    );
    if let Some(path) = path {
        append(
            path,
            &serde_json::json!({"endpoint":endpoint,"cluster":cluster,"bytes":bytes}),
        )?;
    }
    Ok(true)
}
