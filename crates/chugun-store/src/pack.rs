//! Compressed objects. On a file system without clones, each object is a second copy of the outputs
//! that a target directory holds, and a hit copies the bytes anyway.
//!
//! A packed file is a frame of LZ4 between the number of the plain bytes, as 8 bytes with the low one
//! first, and `END`. The decoder takes a frame that ends after a whole block for a complete one, so
//! the end finds a cut. The checksum of the frame finds another damage.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, ErrorKind, Read, Seek, SeekFrom, Take, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use lz4_flex::frame::{BlockSize, FrameDecoder, FrameEncoder, FrameInfo};

const END: [u8; 8] = *b"\0chugun\n";

/// Writes the bytes of `from` to `to`, which must not exist.
pub(crate) fn pack(from: &Path, to: &Path) -> io::Result<()> {
    let mut plain = File::open(from)?;
    let length = plain.metadata()?.len();
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o444)
        .open(to)?;
    out.write_all(&length.to_le_bytes())?;
    let frame = FrameInfo::new()
        .block_size(BlockSize::Max4MB)
        .content_checksum(true);
    let mut packed = FrameEncoder::with_frame_info(frame, out);
    io::copy(&mut plain, &mut packed)?;
    let mut out = packed.finish().map_err(io::Error::other)?;
    out.write_all(&END)?;
    rustix::fs::fsync(&out).map_err(io::Error::from)
}

/// Reads the plain bytes of a packed file.
pub(crate) struct Plain {
    frame: FrameDecoder<BufReader<Take<File>>>,
    left: u64,
}

impl Plain {
    pub(crate) fn open(packed: &Path) -> io::Result<Self> {
        let mut file = File::open(packed)?;
        let (mut length, mut end) = ([0u8; 8], [0u8; END.len()]);
        file.read_exact(&mut length)?;
        let last = file.metadata()?.len().saturating_sub(END.len() as u64);
        file.seek(SeekFrom::Start(last))?;
        file.read_exact(&mut end)?;
        if end != END {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        let start = file.seek(SeekFrom::Start(length.len() as u64))?;
        let frame = file.take(last.saturating_sub(start));
        Ok(Self {
            frame: FrameDecoder::new(BufReader::new(frame)),
            left: u64::from_le_bytes(length),
        })
    }
}

impl Read for Plain {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.frame.read(buf)?;
        self.left = self
            .left
            .checked_sub(n as u64)
            .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "more bytes than expected"))?;
        if n == 0 && !buf.is_empty() && self.left > 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        Ok(n)
    }
}

/// Writes the plain bytes of `packed` to `dest`, which must not exist. After an error, `dest` is not
/// there.
pub(crate) fn unpack(packed: &Path, dest: &Path) -> io::Result<()> {
    let mut plain = Plain::open(packed)?;
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(dest)?;
    let done = io::copy(&mut plain, &mut out).map(|_| ());
    if done.is_err() {
        // Best effort: the error goes to the caller, who writes no output then.
        let _ = fs::remove_file(dest);
    }
    done
}
