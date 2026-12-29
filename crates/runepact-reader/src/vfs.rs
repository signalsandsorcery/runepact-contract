//! Random-access virtual file system trait [`ReadAt`] and adapters for bounded-RAM `.sasplay` streaming.

use std::fmt;
use std::fs::File;
use std::sync::Arc;

/// Failure while reading a byte range from a [`ReadAt`] source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadAtError {
    /// Requested byte range extended past the end of the source or hit premature EOF.
    UnexpectedEof {
        /// Starting byte offset of the failed read.
        offset: u64,
        /// Number of bytes still needed.
        len: usize,
    },
    /// Underlying operating-system I/O error classification.
    Io(std::io::ErrorKind),
    /// Error message reported by a host VFS or callback adapter.
    Custom(String),
}

impl fmt::Display for ReadAtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadAtError::UnexpectedEof { offset, len } => {
                write!(
                    f,
                    "unexpected end of source reading {len} bytes at offset {offset}"
                )
            }
            ReadAtError::Io(kind) => write!(f, "I/O read error: {kind}"),
            ReadAtError::Custom(msg) => write!(f, "VFS read error: {msg}"),
        }
    }
}

impl std::error::Error for ReadAtError {}

impl From<std::io::Error> for ReadAtError {
    fn from(err: std::io::Error) -> Self {
        ReadAtError::Io(err.kind())
    }
}

/// Random-access virtual file system source for bounded-RAM `.sasplay` archive streaming.
///
/// Implemented for in-memory buffers (`&[u8]`, `Vec<u8>`, `Arc<[u8]>`, `Box<[u8]>`), [`std::fs::File`]
/// (using `pread` / `seek_read` without loading the file into memory), and [`CallbackReadAt`] for C FFI
/// game-engine pak mounts (Unreal `.pak`, Unity `StreamingAssets`, mobile asset bundles).
pub trait ReadAt {
    /// Total length of the source in bytes.
    fn len(&self) -> u64;

    /// Returns `true` when the source has zero bytes.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Reads exactly `buf.len()` bytes starting at `offset` into `buf`.
    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), ReadAtError>;
}

impl ReadAt for &[u8] {
    fn len(&self) -> u64 {
        <[u8]>::len(self) as u64
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), ReadAtError> {
        let buf_len = buf.len();
        let slice = usize::try_from(offset)
            .ok()
            .and_then(|start| Some(start..start.checked_add(buf_len)?))
            .and_then(|range| self.get(range))
            .ok_or(ReadAtError::UnexpectedEof {
                offset,
                len: buf_len,
            })?;
        buf.copy_from_slice(slice);
        Ok(())
    }
}

impl ReadAt for Vec<u8> {
    fn len(&self) -> u64 {
        self.as_slice().len() as u64
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), ReadAtError> {
        ReadAt::read_exact_at(&self.as_slice(), offset, buf)
    }
}

impl ReadAt for Box<[u8]> {
    fn len(&self) -> u64 {
        <[u8]>::len(self) as u64
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), ReadAtError> {
        ReadAt::read_exact_at(&&self[..], offset, buf)
    }
}

impl ReadAt for Arc<[u8]> {
    fn len(&self) -> u64 {
        <[u8]>::len(self) as u64
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), ReadAtError> {
        ReadAt::read_exact_at(&&self[..], offset, buf)
    }
}

impl ReadAt for &File {
    fn len(&self) -> u64 {
        ReadAt::len(*self)
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), ReadAtError> {
        ReadAt::read_exact_at(*self, offset, buf)
    }
}

impl ReadAt for Arc<File> {
    fn len(&self) -> u64 {
        ReadAt::len(&**self)
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), ReadAtError> {
        ReadAt::read_exact_at(&**self, offset, buf)
    }
}

impl ReadAt for &dyn ReadAt {
    fn len(&self) -> u64 {
        (**self).len()
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), ReadAtError> {
        (**self).read_exact_at(offset, buf)
    }
}

impl ReadAt for Box<dyn ReadAt + Send + Sync> {
    fn len(&self) -> u64 {
        (**self).len()
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), ReadAtError> {
        (**self).read_exact_at(offset, buf)
    }
}

impl ReadAt for Arc<dyn ReadAt + Send + Sync> {
    fn len(&self) -> u64 {
        (**self).len()
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), ReadAtError> {
        (**self).read_exact_at(offset, buf)
    }
}

impl ReadAt for File {
    fn len(&self) -> u64 {
        self.metadata().map(|m| m.len()).unwrap_or(0)
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), ReadAtError> {
        if buf.is_empty() {
            return if offset <= ReadAt::len(self) {
                Ok(())
            } else {
                Err(ReadAtError::UnexpectedEof { offset, len: 0 })
            };
        }
        file_read_exact_at(self, offset, buf)
    }
}

