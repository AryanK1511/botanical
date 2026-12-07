use std::io::Write;

use filmcraft_format::{Loaded, MAX_PROJECT_BYTES};
use filmcraft_project::Project;
use flate2::{Compression, Decompress, FlushDecompress, Status, write::ZlibEncoder};

use crate::{ObjectId, Result, SnapshotId, error::corrupt};

pub fn encode_snapshot(project: &Project) -> Result<(SnapshotId, Vec<u8>)> {
    let mut project = project.clone();
    project.ensure_graphic_layer_uids();
    project.ensure_entity_uids();
    let bytes = filmcraft_format::encode(&project, false);
    check_size(bytes.len())?;
    // Refuse a snapshot that the project reader could not reopen.
    filmcraft_format::decode(&bytes)?;
    let id = SnapshotId(ObjectId::sha256(&bytes));
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&bytes)?;
    Ok((id, encoder.finish()?))
}

pub fn decode_snapshot(expected: SnapshotId, compressed: &[u8]) -> Result<Loaded> {
    let bytes = decompress(compressed, MAX_PROJECT_BYTES)?;
    if SnapshotId(ObjectId::sha256(&bytes)) != expected {
        return Err(corrupt(format!("snapshot {expected} has the wrong digest")));
    }
    Ok(filmcraft_format::decode(&bytes)?)
}

fn decompress(input: &[u8], limit: u64) -> Result<Vec<u8>> {
    let mut decoder = Decompress::new(true);
    let mut bytes = Vec::new();
    let mut block = [0; 16 * 1024];
    loop {
        let before = (decoder.total_in(), decoder.total_out());
        let status =
            decoder.decompress(&input[before.0 as usize..], &mut block, FlushDecompress::None).map_err(|e| corrupt(format!("invalid zlib snapshot: {e}")))?;
        let after = (decoder.total_in(), decoder.total_out());
        if after.1 > limit {
            return Err(corrupt("decompressed snapshot exceeds the project size limit"));
        }
        bytes.extend_from_slice(&block[..(after.1 - before.1) as usize]);
        if status == Status::StreamEnd && after.0 == input.len() as u64 {
            return Ok(bytes);
        }
        if status == Status::StreamEnd || before == after {
            return Err(corrupt("snapshot has truncated or trailing compressed data"));
        }
    }
}

pub(crate) fn check_size(len: usize) -> Result<()> {
    if len as u64 > MAX_PROJECT_BYTES {
        return Err(corrupt("encoded project exceeds the project size limit"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::decompress;
    use flate2::{Compression, write::ZlibEncoder};
    use std::io::Write;

    #[test]
    fn decoder_refuses_oversized_and_incomplete_streams() {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        let input = vec![0; 40_000];
        encoder.write_all(&input).unwrap();
        let mut compressed = encoder.finish().unwrap();
        assert_eq!(decompress(&compressed, input.len() as u64).unwrap(), input);
        assert!(decompress(&compressed, 20_000).is_err());
        let footer = compressed.pop().unwrap();
        assert!(decompress(&compressed, 50_000).is_err());
        compressed.extend([footer, 0]);
        assert!(decompress(&compressed, 50_000).is_err());
    }
}
