//! Reads of files that may not be what their name says: a symlink to a device that never ends, a file of gigabytes.

use std::fs::File;
use std::io::{self, Read as _};
use std::path::Path;

/// The largest source file read: the biggest the corpora hold is 5 MB (generated types), and a file a few times that
/// is data or an attack, not source.
pub(crate) const MAX_SOURCE_BYTES: u64 = 32 * 1024 * 1024;

/// The bytes of the regular file at `path` (a symlink is followed to its target), or an error that says why it was not
/// read: it is not a regular file, or it is over `max_bytes`.
///
/// The path is checked before it is opened, so a FIFO is never waited on, and the file again once it is open, so a
/// swap between the two is caught; the read itself stops at the limit, so a file that grows under it is not read past.
pub(crate) fn read_regular_file(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    check(&std::fs::metadata(path)?, max_bytes)?;
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    check(&metadata, max_bytes)?;
    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or(0));
    file.take(max_bytes + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(over(max_bytes));
    }
    Ok(bytes)
}

/// [`read_regular_file`] as text; a file that is not UTF-8 is an error as in [`std::fs::read_to_string`].
pub(crate) fn read_regular_text(path: &Path, max_bytes: u64) -> io::Result<String> {
    String::from_utf8(read_regular_file(path, max_bytes)?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn check(metadata: &std::fs::Metadata, max_bytes: u64) -> io::Result<()> {
    if !metadata.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    if metadata.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("it is {} bytes, over the {max_bytes}-byte limit", metadata.len()),
        ));
    }
    Ok(())
}

fn over(max_bytes: u64) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("it is over the {max_bytes}-byte limit"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_regular_file_up_to_the_limit_and_refuses_one_past_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.ts");
        std::fs::write(&file, "0123456789").unwrap();

        assert_eq!(read_regular_text(&file, 10).unwrap(), "0123456789");
        let error = read_regular_text(&file, 9).unwrap_err();
        assert_eq!(
            (error.kind(), error.to_string().as_str()),
            (io::ErrorKind::InvalidData, "it is 10 bytes, over the 9-byte limit")
        );
    }

    #[test]
    fn a_missing_file_keeps_its_own_error_kind_and_invalid_utf8_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_regular_file(&dir.path().join("none"), 10).unwrap_err().kind(), io::ErrorKind::NotFound);
        let file = dir.path().join("b.ts");
        std::fs::write(&file, [0xff, 0xfe]).unwrap();
        assert_eq!(read_regular_text(&file, 10).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_a_device_and_a_link_to_one_are_not_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("link.ts");
        std::os::unix::fs::symlink("/dev/null", &link).unwrap();

        for path in [dir.path(), Path::new("/dev/null"), &link] {
            let error = read_regular_file(path, 10).unwrap_err();
            assert_eq!(error.to_string(), "not a regular file", "{}", path.display());
        }
    }
}
