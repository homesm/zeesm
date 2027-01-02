//! Conservative owned allocation accounting; scalar/inline fields count once.
use super::*;
fn vector<T>(v: &Vec<T>) -> usize {
    v.capacity() * std::mem::size_of::<T>()
}
fn optional(v: &Option<String>) -> usize {
    v.as_ref().map_or(0, String::capacity)
}
impl Profile {
    pub fn owned_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.custom_owned_bytes()
            + self.id.capacity()
            + self.version.capacity()
            + self.vendor.capacity()
            + self.model.capacity()
            + self.description.capacity()
            + vector(&self.setup)
            + self.setup.iter().map(SetupStep::owned_bytes).sum::<usize>()
            + vector(&self.events)
            + self
                .events
                .iter()
                .map(|m| {
                    m.component.capacity()
                        + m.primitive.capacity()
                        + vector(&m.actions)
                        + m.actions.iter().map(String::capacity).sum::<usize>()
                })
                .sum::<usize>()
            + vector(&self.migration)
            + self
                .migration
                .iter()
                .map(|m| {
                    m.from_profile.capacity()
                        + vector(&m.from_versions)
                        + m.from_versions.iter().map(String::capacity).sum::<usize>()
                        + vector(&m.aliases)
                        + m.aliases
                            .iter()
                            .map(|a| a.from.capacity() + a.to.capacity())
                            .sum::<usize>()
                })
                .sum::<usize>()
            + vector(&self.matches)
            + self
                .matches
                .iter()
                .map(|m| {
                    optional(&m.manufacturer)
                        + optional(&m.model)
                        + optional(&m.firmware)
                        + vector(&m.input_clusters)
                        + vector(&m.output_clusters)
                        + vector(&m.endpoints)
                        + vector(&m.attributes)
                        + m.endpoints
                            .iter()
                            .map(|e| vector(&e.input_clusters) + vector(&e.output_clusters))
                            .sum::<usize>()
                        + m.firmware_range.as_ref().map_or(0, |f| {
                            f.parser.capacity() + vector(&f.minimum) + vector(&f.maximum)
                        })
                })
                .sum::<usize>()
            + vector(&self.components)
            + self
                .components
                .iter()
                .map(|c| {
                    c.key.capacity()
                        + vector(&c.capabilities)
                        + c.capabilities.iter().map(String::capacity).sum::<usize>()
                })
                .sum::<usize>()
            + vector(&self.mappings)
            + self
                .mappings
                .iter()
                .map(|m| m.component.capacity() + m.capability.capacity() + m.primitive.capacity())
                .sum::<usize>()
    }
}
impl Catalog {
    pub fn owned_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + vector(&self.profiles)
            + self
                .profiles
                .iter()
                .map(Profile::owned_bytes)
                .sum::<usize>()
            + self.disk.as_ref().map_or(0, |d| d.owned_bytes())
            + vector(&self.fallback)
            + 1024
            + self
                .model_index
                .iter()
                .map(|(k, v)| 128 + k.capacity() + vector(v))
                .sum::<usize>()
    }
}
