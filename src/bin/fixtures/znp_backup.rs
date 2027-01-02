//! Independent read-only model of the Z-Stack NV memory a coordinator backup reads: the network
//! information base, the active network key, the trust-center link key seed and the address
//! manager, link key, APS key data, trust-center link key and security material tables. Items
//! are laid out packed (8051) or with 16-bit alignment (ARM), as legacy per-entry items
//! (Z-Stack 3.0.x) or sub-items of the Z-Stack NV system (Z-Stack 3.x.0). Key material comes
//! from a private input file, or is generated at startup; no production encoder is used.
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;

const SYS: u8 = 0x01;
/// The emulated coordinator's IEEE address doubles as its extended PAN ID.
const COORDINATOR: u64 = 0x00124b0000000000;
const CHILD: u64 = 0x00124b0000000001;
const ROUTER: u64 = 0x00124b0000000002;
const BOUND_ONLY: u64 = 0x00124b0000000003;

#[derive(serde::Deserialize)]
struct Input {
    network: String,
    seed: String,
    router: String,
    frame_counter: u32,
    shift: u8,
}
fn key(text: &str) -> Result<[u8; 16]> {
    let mut key = [0; 16];
    hex::decode_to_slice(text, &mut key).context("fixture key")?;
    Ok(key)
}

