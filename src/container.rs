//! Whether a media file is all there, judged by its container.
//!
//! The watcher has to guess when a file has stopped growing, and waiting is the
//! only general answer. A few containers say it themselves: an MP4 or MOV is a
//! chain of boxes that ends where the file ends, and an MXF written to the end
//! closes with an index of its partitions. A file that passes can be taken
//! sooner; `false` only means "cannot tell", and the usual wait applies.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Enough boxes for a fragmented file of some hours; more is not worth a look.
const MAX_BOXES: usize = 20_000;

/// Reads a few kilobytes, wherever the file is long.
pub fn is_complete(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return false;
    };
    match ext.to_ascii_lowercase().as_str() {
        "mp4" | "mov" | "m4v" => boxes_end_with_the_file(&mut file, len).unwrap_or(false),
        "mxf" => has_partition_index(&mut file, len).unwrap_or(false),
        _ => false,
    }
}

fn read_at<const N: usize>(file: &mut File, at: u64) -> std::io::Result<[u8; N]> {
    let mut buf = [0u8; N];
    file.seek(SeekFrom::Start(at))?;
    file.read_exact(&mut buf)?;
    Ok(buf)
}

fn is_name(b: &[u8]) -> bool {
    b.iter().all(|c| c.is_ascii_graphic() || *c == b' ')
}

/// A copy may set the final size first and fill the file afterwards, so the
/// boxes alone are not enough: what they announce must have been written too.
fn boxes_end_with_the_file(file: &mut File, len: u64) -> std::io::Result<bool> {
    let (mut at, mut has_moov, mut has_mdat) = (0u64, false, false);
    for _ in 0..MAX_BOXES {
        if at == len {
            let tail: [u8; 4096] = match len.checked_sub(4096) {
                Some(start) => read_at(file, start)?,
                None => return Ok(false),
            };
            return Ok(has_moov && has_mdat && tail.iter().any(|b| *b != 0));
        }
        if len - at < 8 {
            return Ok(false);
        }
        let head: [u8; 8] = read_at(file, at)?;
        let name = &head[4..];
        let size = match u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as u64 {
            1 => u64::from_be_bytes(read_at(file, at + 8)?),
            // 0 is "up to the end of the file", which proves nothing.
            n => n,
        };
        if size < 8 || size > len - at || !is_name(name) {
            return Ok(false);
        }
        if name == b"moov" {
            // Its first box, or zeroes that are still to be written.
            if size < 16 || !is_name(&read_at::<8>(file, at + 8)?[4..]) {
                return Ok(false);
            }
            has_moov = true;
        }
        has_mdat |= name == b"mdat";
        at += size;
    }
    Ok(false)
}

const MXF_PARTITION: [u8; 13] = [
    0x06, 0x0e, 0x2b, 0x34, 0x02, 0x05, 0x01, 0x01, 0x0d, 0x01, 0x02, 0x01, 0x01,
];

/// The random index pack is written last and ends with its own length.
fn has_partition_index(file: &mut File, len: u64) -> std::io::Result<bool> {
    if len < 64 || read_at::<13>(file, 0)? != MXF_PARTITION {
        return Ok(false);
    }
    let pack = u32::from_be_bytes(read_at(file, len - 4)?) as u64;
    if !(17..=1024 * 1024).contains(&pack) || pack >= len {
        return Ok(false);
    }
    let key: [u8; 14] = read_at(file, len - pack)?;
    Ok(key[..13] == MXF_PARTITION && key[13] == 0x11)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut b = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        b.extend_from_slice(name);
        b.extend_from_slice(body);
        b
    }

    fn check(name: &str, bytes: &[u8]) -> bool {
        let path = std::env::temp_dir().join(format!("pt-{}-{name}", uuid::Uuid::new_v4()));
        std::fs::write(&path, bytes).unwrap();
        let r = is_complete(&path);
        let _ = std::fs::remove_file(&path);
        r
    }

    #[test]
    fn an_mp4_is_complete_only_when_all_of_it_was_written() {
        let head = boxed(b"ftyp", b"isom0000");
        let index = boxed(b"moov", &boxed(b"mvhd", &[1; 100]));
        let media = boxed(b"mdat", &[7; 50_000]);
        let index_last = [head.clone(), media.clone(), index.clone()].concat();
        let index_first = [head, index.clone(), media].concat();
        assert!(check("a.mp4", &index_last) && check("a.MOV", &index_first));

        for whole in [&index_last, &index_first] {
            // Cut anywhere: a copy that is still going on, or that broke off.
            for cut in [1, 100, 4_000, 49_000] {
                assert!(!check("cut.mp4", &whole[..whole.len() - cut]), "{cut}");
            }
            // The size set first, the rest still zeroes.
            for written in [20, 30_000, whole.len() - 4_200] {
                let mut half = whole[..written].to_vec();
                half.resize(whole.len(), 0);
                assert!(!check("half.mp4", &half), "{written}");
            }
        }
        assert!(!check("only-index.mp4", &index));
        assert!(!check("empty.mp4", b""));
        assert!(!check("a.avi", &index_last), "other containers cannot be told");
    }

    #[test]
    fn an_mxf_is_complete_when_it_ends_with_its_partition_index() {
        let mut mxf = MXF_PARTITION.to_vec();
        mxf.extend_from_slice(&[2, 4, 0]);
        mxf.resize(20_000, 5);
        let unfinished = mxf.clone();
        let mut pack = MXF_PARTITION.to_vec();
        pack.extend_from_slice(&[0x11, 1, 0, 0x83, 0, 0, 28]);
        pack.extend_from_slice(&[0; 24]);
        let total = pack.len() as u32 + 4;
        pack.extend_from_slice(&total.to_be_bytes());
        mxf.extend_from_slice(&pack);
        assert!(check("a.mxf", &mxf));
        assert!(!check("open.mxf", &unfinished));
        assert!(!check("cut.mxf", &mxf[..mxf.len() - 1]));
        let mut half = mxf[..10_000].to_vec();
        half.resize(mxf.len(), 0);
        assert!(!check("half.mxf", &half));
    }
}
