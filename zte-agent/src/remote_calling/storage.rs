use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

pub const DEFAULT_PRIVATE_LIMIT: usize = 262_144;

pub fn private_read(path: &Path) -> Result<Vec<u8>, String> {
    private_read_limit(path, DEFAULT_PRIVATE_LIMIT)
}

pub fn private_read_limit(path: &Path, max_bytes: usize) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("private_file_metadata: {e}"))?;
    if !meta.is_file() || meta.mode() & 0o077 != 0 || meta.uid() != unsafe { libc::geteuid() } {
        return Err("private_file_permissions".into());
    }
    if meta.len() > max_bytes as u64 {
        return Err("private_file_too_large".into());
    }
    let mut data = Vec::new();
    File::open(path)
        .map_err(|_| "private_file_open")?
        .take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut data)
        .map_err(|_| "private_file_read")?;
    if data.len() > max_bytes {
        return Err("private_file_too_large".into());
    }
    Ok(data)
}

pub fn private_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    private_write_limit(path, bytes, DEFAULT_PRIVATE_LIMIT)
}

pub fn private_write_limit(path: &Path, bytes: &[u8], max_bytes: usize) -> Result<(), String> {
    if bytes.len() > max_bytes {
        return Err("private_file_too_large".into());
    }
    let parent = path.parent().ok_or("private_file_parent")?;
    match fs::create_dir(parent) {
        Ok(()) => fs::set_permissions(parent, fs::Permissions::from_mode(0o700))
            .map_err(|_| "private_directory_permissions")?,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err("private_directory_create".into()),
    }
    let meta = fs::symlink_metadata(parent).map_err(|_| "private_directory_metadata")?;
    if !meta.is_dir() || meta.mode() & 0o077 != 0 || meta.uid() != unsafe { libc::geteuid() } {
        return Err("private_directory_permissions".into());
    }
    match fs::symlink_metadata(path) {
        Ok(existing) => {
            if !existing.is_file()
                || existing.mode() & 0o077 != 0
                || existing.uid() != unsafe { libc::geteuid() }
            {
                return Err("private_file_permissions".into());
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err("private_file_metadata".into()),
    }
    let temporary = parent.join(format!(".{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|_| "private_file_create")?;
        output.write_all(bytes).map_err(|_| "private_file_write")?;
        output.sync_all().map_err(|_| "private_file_sync")?;
        fs::rename(&temporary, path).map_err(|_| "private_file_rename")?;
        File::open(parent)
            .and_then(|f| f.sync_all())
            .map_err(|_| "private_directory_sync")?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_read_and_write_limit_handle_files_above_default_limit() {
        let dir = std::env::temp_dir().join(format!("openu60-storage-{}", uuid::Uuid::new_v4()));
        let path = dir.join("large.bin");
        let payload = vec![0x5Au8; DEFAULT_PRIVATE_LIMIT + 4096];
        assert!(private_write(&path, &payload).is_err());
        private_write_limit(&path, &payload, 1024 * 1024).unwrap();
        assert!(private_read(&path).is_err());
        let back = private_read_limit(&path, 1024 * 1024).unwrap();
        assert_eq!(back.len(), payload.len());
        // Overwriting an existing >256 KiB file succeeds without hitting the default cap.
        let smaller = b"ok";
        private_write(&path, smaller).unwrap();
        assert_eq!(private_read(&path).unwrap(), smaller);
        fs::remove_dir_all(dir).unwrap();
    }
}
