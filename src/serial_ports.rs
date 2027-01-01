//! What this machine says about its serial ports, read without opening any of them: the board
//! and its own radios (an SMHUB's device tree and the model its boot record names), the system
//! console and a Bluetooth chip attached to a serial port, which are never offered as a radio,
//! and whether another program holds a port.
//!
//! A program holds a port in a way zeesm sees when it locks it (`flock` or `fcntl`, as zeesm,
//! Zigbee2MQTT's serial library and pyserial's exclusive mode do; listed in `/proc/locks` for
//! every account), when it is a program of this account or zeesm runs as root (its open files in
//! `/proc/<pid>/fd`), when its command line names the port (as `hciattach` and `getty` do), or
//! when it left a UUCP lock file. A port opened with `TIOCEXCL` (zeesm, Zigbee2MQTT) refuses a
//! second opener with `EBUSY` before anything is set on it. Where none of these can be read, as
//! off Linux, nobody can tell whether a port is in use.

use std::io::Read;
use std::path::{Path, PathBuf};

/// Bytes read of a small system file.
const SMALL: u64 = 16 * 1024;
/// Characters of a program's name kept.
const NAME: usize = 32;

/// Where the facts are read: this system, or a test's folders.
#[derive(Clone)]
pub struct System {
    pub dev: PathBuf,
    pub sys: PathBuf,
    pub proc_dir: PathBuf,
    pub run: PathBuf,
    /// Folders of UUCP lock files (`LCK..ttyS1`).
    pub lock_dirs: Vec<PathBuf>,
    /// This process, whose own open ports are zeesm's.
    pub pid: u32,
}

impl System {
    pub fn here() -> Self {
        System {
            dev: "/dev".into(),
            sys: "/sys".into(),
            proc_dir: "/proc".into(),
            run: "/run".into(),
            lock_dirs: vec!["/var/lock".into(), "/run/lock".into()],
            pid: std::process::id(),
        }
    }
}

/// A board whose own radios have names: an SMHUB, by its device tree's `compatible`.
#[derive(Debug, PartialEq)]
pub struct Board {
    pub name: &'static str,
    pub slots: Vec<Slot>,
}

/// One radio slot of a board.
#[derive(Debug, PartialEq)]
pub struct Slot {
    pub port: String,
    pub title: &'static str,
    /// The radio chip the board's model has in this slot, when its boot record names the model.
    pub chip: Option<&'static str>,
    /// Whether the slot takes an add-on radio, which is offered only where one is fitted.
    pub add_on: bool,
}

/// A board: its device tree compatible string, its name, and each radio slot's port and title.
type BoardRadios = (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
);
/// The SMHUB boards.
const BOARDS: [BoardRadios; 3] = [
    (
        "smlight,smhub",
        "SMHUB",
        &[
            ("ttyS1", "SMHUB radio 1"),
            ("ttyS2", "SMHUB radio 2"),
            ("ttyS3", "SMHUB add-on radio"),
        ],
    ),
    (
        "smlight,nanomr",
        "SMHUB NanoMR",
        &[("ttyS1", "SMHUB radio 1"), ("ttyS2", "SMHUB radio 2")],
    ),
    ("smlight,nano", "SMHUB Nano", &[("ttyS1", "SMHUB radio")]),
];
const CC2652P: &str = "TI CC2652P";
const CC2652P7: &str = "TI CC2652P7";
const CC2674P10: &str = "TI CC2674P10";
const MG21: &str = "Silicon Labs EFR32MG21";
const MG24: &str = "Silicon Labs EFR32MG24";
const MG26: &str = "Silicon Labs EFR32MG26";
const ZG23: &str = "Silicon Labs ZG23 (Z-Wave)";
/// The chips of each SMHUB model, by slot, as the hub's own radio flasher pairs them.
const MODELS: [(&str, &[&str]); 15] = [
    ("essential", &[CC2652P, MG21, ZG23]),
    ("premium", &[CC2674P10, MG24, ZG23]),
    ("nanop1", &[CC2652P]),
    ("nanop7", &[CC2652P7]),
    ("nanop10", &[CC2674P10]),
    ("nanomg21", &[MG21]),
    ("nanomg24", &[MG24]),
    ("nanomg26", &[MG26]),
    ("nanomr1", &[CC2652P7, MG21]),
    ("nanomr2", &[CC2652P, MG21]),
    ("nanomr3", &[CC2674P10, MG24]),
    ("nanomr4", &[CC2674P10, MG26]),
    ("nanomr5", &[MG24, MG24]),
    ("nanomr6", &[CC2652P7, MG24]),
    ("nanomr7", &[CC2652P7, MG26]),
];