pub struct Store {
    aligned: bool,
    extended: bool,
    pan_id: u16,
    network: [u8; 16],
    seed: [u8; 16],
    router: [u8; 16],
    frame_counter: u32,
    shift: u8,
}
impl Store {
    /// `product` 2 is Z-Stack 3.0.x (legacy items); other products get Z-Stack 3.x.0 tables.
    pub fn new(
        path: Option<&std::path::Path>,
        product: u8,
        layout: &str,
        pan_id: u16,
    ) -> Result<Self> {
        let (network, seed, router, frame_counter, shift) = match path {
            Some(path) => {
                let input: Input = serde_json::from_slice(&std::fs::read(path)?)?;
                (
                    key(&input.network)?,
                    key(&input.seed)?,
                    key(&input.router)?,
                    input.frame_counter,
                    input.shift,
                )
            }
            None => (rand::random(), rand::random(), rand::random(), 4096, 0),
        };
        Ok(Self {
            aligned: layout == "aligned",
            extended: product != 2,
            pan_id,
            network,
            seed,
            router,
            frame_counter,
            shift,
        })
    }
    /// Appends a 16-bit value, padded to an even offset in the aligned layout.
    fn word(&self, out: &mut Vec<u8>, value: u16) {
        if self.aligned && out.len() % 2 == 1 {
            out.push(0);
        }
        out.extend(value.to_le_bytes());
    }
    fn long(&self, out: &mut Vec<u8>, value: u32) {
        if self.aligned && out.len() % 2 == 1 {
            out.push(0);
        }
        out.extend(value.to_le_bytes());
    }
    fn nib(&self, channel: u8) -> Vec<u8> {
        let mut n = vec![];
        // Sequence number through capability flags; security level 5 is the 13th byte.
        n.extend([0, 5, 2, 20, 15, 5, 0, 3, 0, 4, 0, 1, 5, 0, 0x8e]);
        self.word(&mut n, 7); // transaction persistence time
        n.extend([2, 5, 60]);
        self.word(&mut n, 0x0000); // this device's network address
        n.push(channel);
        self.word(&mut n, 0x0000); // coordinator address
        n.extend(COORDINATOR.to_le_bytes());
        self.word(&mut n, self.pan_id);
        n.push(9); // network state
        self.long(&mut n, 1 << channel);
        n.extend([15, 15, 3, 0]);
        self.long(&mut n, 0);
        self.long(&mut n, 0);
        n.push(0); // depth
        n.extend(COORDINATOR.to_le_bytes()); // extended PAN ID
        n.push(1); // network key loaded
        n.extend([0; 34]); // two spare key descriptors
        n.extend([0, 0, 15, 255, 0, 1, 120, 10, 1]);
        self.word(&mut n, 0x0000); // network manager
        self.word(&mut n, 0);
        n.push(0); // update ID
        if self.aligned && n.len() % 2 == 1 {
            n.push(0);
        }
        n
    }
    fn address(&self, user: u8, nwk: u16, ieee: u64) -> Vec<u8> {
        let mut e = vec![user];
        self.word(&mut e, nwk);
        e.extend(ieee.to_le_bytes());
        e
    }
    fn addresses(&self) -> Vec<Vec<u8>> {
        let mut rows = vec![
            self.address(0x03, 0x1234, CHILD),
            self.address(0x02, 0x5678, ROUTER),
            // A binding-only entry is not a backed-up device.
            self.address(0x04, 0x2222, BOUND_ONLY),
        ];
        rows.extend((0..5).map(|_| {
            let mut e = vec![0];
            if self.aligned {
                e.push(0xff);
            }
            e.extend([0xff; 10]);
            e
        }));
        rows
    }
    fn link_keys(&self) -> Vec<u8> {
        let size = if self.aligned { 6 } else { 5 };
        let mut t = 4u16.to_le_bytes().to_vec();
        let mut entry = 1u16.to_le_bytes().to_vec(); // the router's address entry
        let key = if self.extended { 0 } else { 0x0201u16 };
        entry.extend(key.to_le_bytes());
        entry.push(1);
        entry.resize(size, 0);
        t.extend(&entry);
        for _ in 0..3 {
            let mut empty = 0xfffeu16.to_le_bytes().to_vec();
            empty.resize(size, 0);
            t.extend(empty);
        }
        t
    }
    fn key_data(&self) -> Vec<Vec<u8>> {
        let mut first = self.router.to_vec();
        first.extend(200u32.to_le_bytes());
        first.extend(20u32.to_le_bytes());
        let mut rows = vec![first];
        rows.extend((0..3).map(|_| vec![0; 24]));
        rows
    }
    fn trust_center(&self) -> Vec<Vec<u8>> {
        let mut first = 100u32.to_le_bytes().to_vec();
        first.extend(50u32.to_le_bytes());
        first.extend(CHILD.to_le_bytes());
        first.extend([2, 0, self.shift]);
        let size = if self.aligned { 20 } else { 19 };
        first.resize(size, 0);
        // Z-Stack fills this table from its end.
        let mut rows: Vec<Vec<u8>> = (0..3).map(|_| vec![0; size]).collect();
        rows.push(first);
        rows
    }
    fn material(&self) -> Vec<Vec<u8>> {
        let mut current = self.frame_counter.to_le_bytes().to_vec();
        current.extend(COORDINATOR.to_le_bytes());
        // A larger generic counter must not replace the network's own entry.
        let mut generic = (self.frame_counter + 5).to_le_bytes().to_vec();
        generic.extend([0xff; 8]);
        let mut rows = vec![current];
        rows.extend((0..2).map(|_| vec![0; 12]));
        rows.push(generic);
        rows
    }
    fn items(&self, channel: u8) -> BTreeMap<u16, Vec<u8>> {
        let mut key_info = vec![0];
        key_info.extend(self.network);
        let mut items = BTreeMap::from([
            (0x0021, self.nib(channel)),
            (0x003a, key_info),
            (0x004c, self.link_keys()),
            (0x0101, self.seed.to_vec()),
        ]);
        if !self.extended {
            items.insert(0x0023, self.addresses().concat());
            for (start, rows) in [
                (0x0075u16, self.material()),
                (0x0111, self.trust_center()),
                (0x0201, self.key_data()),
            ] {
                for (i, row) in rows.into_iter().enumerate() {
                    items.insert(start + i as u16, row);
                }
            }
        }
        items
    }
    fn table(&self, item: u16) -> Vec<Vec<u8>> {
        match item {
            1 => self.addresses(),
            4 => self.trust_center(),
            6 => self.key_data(),
            7 => self.material(),
            _ => vec![],
        }
    }
    pub fn reply(
        &self,
        subsystem: u8,
        command: u8,
        p: &[u8],
        channel: u8,
    ) -> Result<Option<Vec<u8>>> {
        if subsystem != SYS {
            return Ok(None);
        }
        let item = |at: usize| -> Result<u16> {
            ensure!(p.len() >= at + 2, "short NV request");
            Ok(u16::from_le_bytes([p[at], p[at + 1]]))
        };
        Ok(Some(match command {
            0x13 => {
                let length = self.items(channel).get(&item(0)?).map_or(0, Vec::len);
                (length as u16).to_le_bytes().to_vec()
            }
            0x08 | 0x1c => {
                let offset = if command == 0x08 {
                    usize::from(*p.get(2).context("short NV read")?)
                } else {
                    usize::from(item(2)?)
                };
                match self.items(channel).get(&item(0)?) {
                    Some(value) if offset < value.len() => {
                        let chunk = &value[offset..value.len().min(offset + 200)];
                        let mut r = vec![0, chunk.len() as u8];
                        r.extend(chunk);
                        r
                    }
                    _ => vec![0x0a, 0],
                }
            }
            0x32 | 0x33 if self.extended => {
                ensure!(
                    p.first() == Some(&1),
                    "only the Z-Stack NV system is modelled"
                );
                let rows = self.table(item(1)?);
                let row = rows.get(usize::from(item(3)?));
                if command == 0x32 {
                    (row.map_or(0, Vec::len) as u32).to_le_bytes().to_vec()
                } else {
                    ensure!(p.len() == 8 && item(5)? == 0, "unsupported NV read");
                    match row {
                        Some(row) if usize::from(p[7]) == row.len() => {
                            let mut r = vec![0, row.len() as u8];
                            r.extend(row);
                            r
                        }
                        _ => vec![0x0a, 0],
                    }
                }
            }
            _ => return Ok(None),
        }))
    }
}
