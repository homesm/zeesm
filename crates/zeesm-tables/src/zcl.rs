//! Standard ZCL cluster definitions imported from zigbee-herdsman.
// Generated tables keep their generator layout; cargo fmt leaves them alone.
#[rustfmt::skip]
#[path = "zcl_spec.rs"]
mod spec;
pub use spec::CLUSTERS;
handles!(spec::TEXT);

pub struct Attribute {
    pub id: u16,
    /// snake_case property name.
    pub name: Str,
    /// ZCL data type identifier (or a herdsman buffer type at 1000 and above).
    pub kind: u16,
    pub flags: u8,
}
pub struct Parameter {
    pub name: Str,
    pub kind: u16,
}
pub struct Command {
    pub id: u8,
    pub name: Str,
    pub parameters: List<Parameter>,
}
pub struct Cluster {
    pub id: u16,
    /// zigbee-herdsman cluster name, as Zigbee2MQTT clients see it.
    pub name: Str,
    /// snake_case component key and capability suffix.
    pub key: Str,
    pub attributes: List<Attribute>,
    pub commands: List<Command>,
    pub responses: List<Command>,
}
pub const WRITE: u8 = 1;
pub const REPORT: u8 = 2;
impl Cluster {
    pub fn attribute(&self, id: u16) -> Option<&'static Attribute> {
        self.attributes.get().iter().find(|a| a.id == id)
    }
    pub fn attribute_named(&self, name: &str) -> Option<&'static Attribute> {
        self.attributes.get().iter().find(|a| a.name == name)
    }
    pub fn command_named(&self, name: &str) -> Option<&'static Command> {
        self.commands.get().iter().find(|c| c.name == name)
    }
}
impl Attribute {
    pub fn writable(&self) -> bool {
        self.flags & WRITE != 0
    }
    pub fn reportable(&self) -> bool {
        self.flags & REPORT != 0
    }
}
