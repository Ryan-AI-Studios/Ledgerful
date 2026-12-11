//! Publish a complete release executable without vacating the Windows install path.

use miette::{IntoDiagnostic, Result, WrapErr, miette};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Write};
use std::mem::{offset_of, size_of};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::GENERIC_WRITE;
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_DELETE_ON_CLOSE, FILE_RENAME_INFO,
    FileRenameInfoEx, MOVEFILE_WRITE_THROUGH, MoveFileExW, SetFileInformationByHandle,
};

/// Return the destination with a resolved parent and an exclusive lock handle.
/// Keep the handle through publication or recovery.
pub(super) fn lock_destination(destination: &Path) -> Result<(PathBuf, File)> {
    let name = destination
        .file_name()
        .ok_or_else(|| miette!("Destination path has no file name"))?;
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let parent = fs::canonicalize(parent).into_diagnostic()?;
    let dest = parent.join(name);
    let lock = sibling(&parent, name, ".update.lock");
    let handle = File::options()
        .write(true)
        .access_mode(GENERIC_WRITE | DELETE)
        .create_new(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(&lock)
        .into_diagnostic()
        .wrap_err_with(|| {
            format!(
                "Could not acquire the update lock at {}. Close any running updater before checking for a stale lock",
                lock.display()
            )
        })?;
    Ok((dest, handle))
}

pub(super) fn replace_dest_bytes(
    destination: &Path,
    payload: &[u8],
    force_unlock: bool,
) -> Result<Option<PathBuf>> {
    let (dest, _lock) = lock_destination(destination)?;
    let name = dest
        .file_name()
        .ok_or_else(|| miette!("Destination path has no file name"))?;
    let parent = dest
        .parent()
        .ok_or_else(|| miette!("Destination path has no parent"))?;

    let has_old = match fs::symlink_metadata(&dest) {
        Ok(meta)
            if meta.is_file() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 =>
        {
            true
        }
        Ok(_) => {
            return Err(miette!(
                "Update destination is not a regular file: {}",
                dest.display()
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error).into_diagnostic(),
    };

    let operation = uuid::Uuid::new_v4().simple().to_string();
    let stage = sibling(parent, name, &format!(".{operation}.new"));
    let staged = File::options()
        .write(true)
        .access_mode(GENERIC_WRITE | DELETE)
        .create_new(true)
        .share_mode(0)
        .open(&stage)
        .into_diagnostic()
        .wrap_err_with(|| {
            format!(
                "Could not create the staged executable at {}",
                stage.display()
            )
        })?;
    // Drop the handle before the cleanup guard tries to remove an unpublished file.
    let staged_path = Unpublished(stage);
    let mut staged = staged;
    staged
        .write_all(payload)
        .and_then(|()| staged.sync_all())
        .into_diagnostic()
        .wrap_err_with(|| {
            format!(
                "Could not flush the staged executable at {}",
                staged_path.0.display()
            )
        })?;

    // Stop peers only after this updater owns the release lock and has a
    // complete staged binary. Verify the same directory entry we will replace.
    if force_unlock {
        let unlock_destination = if destination.is_absolute() {
            &dest
        } else {
            destination
        };
        crate::platform::process_policy::force_unlock_processes(unlock_destination)?;
    }

    if !has_old {
        drop(staged);
        publish_no_replace(&staged_path.0, &dest)
            .into_diagnostic()
            .wrap_err_with(|| {
                format!(
                    "Could not publish the staged executable at {}",
                    dest.display()
                )
            })?;
        return Ok(None);
    }

    let backup = release_recovery_path(&dest, name);
    let backup_stage = sibling(parent, name, &format!(".{operation}.backup"));
    fs::hard_link(&dest, &backup_stage)
        .into_diagnostic()
        .wrap_err_with(|| {
            format!(
                "Could not create a recovery copy of {}; this update requires a filesystem that supports hard links",
                dest.display()
            )
        })?;
    let backup_stage = Unpublished(backup_stage);
    let backup_handle = File::options()
        .access_mode(DELETE)
        .open(&backup_stage.0)
        .into_diagnostic()
        .wrap_err_with(|| {
            format!(
                "Could not open the recovery copy at {}",
                backup_stage.0.display()
            )
        })?;
    replace_open_file(&backup_handle, &backup)
        .into_diagnostic()
        .wrap_err_with(|| {
            format!(
                "Could not preserve the recovery copy at {}. If an earlier executable is still running, close it and retry",
                backup.display()
            )
        })?;
    drop(backup_handle);

    // Flush the executable contents before the atomic rename. The rename API does
    // not offer a guarantee that directory metadata survives sudden power loss.
    replace_open_file(&staged, &dest)
        .into_diagnostic()
        .wrap_err_with(|| {
            format!(
                "Could not replace {}. The previous executable is available at {}",
                dest.display(),
                backup.display()
            )
        })?;
    Ok(Some(backup))
}

fn release_recovery_path(dest: &Path, name: &OsStr) -> PathBuf {
    // Ordinary startup removes legacy `<exe>.old.*.exe` files without the
    // release-update lock. Keep this one backup until the next release update
    // replaces it, including when an older binary starts after a failed update.
    let mut backup_name = dest.file_stem().unwrap_or(name).to_os_string();
    backup_name.push(".release-recovery");
    if let Some(ext) = dest.extension() {
        backup_name.push(".");
        backup_name.push(ext);
    }
    dest.with_file_name(backup_name)
}

fn sibling(parent: &Path, name: &OsStr, suffix: &str) -> PathBuf {
    let mut sibling = OsString::from(".");
    sibling.push(name);
    sibling.push(suffix);
    parent.join(sibling)
}

struct Unpublished(PathBuf);

impl Drop for Unpublished {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_file(&self.0)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(path = %self.0.display(), %error, "Could not clean up updater staging file");
        }
    }
}

fn publish_no_replace(source: &Path, destination: &Path) -> io::Result<()> {
    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let destination: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: Both absolute paths are NUL-terminated and live for the call.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let success = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_WRITE_THROUGH,
        )
    };
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn replace_open_file(source: &File, destination: &Path) -> io::Result<()> {
    // FILE_RENAME_INFO flags for FileRenameInfoEx; windows-sys exposes these
    // constants under a WindowsProgramming feature the updater does not need.
    const REPLACE_IF_EXISTS: u32 = 0x1;
    const POSIX_SEMANTICS: u32 = 0x2;
    let name: Vec<u16> = destination.as_os_str().encode_wide().collect();
    let name_bytes = name.len() * size_of::<u16>();
    let name_offset = offset_of!(FILE_RENAME_INFO, FileName);
    let buffer_size =
        (name_offset + name_bytes + size_of::<u16>()).max(size_of::<FILE_RENAME_INFO>());
    // FILE_RENAME_INFO has a variable-length UTF-16 tail. Allocate a zeroed,
    // pointer-aligned buffer including a trailing NUL outside FileNameLength.
    let mut storage = vec![0_usize; buffer_size.div_ceil(size_of::<usize>())];
    let info = storage.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: The aligned allocation holds the fixed fields and the full name.
    // The source has DELETE access and the buffer stays live for the synchronous call.
    // POSIX semantics lets a mapped executable keep its existing image after the rename.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let success = unsafe {
        (*info).Anonymous.Flags = REPLACE_IF_EXISTS | POSIX_SEMANTICS;
        (*info).FileNameLength = name_bytes as u32;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            info.cast::<u8>().add(name_offset).cast(),
            name.len(),
        );
        SetFileInformationByHandle(
            source.as_raw_handle(),
            FileRenameInfoEx,
            info.cast(),
            buffer_size as u32,
        )
    };
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    #[test]
    fn fresh_install_and_successive_updates_keep_complete_files() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("ledgerful.exe");
        let backup = dir.path().join("ledgerful.release-recovery.exe");

        assert!(
            replace_dest_bytes(&dest, b"first executable", false)
                .unwrap()
                .is_none()
        );
        assert_eq!(fs::read(&dest).unwrap(), b"first executable");
        assert!(!backup.exists());
        let recovery = replace_dest_bytes(&dest, b"second executable", false)
            .unwrap()
            .unwrap();
        assert_eq!(
            recovery,
            fs::canonicalize(dir.path())
                .unwrap()
                .join(backup.file_name().unwrap())
        );
        assert_eq!(fs::read(&dest).unwrap(), b"second executable");
        assert_eq!(fs::read(&backup).unwrap(), b"first executable");
        replace_dest_bytes(&dest, b"third executable", false).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"third executable");
        assert_eq!(fs::read(&backup).unwrap(), b"second executable");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn backup_conflict_leaves_destination_and_conflicting_directory_intact() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("ledgerful.exe");
        let backup = dir.path().join("ledgerful.release-recovery.exe");
        fs::write(&dest, b"original executable").unwrap();
        fs::create_dir(&backup).unwrap();

        let error = replace_dest_bytes(&dest, b"new executable", false).unwrap_err();
        assert!(error.to_string().contains("recovery copy"));
        assert!(error.to_string().contains("ledgerful.release-recovery.exe"));
        assert_eq!(fs::read(&dest).unwrap(), b"original executable");
        assert!(backup.is_dir());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn update_lock_preserves_a_destination_owned_by_another_operation() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("ledgerful.exe");
        let lock = dir.path().join(".ledgerful.exe.update.lock");
        fs::write(&dest, b"original executable").unwrap();
        fs::write(&lock, b"other operation").unwrap();

        // Force-unlock would reject this foreign destination if attempted
        // before acquiring the lock.
        let error = replace_dest_bytes(&dest, b"new executable", true).unwrap_err();
        assert!(error.to_string().contains("update lock"));
        assert_eq!(fs::read(&dest).unwrap(), b"original executable");
        assert_eq!(fs::read(&lock).unwrap(), b"other operation");
    }

    #[test]
    fn can_publish_over_a_live_image_and_leave_its_backup() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("ledgerful.exe");
        let backup = dir.path().join("ledgerful.release-recovery.exe");
        let native_cmd = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32")
            .join("cmd.exe");
        fs::copy(native_cmd, &dest).unwrap();
        let original = fs::read(&dest).unwrap();
        let mut child = Command::new(&dest)
            .args(["/D", "/Q"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let result = replace_dest_bytes(&dest, b"new executable", false);
        let still_running = child.try_wait().unwrap().is_none();
        if still_running {
            child.kill().unwrap();
        }
        child.wait().unwrap();

        assert!(result.unwrap().is_some());
        assert!(still_running);
        assert_eq!(fs::read(&dest).unwrap(), b"new executable");
        assert_eq!(fs::read(&backup).unwrap(), original);
        replace_dest_bytes(&dest, b"third executable", false).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"third executable");
        assert_eq!(fs::read(&backup).unwrap(), b"new executable");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}