#[cfg(unix)]
fn file_read_exact_at(file: &File, mut offset: u64, mut buf: &mut [u8]) -> Result<(), ReadAtError> {
    use std::os::unix::fs::FileExt;
    while !buf.is_empty() {
        match file.read_at(buf, offset) {
            Ok(0) => {
                return Err(ReadAtError::UnexpectedEof {
                    offset,
                    len: <[u8]>::len(buf),
                });
            }
            Ok(n) => {
                offset = offset.saturating_add(n as u64);
                buf = &mut buf[n..];
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(ReadAtError::Io(e.kind())),
        }
    }
    Ok(())
}

#[cfg(windows)]
fn file_read_exact_at(file: &File, mut offset: u64, mut buf: &mut [u8]) -> Result<(), ReadAtError> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match file.seek_read(buf, offset) {
            Ok(0) => {
                return Err(ReadAtError::UnexpectedEof {
                    offset,
                    len: <[u8]>::len(buf),
                });
            }
            Ok(n) => {
                offset = offset.saturating_add(n as u64);
                buf = &mut buf[n..];
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(ReadAtError::Io(e.kind())),
        }
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn file_read_exact_at(file: &File, offset: u64, buf: &mut [u8]) -> Result<(), ReadAtError> {
    file_read_exact_at_fallback(file, offset, buf)
}

/// Thread-safe seek-and-read fallback used on targets without `FileExt::read_at` or `seek_read`.
#[allow(dead_code)]
pub(crate) fn file_read_exact_at_fallback(
    file: &File,
    mut offset: u64,
    mut buf: &mut [u8],
) -> Result<(), ReadAtError> {
    use std::io::{Read, Seek, SeekFrom};
    use std::sync::Mutex;

    static FILE_SEEK_LOCK: Mutex<()> = Mutex::new(());
    let _guard = FILE_SEEK_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut handle = file;
    handle
        .seek(SeekFrom::Start(offset))
        .map_err(|e| ReadAtError::Io(e.kind()))?;
    while !buf.is_empty() {
        match handle.read(buf) {
            Ok(0) => {
                return Err(ReadAtError::UnexpectedEof {
                    offset,
                    len: <[u8]>::len(buf),
                });
            }
            Ok(n) => {
                offset = offset.saturating_add(n as u64);
                buf = &mut buf[n..];
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(ReadAtError::Io(e.kind())),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_seek_read_matches_random_access_on_real_file() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("runepact_vfs_fallback_{}.bin", std::process::id()));
        let payload: Vec<u8> = (0..10_000u32).map(|i| (i * 31 % 251) as u8).collect();
        std::fs::write(&path, &payload).unwrap();
        let file = File::open(&path).unwrap();
        let mut buf = [0u8; 128];
        file_read_exact_at_fallback(&file, 4321, &mut buf).unwrap();
        assert_eq!(&buf[..], &payload[4321..4321 + 128]);
        assert!(matches!(
            file_read_exact_at_fallback(&file, 9950, &mut buf),
            Err(ReadAtError::UnexpectedEof { .. })
        ));
        let _ = std::fs::remove_file(&path);
    }
}

/// Callback-backed [`ReadAt`] adapter for host and C FFI virtual file systems
/// (Unreal `.pak` archives, Unity `StreamingAssets`, console pak mounts, or custom encrypted stores).
#[derive(Clone)]
pub struct CallbackReadAt<F> {
    len: u64,
    callback: F,
}

impl<F> fmt::Debug for CallbackReadAt<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CallbackReadAt")
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

impl<F> CallbackReadAt<F>
where
    F: Fn(u64, &mut [u8]) -> Result<(), ReadAtError>,
{
    /// Creates a [`CallbackReadAt`] of `len` bytes backed by an exact-fill `callback(offset, buf)`.
    ///
    /// Out-of-bounds ranges (`offset + buf.len() > len`) are rejected with
    /// [`ReadAtError::UnexpectedEof`] before invoking `callback`.
    pub fn new(len: u64, callback: F) -> Self {
        Self { len, callback }
    }
}

impl
    CallbackReadAt<Box<dyn Fn(u64, &mut [u8]) -> Result<(), ReadAtError> + Send + Sync + 'static>>
{
    /// Creates a boxed thread-safe [`CallbackReadAt`] from a partial-read callback returning bytes read
    /// (`pread`-style `Fn(offset, buf) -> Result<usize, ReadAtError>`), looping until `buf` is filled.
    pub fn from_partial<P>(len: u64, partial: P) -> Self
    where
        P: Fn(u64, &mut [u8]) -> Result<usize, ReadAtError> + Send + Sync + 'static,
    {
        Self::new(
            len,
            Box::new(move |mut offset: u64, mut buf: &mut [u8]| {
                while !buf.is_empty() {
                    match partial(offset, buf)? {
                        0 => {
                            return Err(ReadAtError::UnexpectedEof {
                                offset,
                                len: <[u8]>::len(buf),
                            });
                        }
                        n if n <= <[u8]>::len(buf) => {
                            offset = offset.saturating_add(n as u64);
                            buf = &mut buf[n..];
                        }
                        _ => {
                            return Err(ReadAtError::Custom(
                                "partial callback returned more bytes than buffer length".into(),
                            ));
                        }
                    }
                }
                Ok(())
            }),
        )
    }
}

impl<F> ReadAt for CallbackReadAt<F>
where
    F: Fn(u64, &mut [u8]) -> Result<(), ReadAtError>,
{
    fn len(&self) -> u64 {
        self.len
    }

    fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), ReadAtError> {
        let buf_len = <[u8]>::len(buf);
        let end = offset
            .checked_add(buf_len as u64)
            .ok_or(ReadAtError::UnexpectedEof {
                offset,
                len: buf_len,
            })?;
        if end > self.len {
            return Err(ReadAtError::UnexpectedEof {
                offset,
                len: buf_len,
            });
        }
        if buf.is_empty() {
            return Ok(());
        }
        (self.callback)(offset, buf)
    }
}
