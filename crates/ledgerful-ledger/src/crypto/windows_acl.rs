use std::fs::{self, File};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{from_mut, null, null_mut};
use windows_sys::Win32::Foundation::{
    ERROR_INSUFFICIENT_BUFFER, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    BuildTrusteeWithSidW, EXPLICIT_ACCESS_W, SET_ACCESS, SetEntriesInAclW,
};
use windows_sys::Win32::Security::{
    ACL, GetTokenInformation, InitializeSecurityDescriptor, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES,
    SECURITY_DESCRIPTOR, SetSecurityDescriptorControl, SetSecurityDescriptorDacl, TOKEN_QUERY,
    TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateFileW, FILE_ALL_ACCESS, FILE_ATTRIBUTE_NORMAL, GetVolumeInformationByHandleW,
};
use windows_sys::Win32::System::SystemServices::{
    FILE_PERSISTENT_ACLS, SECURITY_DESCRIPTOR_REVISION,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

struct UserAcl(*mut ACL);

impl Drop for UserAcl {
    fn drop(&mut self) {
        // SAFETY: SetEntriesInAclW returns a buffer owned by the caller and freed with LocalFree.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe { LocalFree(self.0.cast()) };
    }
}

/// Create a non-shared staging file with one non-inheriting allow entry for the process user.
pub(super) fn create_user_only_file(path: &Path) -> io::Result<File> {
    let file_name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Missing key file name"))?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    let absolute = fs::canonicalize(parent.unwrap_or_else(|| Path::new(".")))?.join(file_name);
    let mut name: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    if name.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "NUL in key file path",
        ));
    }
    name.push(0);

    let mut token: HANDLE = null_mut();
    // SAFETY: The output points to a HANDLE and GetCurrentProcess returns a valid pseudo-handle.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: On success OpenProcessToken transfers a real token handle to the caller.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut length = 0;
    // SAFETY: The null buffer requests the required size without writing token information.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe { GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut length) }
        == 0
    {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
            return Err(error);
        }
    }
    if (length as usize) < size_of::<TOKEN_USER>() {
        return Err(io::Error::other(
            "Windows returned an incomplete process user record",
        ));
    }
    // TOKEN_USER contains a pointer, so allocate a pointer-aligned buffer.
    let mut user = vec![0usize; (length as usize).div_ceil(size_of::<usize>())];
    // SAFETY: `user` is aligned and has at least `length` writable bytes. On success the SID
    // belongs to this buffer, which stays live until the access entry has been copied.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let acl = unsafe {
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            user.as_mut_ptr().cast(),
            length,
            &mut length,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let mut entry = EXPLICIT_ACCESS_W {
            grfAccessPermissions: FILE_ALL_ACCESS,
            grfAccessMode: SET_ACCESS,
            ..Default::default()
        };
        BuildTrusteeWithSidW(&mut entry.Trustee, sid);
        let mut acl = null_mut();
        let error = SetEntriesInAclW(1, &entry, null(), &mut acl);
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        if acl.is_null() {
            return Err(io::Error::other("Windows returned no private key ACL"));
        }
        UserAcl(acl)
    };

    let mut descriptor = SECURITY_DESCRIPTOR::default();
    let descriptor_ptr = from_mut(&mut descriptor).cast();
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor_ptr,
        bInheritHandle: 0,
    };
    // SAFETY: All pointers are to initialized storage after their API succeeds, and the ACL,
    // descriptor and terminated path remain alive through the synchronous CREATE_NEW call.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let file = unsafe {
        if InitializeSecurityDescriptor(descriptor_ptr, SECURITY_DESCRIPTOR_REVISION) == 0
            || SetSecurityDescriptorDacl(descriptor_ptr, 1, acl.0, 0) == 0
            || SetSecurityDescriptorControl(descriptor_ptr, SE_DACL_PROTECTED, SE_DACL_PROTECTED)
                == 0
        {
            return Err(io::Error::last_os_error());
        }
        let file = CreateFileW(
            name.as_ptr(),
            GENERIC_WRITE,
            0,
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        );
        if file == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        File::from_raw_handle(file)
    };
    let mut volume_flags = 0;
    // SAFETY: `file` stays open and the only requested output is a writable DWORD.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let volume_read = unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &mut volume_flags,
            null_mut(),
            0,
        )
    };
    if volume_read == 0 || volume_flags & FILE_PERSISTENT_ACLS == 0 {
        let error = if volume_read == 0 {
            io::Error::last_os_error()
        } else {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "The key filesystem does not persist Windows ACLs",
            )
        };
        drop(file);
        // This is our new empty file. Never leave secret bytes on an unverified volume.
        let _ = fs::remove_file(&absolute);
        return Err(error);
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

    #[test]
    fn the_staging_handle_denies_data_sharing_from_creation() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("staged.key");
        let mut file = create_user_only_file(&path).unwrap();
        assert_eq!(
            File::open(&path).unwrap_err().raw_os_error(),
            Some(ERROR_SHARING_VIOLATION as i32)
        );
        file.write_all(b"fixture").unwrap();
        file.sync_all().unwrap();
        drop(file);
        assert_eq!(fs::read(&path).unwrap(), b"fixture");
    }
}
