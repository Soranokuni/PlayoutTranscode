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

/// A whole file has a handful at the top level.
const MAX_BOXES: usize = 200;

/// Reads some 150 KB, however long the file is.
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

/// A copy may set the final size first and fill the file afterwards, in any
/// order, so the structure alone is not enough. What has not been written reads
/// as zeroes, looked for in samples all over the file. Zeroes that belong there
/// only cost the usual wait.
fn is_filled(file: &mut File, len: u64) -> std::io::Result<bool> {
    const SAMPLE: u64 = 4096;
    const SAMPLES: u64 = 32;
    let Some(last) = len.checked_sub(SAMPLE) else {
        return Ok(false);
    };
    for i in 0..=SAMPLES {
        let sample: [u8; SAMPLE as usize] = read_at(file, last / SAMPLES * i)?;
        if sample.iter().all(|b| *b == 0) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn boxes_end_with_the_file(file: &mut File, len: u64) -> std::io::Result<bool> {
    let (mut at, mut has_moov, mut has_mdat) = (0u64, false, false);
    for _ in 0..MAX_BOXES {
        if at == len {
            if !(has_moov && has_mdat && is_filled(file, len)?) {
                return Ok(false);
            }
            // Nothing of its own marks the last bytes, as the index does in MXF.
            let tail: [u8; 4096] = read_at(file, len - 4096)?;
            return Ok(!tail.chunks(512).any(|c| c.iter().all(|b| *b == 0)));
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
        // A fragmented file ends with a whole box after every fragment, also
        // while the next one is still being recorded.
        if size < 8 || size > len - at || !is_name(name) || name == b"moof" {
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

/// The random index pack is written last, ends with its own length and says
/// where the partitions are. The header is closed after it, by a writer that
/// comes back to fill it in.
///
/// No look for zeroes in between: a file with a constant bitrate is full of them.
fn has_partition_index(file: &mut File, len: u64) -> std::io::Result<bool> {
    if len < 64 {
        return Ok(false);
    }
    let head: [u8; 15] = read_at(file, 0)?;
    let closed = matches!(head[14], 2 | 4);
    if head[..13] != MXF_PARTITION || !closed {
        return Ok(false);
    }
    let size = u32::from_be_bytes(read_at(file, len - 4)?) as u64;
    if !(17 + 12 + 4..=64 * 1024).contains(&size) || size > len {
        return Ok(false);
    }
    let mut pack = vec![0u8; size as usize];
    file.seek(SeekFrom::Start(len - size))?;
    file.read_exact(&mut pack)?;
    if pack[..13] != MXF_PARTITION || pack[13] != 0x11 {
        return Ok(false);
    }
    // The length after the key takes one byte, or as many more as it says.
    let entries = 17 + if pack[16] > 0x80 { (pack[16] & 0x7f) as usize } else { 0 };
    let Some(entries) = pack.get(entries..pack.len() - 4) else {
        return Ok(false);
    };
    // Each is the number of the stream (4 bytes) and the offset (8 bytes).
    for entry in entries.as_chunks::<12>().0 {
        let at = entry[4..].iter().fold(0u64, |n, b| (n << 8) | u64::from(*b));
        if at > len - size || read_at::<13>(file, at)? != MXF_PARTITION {
            return Ok(false);
        }
    }
    Ok(entries.len() >= 12)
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
        let mut long = 1u32.to_be_bytes().to_vec();
        long.extend_from_slice(b"mdat");
        long.extend_from_slice(&(50_016u64).to_be_bytes());
        long.extend_from_slice(&[7; 50_000]);
        let long = [boxed(b"ftyp", b"isom0000"), index.clone(), long].concat();
        assert!(check("64-bit.mp4", &long) && !check("64-bit.mp4", &long[..long.len() - 1]));

        // Recorded in fragments: whole after each, and never known to be the last.
        let fragment = [boxed(b"moof", &[3; 200]), boxed(b"mdat", &[7; 9_000])].concat();
        let recording = [boxed(b"ftyp", b"isom0000"), index.clone(), fragment.repeat(3)].concat();
        assert!(!check("fragments.mp4", &recording));

        for whole in [&index_last, &index_first] {
            // Cut anywhere: a copy that is still going on, or that broke off.
            for cut in [1, 100, 4_000, 49_000] {
                assert!(!check("cut.mp4", &whole[..whole.len() - cut]), "{cut}");
            }
            // The size set first, the rest still zeroes.
            for written in [20, 30_000, whole.len() - 4_200, whole.len() - 3_000, whole.len() - 600] {
                let mut half = whole[..written].to_vec();
                half.resize(whole.len(), 0);
                assert!(!check("half.mp4", &half), "{written}");
            }
            // In several streams, the end before the middle.
            let mut hole = whole.to_vec();
            hole[20_000..28_000].fill(0);
            assert!(!check("hole.mp4", &hole));
        }
        assert!(!check("only-index.mp4", &index));
        assert!(!check("empty.mp4", b""));
        assert!(!check("a.avi", &index_last), "other containers cannot be told");
    }

    #[test]
    fn an_mxf_is_complete_when_all_the_partitions_of_its_index_are_there() {
        let mut mxf = MXF_PARTITION.to_vec();
        mxf.extend_from_slice(&[2, 4, 0]);
        mxf.resize(20_000, 5);
        mxf[10_000..10_013].copy_from_slice(&MXF_PARTITION);
        let unfinished = mxf.clone();
        let mut pack = MXF_PARTITION.to_vec();
        pack.extend_from_slice(&[0x11, 1, 0, 0x83, 0, 0, 28]);
        for (stream, at) in [(0u32, 0u64), (1, 10_000)] {
            pack.extend_from_slice(&stream.to_be_bytes());
            pack.extend_from_slice(&at.to_be_bytes());
        }
        let total = pack.len() as u32 + 4;
        pack.extend_from_slice(&total.to_be_bytes());
        mxf.extend_from_slice(&pack);
        assert!(check("a.mxf", &mxf));
        assert!(!check("open.mxf", &unfinished));
        assert!(!check("cut.mxf", &mxf[..mxf.len() - 1]));

        let mut hole = mxf.clone();
        hole[9_000..12_000].fill(0);
        assert!(!check("hole.mxf", &hole), "a partition is missing");
        mxf[14] = 1;
        assert!(!check("open-header.mxf", &mxf), "the writer will come back to it");
    }
}
