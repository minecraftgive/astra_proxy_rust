//! Safe cross-platform read-only memory-mapped file abstraction.

use anyhow::{bail, Context, Result};
use std::fmt;
use std::ops::Deref;
use std::path::Path;

/// A read-only memory mapping of a regular, non-empty file.
///
/// On Unix, backed by `libc::mmap(..., PROT_READ, MAP_PRIVATE, fd, 0)` with
/// `libc::munmap` in `Drop`.
/// On Windows, backed by `std::fs::read` (`Vec<u8>`) so no extra `windows-sys`
/// features are required.
pub struct ReadOnlyMmap {
    #[cfg(unix)]
    ptr: *const u8,
    #[cfg(unix)]
    len: usize,
    #[cfg(not(unix))]
    data: Vec<u8>,
}

// SAFETY: The mapping is read-only (`PROT_READ`, `MAP_PRIVATE`) and immutable
// for its entire lifetime; the mapped bytes are never mutated through this type.
#[cfg(unix)]
unsafe impl Send for ReadOnlyMmap {}
#[cfg(unix)]
unsafe impl Sync for ReadOnlyMmap {}

impl ReadOnlyMmap {
    /// Open a regular, non-empty file as a read-only mapping.
    pub fn open(path: &Path) -> Result<Self> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;

            let file = std::fs::File::open(path)
                .with_context(|| format!("open mmap file {}", path.display()))?;
            let meta = file
                .metadata()
                .with_context(|| format!("stat mmap file {}", path.display()))?;
            if !meta.is_file() {
                bail!("mmap target is not a regular file: {}", path.display());
            }
            let len_u64 = meta.len();
            if len_u64 == 0 {
                bail!("mmap target is empty: {}", path.display());
            }
            let len = usize::try_from(len_u64)
                .with_context(|| format!("mmap file too large: {}", path.display()))?;

            // SAFETY: `fd` is a valid open descriptor for a regular file of size `len > 0`.
            // `MAP_PRIVATE` + `PROT_READ` creates an immutable private mapping.
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ,
                    libc::MAP_PRIVATE,
                    file.as_raw_fd(),
                    0,
                )
            };
            if ptr == libc::MAP_FAILED {
                let err = std::io::Error::last_os_error();
                return Err(err).with_context(|| format!("mmap {}", path.display()));
            }
            Ok(Self {
                ptr: ptr.cast::<u8>(),
                len,
            })
        }
        #[cfg(not(unix))]
        {
            let meta = std::fs::metadata(path)
                .with_context(|| format!("stat mmap file {}", path.display()))?;
            if !meta.is_file() {
                bail!("mmap target is not a regular file: {}", path.display());
            }
            if meta.len() == 0 {
                bail!("mmap target is empty: {}", path.display());
            }
            let data = std::fs::read(path)
                .with_context(|| format!("read mmap file {}", path.display()))?;
            if data.is_empty() {
                bail!("mmap target is empty: {}", path.display());
            }
            Ok(Self { data })
        }
    }

    /// Return the mapped bytes as a slice.
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        #[cfg(unix)]
        {
            // SAFETY: `ptr` was returned by `libc::mmap` with length `len > 0`
            // and remains valid until `Drop` calls `libc::munmap`.
            unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
        }
        #[cfg(not(unix))]
        {
            self.data.as_slice()
        }
    }

    /// Return the byte length of the mapping.
    #[inline]
    pub fn len(&self) -> usize {
        #[cfg(unix)]
        {
            self.len
        }
        #[cfg(not(unix))]
        {
            self.data.len()
        }
    }

    /// Always `false` because empty files are rejected on open.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Deref for ReadOnlyMmap {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl AsRef<[u8]> for ReadOnlyMmap {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl fmt::Debug for ReadOnlyMmap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadOnlyMmap")
            .field("len", &self.len())
            .finish()
    }
}

#[cfg(unix)]
impl Drop for ReadOnlyMmap {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.len > 0 {
            // SAFETY: `ptr` and `len` came directly from `libc::mmap` in `open`.
            unsafe {
                let _ = libc::munmap(self.ptr as *mut libc::c_void, self.len);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn open_read_deref_and_drop() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.bin");
        let payload = b"ASTRMM01-hello-mmap-world";
        std::fs::write(&path, payload).unwrap();

        let mapped = ReadOnlyMmap::open(&path).unwrap();
        assert_eq!(mapped.len(), payload.len());
        assert!(!mapped.is_empty());
        assert_eq!(&*mapped, payload);
        assert_eq!(mapped.as_ref(), payload);
        let debug = format!("{mapped:?}");
        assert!(debug.contains("ReadOnlyMmap"), "{debug}");
        drop(mapped);

        // File remains intact after unmap.
        assert_eq!(std::fs::read(&path).unwrap(), payload);
    }

    #[test]
    fn rejects_empty_file_and_directory() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty.bin");
        std::fs::File::create(&empty).unwrap();
        let err = ReadOnlyMmap::open(&empty).unwrap_err();
        assert!(format!("{err:#}").contains("empty"), "{err:#}");

        let dir_err = ReadOnlyMmap::open(dir.path()).unwrap_err();
        assert!(
            format!("{dir_err:#}").contains("not a regular file"),
            "{dir_err:#}"
        );
    }

    #[test]
    fn missing_file_returns_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist.bin");
        assert!(ReadOnlyMmap::open(&missing).is_err());
    }

    #[test]
    fn mapping_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<ReadOnlyMmap>();

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("threaded.bin");
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(&vec![0x5a_u8; 8192]).unwrap();
        f.sync_all().unwrap();

        let mapped = std::sync::Arc::new(ReadOnlyMmap::open(&path).unwrap());
        let cloned = mapped.clone();
        let handle = std::thread::spawn(move || {
            assert_eq!(cloned.len(), 8192);
            assert!(cloned.iter().all(|&b| b == 0x5a));
        });
        handle.join().unwrap();
        assert_eq!(mapped[0], 0x5a);
    }
}
