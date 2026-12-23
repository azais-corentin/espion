//! The header and the application descriptor at the start of an application image
//! (ESP-IDF, "App Image Format").

/// ESP32-P4 in the header's chip ID.
const CHIP_P4: u16 = 0x12;
/// Bytes of the image that hold the header and the descriptor.
pub const HEAD: usize = 0x20 + 256;

/// What an image says it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Descriptor<'a> {
    /// The crate it was built from.
    pub project: &'a str,
    /// SHA-256 of the ELF file: names the build.
    pub build: [u8; 32],
}

/// Reads the start of an image. `None` unless it is an application for the ESP32-P4 whose hash
/// follows it, which the bootloader checks at every start.
pub fn describe(head: &[u8]) -> Option<Descriptor<'_>> {
    let head = head.first_chunk::<HEAD>()?;
    let descriptor = &head[0x20..];
    let image = head[0] == 0xE9
        && u16::from_le_bytes([head[12], head[13]]) == CHIP_P4
        && head[23] == 1
        && descriptor[..4] == 0xABCD_5432u32.to_le_bytes();
    if !image {
        return None;
    }
    let project = descriptor[48..80].split(|&b| b == 0).next()?;
    Some(Descriptor {
        project: core::str::from_utf8(project).ok()?,
        build: *descriptor[144..].first_chunk()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::image;

    #[test]
    fn describes_an_image() {
        let bytes = image("cam-p4", 7, 9000);
        let d = describe(&bytes).unwrap();
        assert_eq!((d.project, d.build), ("cam-p4", [7; 32]));
    }

    #[test]
    fn refuses_another_chip_a_missing_hash_and_a_cut_head() {
        let good = image("cam-p4", 7, 9000);
        for (at, value) in [(0, 0), (12, 0x05), (23, 0), (0x20, 0)] {
            let mut bad = good.clone();
            bad[at] = value;
            assert_eq!(describe(&bad), None, "byte {at}");
        }
        assert_eq!(describe(&good[..HEAD - 1]), None);
    }
}
