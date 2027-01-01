//! Allocation-free nesting preflight. The JSON parser still validates syntax and types.
#[derive(Default)]
pub(crate) struct Depth {
    depth: u8,
    string: bool,
    escape: bool,
}
impl Depth {
    pub(crate) fn push(&mut self, byte: u8) -> bool {
        if self.string {
            if self.escape {
                self.escape = false;
            } else if byte == b'\\' {
                self.escape = true;
            } else if byte == b'"' {
                self.string = false;
            }
        } else {
            match byte {
                b'"' => self.string = true,
                b'[' | b'{' => {
                    if self.depth >= 32 {
                        return false;
                    }
                    self.depth += 1;
                }
                b']' | b'}' => self.depth = self.depth.saturating_sub(1),
                _ => {}
            }
        }
        true
    }
}
pub(crate) fn allowed(bytes: &[u8]) -> bool {
    let mut depth = Depth::default();
    bytes.iter().all(|&byte| depth.push(byte))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nesting_limit_is_identical_for_whole_and_fragmented_json_and_ignores_escaped_strings() {
        for count in [1, 31, 32, 33, 128] {
            let input = format!("{}0{}", "[".repeat(count), "]".repeat(count));
            assert_eq!(allowed(input.as_bytes()), count <= 32);
            for size in [1, 2, 7, 32] {
                let mut depth = Depth::default();
                assert_eq!(
                    input
                        .as_bytes()
                        .chunks(size)
                        .all(|chunk| chunk.iter().all(|&byte| depth.push(byte))),
                    count <= 32
                );
            }
        }
        let text = serde_json::to_vec(
            &serde_json::json!({"name":format!("\"\\{}🙂{}","[".repeat(64),"}".repeat(64))}),
        )
        .unwrap();
        assert!(allowed(&text));
        let mut depth = Depth::default();
        assert!(text.iter().all(|&byte| depth.push(byte)));
    }
}
