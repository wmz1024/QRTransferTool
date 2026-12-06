//! Self describing container: `"OXC1" | meta_len u32 | meta json | payload`.
//!
//! The container is the object that the fountain code transports. The final integrity
//! check is the blake3 of the *uncompressed* file content, stored in the meta block.

use std::io::{Read, Write};

use serde::{Deserialize, Serialize};

use crate::{ProtoError, MAX_CONTAINER_BYTES};

pub const CONTAINER_MAGIC: [u8; 4] = *b"OXC1";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ContainerMeta {
    /// Original file name as provided by the sender.
    pub name: String,
    /// Size of the original (uncompressed) content.
    pub size: u64,
    /// blake3 hex digest of the original (uncompressed) content.
    pub blake3: String,
    /// `"none"` or `"gzip"`.
    pub compression: String,
}

/// Seal `data` into a container. When `compress` is set and it actually shrinks the
/// payload, gzip is used; otherwise the payload is stored as-is.
pub fn seal(name: &str, data: &[u8], compress: bool) -> Vec<u8> {
    let mut payload = Vec::new();
    let compression = if compress {
        let mut encoder =
            flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let wrote = encoder.write_all(data).is_ok();
        let finished = encoder.finish();
        match (wrote, finished) {
            (true, Ok(bytes)) if bytes.len() < data.len() => {
                payload = bytes;
                "gzip"
            }
            _ => "none",
        }
    } else {
        "none"
    };
    if compression == "none" {
        payload.clear();
        payload.extend_from_slice(data);
    }

    let meta = ContainerMeta {
        name: sanitize_name(name),
        size: data.len() as u64,
        blake3: blake3::hash(data).to_hex().to_string(),
        compression: compression.to_string(),
    };
    let meta_json = serde_json::to_vec(&meta).expect("meta is serializable");

    let mut out = Vec::with_capacity(8 + meta_json.len() + payload.len());
    out.extend_from_slice(&CONTAINER_MAGIC);
    out.extend_from_slice(&(meta_json.len() as u32).to_le_bytes());
    out.extend_from_slice(&meta_json);
    out.extend_from_slice(&payload);
    out
}

/// Open a container, verifying the blake3 digest. Returns the metadata and the
/// original (decompressed) file content.
pub fn open(bytes: &[u8]) -> Result<(ContainerMeta, Vec<u8>), ProtoError> {
    if bytes.len() < 8 || bytes[0..4] != CONTAINER_MAGIC {
        return Err(ProtoError::BadContainer);
    }
    if bytes.len() as u64 > MAX_CONTAINER_BYTES {
        return Err(ProtoError::TooLarge(
            bytes.len() as u64,
            MAX_CONTAINER_BYTES,
        ));
    }
    let meta_len = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    if meta_len == 0 || 8 + meta_len > bytes.len() {
        return Err(ProtoError::BadContainer);
    }
    let meta: ContainerMeta = serde_json::from_slice(&bytes[8..8 + meta_len])
        .map_err(|err| ProtoError::BadMeta(err.to_string()))?;
    let payload = &bytes[8 + meta_len..];

    let data = match meta.compression.as_str() {
        "none" => payload.to_vec(),
        "gzip" => {
            let mut decoder = flate2::read::GzDecoder::new(payload);
            let mut out = Vec::with_capacity(meta.size as usize);
            decoder
                .read_to_end(&mut out)
                .map_err(|err| ProtoError::Gzip(err.to_string()))?;
            out
        }
        other => return Err(ProtoError::BadMeta(format!("unknown compression {other}"))),
    };

    if data.len() as u64 != meta.size {
        return Err(ProtoError::Integrity);
    }
    if blake3::hash(&data).to_hex().to_string() != meta.blake3 {
        return Err(ProtoError::Integrity);
    }
    Ok((meta, data))
}

/// Keep only the final path component and strip characters that are illegal on Windows.
pub fn sanitize_name(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("received.bin")
        .trim();
    let mut out = String::with_capacity(base.len());
    for ch in base.chars() {
        if ch.is_control() || "<>:\"|?*".contains(ch) {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    let out = out.trim_start_matches('.').trim().to_string();
    if out.is_empty() {
        "received.bin".to_string()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_uncompressed() {
        let data = b"hello optical world".repeat(10);
        let sealed = seal("a.bin", &data, false);
        let (meta, out) = open(&sealed).unwrap();
        assert_eq!(meta.name, "a.bin");
        assert_eq!(meta.size, data.len() as u64);
        assert_eq!(meta.compression, "none");
        assert_eq!(out, data);
    }

    #[test]
    fn roundtrip_compressed() {
        let data = b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".repeat(100);
        let sealed = seal("a.bin", &data, true);
        let (meta, out) = open(&sealed).unwrap();
        assert_eq!(meta.compression, "gzip");
        assert_eq!(out, data);
        assert!(sealed.len() < data.len());
    }

    #[test]
    fn detects_corruption() {
        let data = b"payload".to_vec();
        let mut sealed = seal("a.bin", &data, false);
        let last = sealed.len() - 1;
        sealed[last] ^= 1;
        assert!(matches!(open(&sealed), Err(ProtoError::Integrity)));
    }

    #[test]
    fn sanitizes_names() {
        assert_eq!(sanitize_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_name("C:\\tmp\\a?.txt"), "a_.txt");
        assert_eq!(sanitize_name("   "), "received.bin");
    }
}