/// The SMHUB board this is, from the device tree, with the chips of the model the hub's boot
/// record (`/run/eeprom.log`, written from the board's EEPROM at start) names.
pub fn board(system: &System) -> Option<Board> {
    let compatible = read_small(&system.proc_dir.join("device-tree/compatible"))?;
    let compatible: Vec<&str> = compatible.split('\0').collect();
    let (_, name, ports) = BOARDS.iter().find(|(c, _, _)| compatible.contains(c))?;
    let model = read_small(&system.run.join("eeprom.log")).and_then(|log| {
        log.lines().find_map(|line| {
            let value = line
                .trim()
                .strip_prefix("model")?
                .trim()
                .strip_prefix('=')?;
            Some(value.trim().to_ascii_lowercase())
        })
    });
    let chips = model.and_then(|m| MODELS.iter().find(|(id, _)| *id == m).map(|(_, c)| *c));
    let slots = ports
        .iter()
        .enumerate()
        .map(|(index, (port, title))| Slot {
            port: system.dev.join(port).to_string_lossy().into_owned(),
            title,
            chip: chips.and_then(|c| c.get(index).copied()),
            add_on: title.contains("add-on"),
        })
        .collect();
    Some(Board { name, slots })
}

/// Whether an add-on radio is fitted: the `addon_check` line reads 0 (active low, as the
/// board's `4g_check` presence line), through libgpiod's `gpioget` without changing the line.
/// None when it cannot be read.
pub async fn add_on_fitted() -> Option<bool> {
    let output = tokio::process::Command::new("gpioget")
        .args(["--as-is", "--numeric", "addon_check"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(std::time::Duration::from_secs(2), output)
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    match String::from_utf8_lossy(&output.stdout).trim() {
        "0" => Some(true),
        "1" => Some(false),
        _ => None,
    }
}

/// What a built-in serial port (`ttyS`, `ttyAMA`) is used for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// The system console: never offered as a radio or opened.
    Console,
    /// A Bluetooth chip attached to the port (a `hci` device beneath it): never offered as a
    /// radio or opened.
    Bluetooth,
    /// A port with hardware behind it.
    Port,
    /// A port the 8250 driver lists without hardware behind it (sysfs `type` 0), or none.
    Absent,
}

/// What the serial port at `path` (`/dev/ttyS1`) is used for, from the kernel's command line and
/// sysfs.
pub fn role(system: &System, path: &str) -> Role {
    let Some(name) = Path::new(path).file_name().and_then(|n| n.to_str()) else {
        return Role::Absent;
    };
    let tty = system.sys.join("class/tty").join(name);
    if !tty.exists() || read_small(&tty.join("type")).is_some_and(|t| t.trim() == "0") {
        Role::Absent
    } else if consoles(system).iter().any(|c| c == name)
        || read_small(&tty.join("console")).is_some_and(|c| c.trim() == "Y")
    {
        Role::Console
    } else if bluetooth(&tty) {
        Role::Bluetooth
    } else {
        Role::Port
    }
}

/// The consoles the kernel was started with (`console=ttyS0,115200n8`).
fn consoles(system: &System) -> Vec<String> {
    read_small(&system.proc_dir.join("cmdline"))
        .map(|line| {
            line.split_ascii_whitespace()
                .filter_map(|a| a.strip_prefix("console="))
                .map(|c| c.split(',').next().unwrap_or(c).to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// Whether a Bluetooth controller is attached to this tty (`hciattach` puts a `hci` device
/// beneath it).
fn bluetooth(tty: &Path) -> bool {
    std::fs::read_dir(tty).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|e| e.file_name().to_str().is_some_and(|n| n.starts_with("hci")))
    })
}

/// Who holds a port, as far as zeesm can see.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Holder {
    /// A program, by its process name.
    Program(String),
    /// This process.
    Itself,
    /// Nobody can tell here; the reason, in plain words.
    Unknown(&'static str),
}

/// For each port, who holds it, or None when nobody does as far as can be seen. One pass over
/// the system's locks and programs serves all the ports.
pub fn holders(system: &System, ports: &[String]) -> Vec<Option<Holder>> {
    if cfg!(windows) {
        // Windows opens a serial port for one program only: a port in use refuses the open.
        return vec![None; ports.len()];
    }
    if !cfg!(target_os = "linux") {
        let reason = "this system does not list who uses a port";
        return vec![Some(Holder::Unknown(reason)); ports.len()];
    }
    let targets: Vec<Option<Target>> = ports.iter().map(|p| Target::of(p)).collect();
    let mut found: Vec<Option<Holder>> = vec![None; ports.len()];
    // Locks, of every account.
    let locks = read_small(&system.proc_dir.join("locks"));
    for (pid, device, inode) in locks.iter().flat_map(|l| l.lines()).filter_map(lock) {
        for (index, target) in targets.iter().enumerate() {
            if target
                .as_ref()
                .is_some_and(|t| t.device == device && t.inode == inode)
            {
                found[index].get_or_insert_with(|| holder(system, pid));
            }
        }
    }
    // UUCP lock files of programs still running.
    for (index, target) in targets.iter().enumerate() {
        let Some(target) = target else { continue };
        for dir in &system.lock_dirs {
            let pid = read_small(&dir.join(format!("LCK..{}", target.name)))
                .and_then(|text| text.trim().parse::<u32>().ok());
            if let Some(pid) = pid.filter(|p| system.proc_dir.join(p.to_string()).exists()) {
                found[index].get_or_insert_with(|| holder(system, pid));
            }
        }
    }
    // Open files of the programs this account may see, and the command lines of the others.
    let processes = std::fs::read_dir(&system.proc_dir);
    let listed = processes.is_ok();
    for process in processes.into_iter().flatten().flatten() {
        let Some(pid) = process
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let open = std::fs::read_dir(process.path().join("fd")).map(|fds| {
            fds.flatten()
                .filter_map(|fd| std::fs::read_link(fd.path()).ok())
                .collect::<Vec<_>>()
        });
        let mut line: Option<String> = None;
        for (index, target) in targets.iter().enumerate() {
            let Some(target) = target else { continue };
            let command = || {
                line.get_or_insert_with(|| {
                    read_small(&process.path().join("cmdline")).unwrap_or_default()
                })
                .clone()
            };
            if target.held_by(&open, command) {
                found[index].get_or_insert_with(|| holder(system, pid));
            }
        }
    }
    // Without the locks or the programs, a port nobody was seen holding may still be held.
    let unseen = if locks.is_none() {
        Some("zeesm cannot read the system's locks")
    } else if !listed {
        Some("zeesm cannot read the list of programs")
    } else {
        None
    };
    if let Some(reason) = unseen {
        for holder in found.iter_mut().filter(|h| h.is_none()) {
            *holder = Some(Holder::Unknown(reason));
        }
    }
    found
}

/// A port as programs and locks name it.
struct Target {
    /// The device file, with links (`/dev/serial/by-id/…`) resolved.
    path: PathBuf,
    /// `ttyUSB0`.
    name: String,
    /// The file system's device and the file's inode, as `/proc/locks` lists them.
    device: (u32, u32),
    inode: u64,
}

impl Target {
    #[cfg(unix)]
    fn of(port: &str) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        let path = std::fs::canonicalize(port).ok()?;
        let metadata = std::fs::metadata(&path).ok()?;
        Some(Target {
            name: path.file_name()?.to_str()?.to_owned(),
            device: device_numbers(metadata.dev()),
            inode: metadata.ino(),
            path,
        })
    }
    #[cfg(not(unix))]
    fn of(_: &str) -> Option<Self> {
        None
    }
    /// Whether a program holds this port: one of its open files is the port, or, for a program
    /// whose open files this account may not read, its command line names it.
    fn held_by(
        &self,
        open: &std::io::Result<Vec<PathBuf>>,
        command: impl FnOnce() -> String,
    ) -> bool {
        match open {
            Ok(files) => files.contains(&self.path),
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                self.named_in(&command())
            }
            // A program that ended meanwhile.
            Err(_) => false,
        }
    }
    /// Whether a command line (arguments separated by NUL) names this port, as
    /// `hciattach /dev/ttyS4` and `getty ttyS0` do. A terminal's bare number (`/dev/pts/1`) names
    /// none: `chronyd -F 1` means something else by it.
    fn named_in(&self, line: &str) -> bool {
        let path = self.path.to_string_lossy();
        let number = self.name.bytes().all(|b| b.is_ascii_digit());
        line.split('\0')
            .any(|argument| argument == path || (!number && argument == self.name))
    }
}

