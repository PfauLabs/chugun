use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;

/// Random access to the bytes of a segment. The index reads rows by offset through this,
/// with `pread` for a file, so no segment is mapped or loaded whole.
pub trait Source {
    /// # Errors
    /// Returns an error when the range is not inside the segment.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()>;

    /// # Errors
    /// Returns an error when the length cannot be read.
    fn len(&self) -> io::Result<u64>;

    /// # Errors
    /// Returns an error when the length cannot be read.
    fn is_empty(&self) -> io::Result<bool> {
        Ok(self.len()? == 0)
    }
}

impl Source for [u8] {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let start = usize::try_from(offset).map_err(|_| io::ErrorKind::UnexpectedEof)?;
        let end = start
            .checked_add(buf.len())
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        let src = self.get(start..end).ok_or(io::ErrorKind::UnexpectedEof)?;
        buf.copy_from_slice(src);
        Ok(())
    }

    fn len(&self) -> io::Result<u64> {
        Ok(self.len() as u64)
    }
}

impl Source for Vec<u8> {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.as_slice().read_at(offset, buf)
    }

    fn len(&self) -> io::Result<u64> {
        Ok(self.as_slice().len() as u64)
    }
}

impl Source for File {
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.read_exact_at(buf, offset)
    }

    fn len(&self) -> io::Result<u64> {
        Ok(self.metadata()?.len())
    }
}
