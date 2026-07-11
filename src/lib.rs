use serde::{Deserialize, Serialize};
use std::io::{Error, Read, Write};

/// Magic string for bdiff files ("BDIFFv1\0")
pub const MAGIC: &[u8; 8] = b"BDIFFv1\0";

/// Standard block size used for alignment (4 KiB)
pub const BLOCK_SIZE: usize = 4096;

/// Represents a range in the target file that's different from the base file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffRange {
    pub logical_offset: u64,
    pub length: u64,
}

/// Header for a `.bdiff` file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BDiffHeader {
    pub magic: [u8; 8],
    pub target_size: u64,
    pub base_size: u64,
    pub ranges: Vec<DiffRange>,
}

impl BDiffHeader {
    pub fn new(target_size: u64, base_size: u64, ranges: Vec<DiffRange>) -> Self {
        Self {
            magic: *MAGIC,
            target_size,
            base_size,
            ranges,
        }
    }

    pub fn write_to(&self, writer: impl Write) -> Result<(), Error> {
        bincode::serialize_into(writer, self).map_err(|e| Error::new(std::io::ErrorKind::Other, e))
    }

    pub fn read_from(reader: impl Read) -> Result<Self, Error> {
        let header: Self =
            bincode::deserialize_from(reader).map_err(|e| Error::new(std::io::ErrorKind::Other, e))?;

        if header.magic != *MAGIC {
            return Err(Error::new(
                std::io::ErrorKind::InvalidData,
                "Invalid bdiff file format",
            ));
        }

        Ok(header)
    }

    pub fn serialized_size(&self) -> Result<usize, Error> {
        bincode::serialized_size(self)
            .map(|size| size as usize)
            .map_err(|e| Error::new(std::io::ErrorKind::Other, e))
    }
}

/// Zero-padding bytes needed to align a serialized header to `BLOCK_SIZE`.
pub fn block_padding_size(serialized_header_len: usize) -> usize {
    (BLOCK_SIZE - (serialized_header_len % BLOCK_SIZE)) % BLOCK_SIZE
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];

    if bytes == 0 {
        return "0 B".to_string();
    }

    let exp = (bytes as f64).ln() / 1024_f64.ln();
    let exp = exp.floor() as usize;
    let exp = exp.min(UNITS.len() - 1);

    let bytes = bytes as f64 / (1024_u64.pow(exp as u32) as f64);

    if exp == 0 {
        format!("{} {}", bytes.round(), UNITS[exp])
    } else {
        format!("{:.1} {}", bytes, UNITS[exp])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn block_padding_size_aligns_to_block_boundary() {
        assert_eq!(block_padding_size(0), 0);
        assert_eq!(block_padding_size(1), BLOCK_SIZE - 1);
        assert_eq!(block_padding_size(BLOCK_SIZE), 0);
        assert_eq!(block_padding_size(BLOCK_SIZE + 1), BLOCK_SIZE - 1);
    }

    #[test]
    fn format_size_units() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(1024), "1.0 KiB");
        assert_eq!(format_size(1536), "1.5 KiB");
    }

    #[test]
    fn header_roundtrip_preserves_fields() {
        let header = BDiffHeader::new(
            8192,
            4096,
            vec![DiffRange {
                logical_offset: 4096,
                length: 4096,
            }],
        );

        let mut buffer = Vec::new();
        header.write_to(&mut buffer).unwrap();

        let restored = BDiffHeader::read_from(Cursor::new(buffer)).unwrap();
        assert_eq!(restored, header);
    }

    #[test]
    fn header_rejects_invalid_magic() {
        let bad = BDiffHeader::new(1, 1, vec![]);
        let mut bad = bad;
        bad.magic = *b"NOTBDIFF";

        let mut buffer = Vec::new();
        bad.write_to(&mut buffer).unwrap();

        let err = BDiffHeader::read_from(Cursor::new(buffer)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn padding_plus_header_is_block_aligned() {
        let header = BDiffHeader::new(1_048_576, 1_048_576, vec![]);
        let header_size = header.serialized_size().unwrap();
        let padding = block_padding_size(header_size);
        assert_eq!((header_size + padding) % BLOCK_SIZE, 0);
    }
}