/// Linux's major and minor numbers of a device number (glibc's `gnu_dev_major`, `gnu_dev_minor`).
#[cfg(any(unix, test))]
fn device_numbers(dev: u64) -> (u32, u32) {
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    (major as u32, minor as u32)
}

/// One line of `/proc/locks`: the holder's process, the file system's device numbers and the
/// inode (`1: FLOCK  ADVISORY  WRITE 3295 b3:07:59331 0 EOF`). Waiting requests (`->`) and locks
/// without a process (open file description locks list -1) give none.
fn lock(line: &str) -> Option<(u32, (u32, u32), u64)> {
    if line.contains("->") {
        return None;
    }
    let fields: Vec<&str> = line.split_ascii_whitespace().collect();
    let at = fields.iter().position(|f| f.matches(':').count() == 2)?;
    let pid = fields.get(at.checked_sub(1)?)?.parse::<u32>().ok()?;
    let mut parts = fields[at].split(':');
    let major = u32::from_str_radix(parts.next()?, 16).ok()?;
    let minor = u32::from_str_radix(parts.next()?, 16).ok()?;
    let inode = parts.next()?.parse::<u64>().ok()?;
    Some((pid, (major, minor), inode))
}

fn holder(system: &System, pid: u32) -> Holder {
    if pid == system.pid {
        return Holder::Itself;
    }
    let process = system.proc_dir.join(pid.to_string());
    let command = read_small(&process.join("cmdline")).unwrap_or_default();
    let name = known_program(&command).map(str::to_owned).or_else(|| {
        let name = printable(&read_small(&process.join("comm"))?);
        // Node.js calls its main thread so, whatever it runs.
        if name == "MainThread" {
            let program = command.split('\0').next().unwrap_or_default();
            return Some(printable(program.rsplit('/').next().unwrap_or_default()));
        }
        Some(name)
    });
    Holder::Program(
        name.filter(|n| !n.is_empty())
            .unwrap_or_else(|| format!("process {pid}")),
    )
}

/// A process's name as it can be shown.
fn printable(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_control())
        .take(NAME)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// The name people know a program by that runs in an interpreter, whose process is called after
/// that: read from the program or the script at the start of its command line.
fn known_program(command: &str) -> Option<&'static str> {
    command.split('\0').take(2).find_map(|argument| {
        argument.split('/').find_map(|part| match part {
            "zigbee2mqtt" => Some("Zigbee2MQTT"),
            "zwave-js-ui" | "zwavejsui" => Some("Z-Wave JS UI"),
            _ => None,
        })
    })
}

/// A small text file whole, or None when it cannot be read.
fn read_small(path: &Path) -> Option<String> {
    let mut text = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(SMALL)
        .read_to_end(&mut text)
        .ok()?;
    Some(String::from_utf8_lossy(&text).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A system in a test folder: device tree, boot record, ttys in sysfs, programs in proc.
    fn system(root: &Path) -> System {
        for dir in ["dev", "sys/class/tty", "proc/device-tree", "run", "lock"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        System {
            dev: root.join("dev"),
            sys: root.join("sys"),
            proc_dir: root.join("proc"),
            run: root.join("run"),
            lock_dirs: vec![root.join("lock")],
            pid: 1,
        }
    }
    fn tty(system: &System, name: &str, kind: &str, console: &str) {
        let dir = system.sys.join("class/tty").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("type"), kind).unwrap();
        std::fs::write(dir.join("console"), console).unwrap();
        std::fs::write(system.dev.join(name), b"").unwrap();
    }

    #[test]
    fn an_smhub_names_its_radios_and_the_chips_of_its_model() {
        let root = tempfile::tempdir().unwrap();
        let system = system(root.path());
        assert_eq!(board(&system), None, "no device tree, no board");
        std::fs::write(
            system.proc_dir.join("device-tree/compatible"),
            b"smlight,smhub\0smlight,sg2000\0sophgo,sg2000\0",
        )
        .unwrap();
        let without_record = board(&system).unwrap();
        assert_eq!(without_record.name, "SMHUB");
        assert_eq!(
            without_record
                .slots
                .iter()
                .map(|s| (s.title, s.chip, s.add_on))
                .collect::<Vec<_>>(),
            [
                ("SMHUB radio 1", None, false),
                ("SMHUB radio 2", None, false),
                ("SMHUB add-on radio", None, true)
            ]
        );
        std::fs::write(
            system.run.join("eeprom.log"),
            " * EEPROM V1 format detected\nV1 EEPROM Content:\n  version   = 1\n  model     = essential\n  hw        = 1.01\n",
        )
        .unwrap();
        let essential = board(&system).unwrap();
        assert_eq!(
            essential.slots[0].port,
            system.dev.join("ttyS1").to_string_lossy()
        );
        assert_eq!(
            essential.slots.iter().map(|s| s.chip).collect::<Vec<_>>(),
            [Some(CC2652P), Some(MG21), Some(ZG23)]
        );
        // A NanoMR has two radios; an unknown model names no chips.
        std::fs::write(
            system.proc_dir.join("device-tree/compatible"),
            b"smlight,nanomr\0smlight,sg2000\0",
        )
        .unwrap();
        std::fs::write(system.run.join("eeprom.log"), "  model     = nanomr3\n").unwrap();
        let nanomr = board(&system).unwrap();
        assert_eq!(
            nanomr
                .slots
                .iter()
                .map(|s| (s.title, s.chip))
                .collect::<Vec<_>>(),
            [
                ("SMHUB radio 1", Some(CC2674P10)),
                ("SMHUB radio 2", Some(MG24))
            ]
        );
        std::fs::write(system.run.join("eeprom.log"), "  model     = nanomr9\n").unwrap();
        assert!(
            board(&system)
                .unwrap()
                .slots
                .iter()
                .all(|s| s.chip.is_none())
        );
        std::fs::write(
            system.proc_dir.join("device-tree/compatible"),
            b"raspberrypi,4-model-b\0brcm,bcm2711\0",
        )
        .unwrap();
        assert_eq!(board(&system), None);
    }

    #[test]
    fn the_console_and_a_bluetooth_chip_are_told_apart_from_ports() {
        let root = tempfile::tempdir().unwrap();
        let system = system(root.path());
        std::fs::write(
            system.proc_dir.join("cmdline"),
            "console=ttyS0,115200n8 earlycon=dwapb,mmio32,0x04140000 root=PARTUUID=x rootwait",
        )
        .unwrap();
        tty(&system, "ttyS0", "4", "N");
        tty(&system, "ttyS1", "4", "N");
        tty(&system, "ttyS10", "4", "N");
        // A port the 8250 driver lists without hardware.
        tty(&system, "ttyS3", "0", "N");
        tty(&system, "ttyS4", "4", "N");
        std::fs::create_dir_all(system.sys.join("class/tty/ttyS4/hci0")).unwrap();
        tty(&system, "ttyAMA0", "4", "Y");
        let roles: Vec<(&str, Role)> = [
            "ttyS0", "ttyS1", "ttyS3", "ttyS4", "ttyS10", "ttyAMA0", "ttyS7",
        ]
        .into_iter()
        .map(|name| {
            (
                name,
                role(&system, &system.dev.join(name).to_string_lossy()),
            )
        })
        .collect();
        assert_eq!(
            roles,
            [
                ("ttyS0", Role::Console),
                ("ttyS1", Role::Port),
                ("ttyS3", Role::Absent),
                ("ttyS4", Role::Bluetooth),
                ("ttyS10", Role::Port),
                ("ttyAMA0", Role::Console),
                ("ttyS7", Role::Absent),
            ]
        );
    }

    #[test]
    fn lock_lines_name_their_process_device_and_inode() {
        assert_eq!(
            lock("3: FLOCK  ADVISORY  WRITE 3295 b3:07:59331 0 EOF"),
            Some((3295, (0xb3, 7), 59331))
        );
        assert_eq!(
            lock("1: POSIX  ADVISORY  READ 3037 00:05:12 128 128"),
            Some((3037, (0, 5), 12))
        );
        assert_eq!(
            lock("2: -> FLOCK  ADVISORY  WRITE 3300 00:05:12 0 EOF"),
            None
        );
        assert_eq!(lock("4: OFDLCK ADVISORY  READ -1 00:05:12 0 EOF"), None);
        assert_eq!(lock("garbage"), None);
        // Linux's device number encoding, as stat reports it (glibc's makedev).
        let makedev = |major: u64, minor: u64| {
            ((major & 0xfff) << 8)
                | ((major & !0xfff) << 32)
                | (minor & 0xff)
                | ((minor & !0xff) << 12)
        };
        assert_eq!(device_numbers(0xb307), (179, 7));
        assert_eq!(device_numbers(makedev(300, 70_000)), (300, 70_000));
        assert_eq!(device_numbers(makedev(4, 65)), (4, 65));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_program_in_an_interpreter_goes_by_its_own_name() {
        let root = tempfile::tempdir().unwrap();
        let system = system(root.path());
        let name = |pid: u32, comm: &str, command: &str| {
            let dir = system.proc_dir.join(pid.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("comm"), format!("{comm}\n")).unwrap();
            std::fs::write(dir.join("cmdline"), command).unwrap();
            holder(&system, pid)
        };
        let program = |name: &str| Holder::Program(name.into());
        for command in [
            "/opt/bin/node\0/opt/bin/zigbee2mqtt\0",
            "node\0/opt/zigbee2mqtt/index.js\0",
        ] {
            assert_eq!(name(20, "MainThread", command), program("Zigbee2MQTT"));
        }
        assert_eq!(
            name(
                21,
                "MainThread",
                "node\0/opt/zwave-js-ui/server/bin/www.js\0"
            ),
            program("Z-Wave JS UI")
        );
        // Another Node.js program is at least called what people start.
        assert_eq!(
            name(22, "MainThread", "/usr/bin/node\0index.js\0"),
            program("node")
        );
        assert_eq!(name(23, "MainThread", ""), program("process 23"));
        // A file named after one on another program's command line says nothing of that program.
        assert_eq!(
            name(24, "picocom", "picocom\0-q\0/tmp/zigbee2mqtt\0"),
            program("picocom")
        );
    }

    #[test]
    fn a_port_held_by_a_lock_an_open_file_a_command_line_or_a_lock_file_is_in_use() {
        use std::os::unix::fs::MetadataExt;
        let root = tempfile::tempdir().unwrap();
        let system = system(root.path());
        let port = |name: &str| {
            let path = system.dev.join(name);
            std::fs::write(&path, b"").unwrap();
            path.to_string_lossy().into_owned()
        };
        let (locked, open, named, uucp, free, own) = (
            port("ttyUSB0"),
            port("ttyUSB1"),
            port("ttyS4"),
            port("ttyACM0"),
            port("ttyS2"),
            port("ttyS1"),
        );
        let process = |pid: u32, comm: &str| {
            let dir = system.proc_dir.join(pid.to_string());
            std::fs::create_dir_all(dir.join("fd")).unwrap();
            std::fs::write(dir.join("comm"), format!("{comm}\n")).unwrap();
            dir
        };
        // Zigbee2MQTT's serial library locks its port.
        let bridge = process(3295, "MainThread");
        std::fs::write(
            bridge.join("cmdline"),
            "/opt/bin/node\0/opt/bin/zigbee2mqtt\0",
        )
        .unwrap();
        let metadata = std::fs::metadata(&locked).unwrap();
        let (major, minor) = device_numbers(metadata.dev());
        std::fs::write(
            system.proc_dir.join("locks"),
            format!(
                "1: POSIX  ADVISORY  READ 3037 {major:02x}:{minor:02x}:1 128 128\n2: FLOCK  ADVISORY  WRITE 3295 {major:02x}:{minor:02x}:{} 0 EOF\n",
                metadata.ino()
            ),
        )
        .unwrap();
        // A program of this account with the port open, unlocked.
        let reader = process(812, "picocom");
        std::os::unix::fs::symlink(&open, reader.join("fd/3")).unwrap();
        std::os::unix::fs::symlink("/dev/null", reader.join("fd/0")).unwrap();
        // A network of this zeesm.
        let module = process(1, "zeesm");
        std::os::unix::fs::symlink(&own, module.join("fd/9")).unwrap();
        // A UUCP lock file of a running program, and a stale one.
        process(77, "minicom");
        std::fs::write(system.lock_dirs[0].join("LCK..ttyACM0"), "        77\n").unwrap();
        std::fs::write(system.lock_dirs[0].join("LCK..ttyS2"), "99999\n").unwrap();
        let ports = [
            locked.clone(),
            open.clone(),
            named.clone(),
            uucp,
            free.clone(),
            own,
        ];
        let found = holders(&system, &ports);
        assert_eq!(found[0], Some(Holder::Program("Zigbee2MQTT".into())));
        assert_eq!(found[1], Some(Holder::Program("picocom".into())));
        // No program of this account names ttyS4, and the command lines of others' programs
        // are read only when their open files cannot be.
        assert_eq!(found[2], None);
        assert_eq!(found[3], Some(Holder::Program("minicom".into())));
        assert_eq!(found[4], None, "a stale lock file holds nothing");
        assert_eq!(found[5], Some(Holder::Itself));
        // Another account's program, whose open files this account may not read, holds a port
        // its command line names.
        let target = Target::of(&named).unwrap();
        let hidden = || Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        // Arguments are separated by NUL.
        let line = |arguments: &[&str]| arguments.join("\0");
        let hciattach = line(&["hciattach", &named, "any", "1500000", "flow"]);
        assert!(target.held_by(&hidden(), || hciattach.clone()));
        let getty = line(&["/sbin/getty", "--noclear", "ttyS4", "115200"]);
        assert!(target.held_by(&hidden(), || getty));
        assert!(!target.held_by(&hidden(), || line(&["/sbin/getty", "ttyS40"])));
        // A terminal's number is no name: the clock service does not hold /dev/pts/1.
        let terminal = Target {
            path: PathBuf::from("/dev/pts/1"),
            name: "1".into(),
            device: (0, 24),
            inode: 4,
        };
        assert!(!terminal.held_by(&hidden(), || line(&["/usr/sbin/chronyd", "-F", "1"])));
        assert!(terminal.held_by(&hidden(), || line(&["picocom", "/dev/pts/1"])));
        assert!(!target.held_by(&hidden(), || line(&["/usr/sbin/sshd", "-D"])));
        // A program whose open files are read is judged by them, whatever it was started with.
        assert!(!target.held_by(&Ok(vec![PathBuf::from("/dev/null")]), || hciattach.clone()));
        let ended = Err(std::io::Error::from(std::io::ErrorKind::NotFound));
        assert!(!target.held_by(&ended, || hciattach.clone()));
        // Without the system's locks nobody can tell.
        std::fs::remove_file(system.proc_dir.join("locks")).unwrap();
        assert_eq!(
            holders(&system, &[free])[0],
            Some(Holder::Unknown("zeesm cannot read the system's locks"))
        );
    }
}
