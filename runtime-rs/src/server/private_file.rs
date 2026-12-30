//! Publica credenciais por renomeação, só depois de verificar a proteção do arquivo.

use std::{
    fs,
    io::{self, Write},
    path::Path,
};

pub(super) fn publish(path: &Path, bytes: &[u8]) -> io::Result<()> {
    publish_checked(path, bytes, |_| Ok(()))
}

fn publish_checked(
    path: &Path,
    bytes: &[u8],
    verify: impl FnOnce(&fs::File) -> io::Result<()>,
) -> io::Result<()> {
    let partial = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
    let (mut file, restricted) = create(&partial)?;
    let written = restricted
        .and_then(|()| verify(&file))
        .and_then(|()| file.write_all(bytes))
        .and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| fs::rename(&partial, path));
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result
}

fn unrestricted() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "não foi possível restringir o arquivo de credenciais",
    )
}

#[cfg(unix)]
fn create(path: &Path) -> io::Result<(fs::File, io::Result<()>)> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    let restricted = file.metadata().and_then(|m| {
        (m.permissions().mode() & 0o777 == 0o600)
            .then_some(())
            .ok_or_else(unrestricted)
    });
    Ok((file, restricted))
}

#[cfg(windows)]
fn create(path: &Path) -> io::Result<(fs::File, io::Result<()>)> {
    use std::{
        ffi::c_void,
        mem::size_of,
        os::windows::{
            ffi::OsStrExt,
            io::{FromRawHandle, OwnedHandle},
        },
        ptr::null_mut,
    };
    use windows_sys::Win32::{
        Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE, LocalFree},
        Security::{
            ACCESS_ALLOWED_ACE,
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                GetSecurityInfo, SE_FILE_OBJECT,
            },
            EqualSid, GetAce, GetSecurityDescriptorControl, GetTokenInformation,
            SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
        },
        Storage::FileSystem::{CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    struct Local(*mut c_void);
    impl Drop for Local {
        fn drop(&mut self) {
            // SAFETY: these pointers are null or allocated by the Win32 APIs documented to use LocalFree.
            unsafe { LocalFree(self.0) };
        }
    }

    let checked = |ok| {
        if ok != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    };
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    if path[..path.len() - 1].contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // SAFETY: output pointers are initialized and valid for the corresponding Win32 types;
    // buffers and descriptors remain alive for all calls that borrow them. OwnedHandle and
    // File take ownership only of successfully returned handles.
    unsafe {
        let mut raw_token = null_mut();
        checked(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut raw_token,
        ))?;
        let _token = OwnedHandle::from_raw_handle(raw_token);
        let mut size = 0;
        GetTokenInformation(raw_token, TokenUser, null_mut(), 0, &mut size);
        if (size as usize) < size_of::<TOKEN_USER>() {
            return Err(unrestricted());
        }
        let mut user = vec![0_usize; (size as usize).div_ceil(size_of::<usize>())];
        checked(GetTokenInformation(
            raw_token,
            TokenUser,
            user.as_mut_ptr().cast(),
            size,
            &mut size,
        ))?;
        let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let mut sid_text = null_mut();
        checked(ConvertSidToStringSidW(sid, &mut sid_text))?;
        let _sid_text = Local(sid_text.cast());
        let mut sddl: Vec<u16> = "D:P(A;;FA;;;".encode_utf16().collect();
        let mut cursor = sid_text;
        while *cursor != 0 {
            sddl.push(*cursor);
            cursor = cursor.add(1);
        }
        sddl.extend([u16::from(b')'), 0]);
        let mut template = Local(null_mut());
        checked(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut template.0,
            null_mut(),
        ))?;
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: template.0,
            bInheritHandle: 0,
        };
        // READ_CONTROL is required to inspect the DACL through the same handle.
        let raw = CreateFileW(
            path.as_ptr(),
            GENERIC_WRITE | 0x0002_0000,
            0,
            &attrs,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        );
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let file = fs::File::from_raw_handle(raw);
        let mut actual = Local(null_mut());
        let mut dacl = null_mut();
        let restricted = (|| {
            // DACL_SECURITY_INFORMATION
            let status = GetSecurityInfo(
                raw,
                SE_FILE_OBJECT,
                4,
                null_mut(),
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut actual.0,
            );
            if status != 0 {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
            if dacl.is_null() || (*dacl).AceCount != 1 {
                return Err(unrestricted());
            }
            let (mut control, mut revision) = (0, 0);
            checked(GetSecurityDescriptorControl(
                actual.0,
                &mut control,
                &mut revision,
            ))?;
            // SE_DACL_PROTECTED
            if control & 0x1000 == 0 {
                return Err(unrestricted());
            }
            let mut ace = null_mut();
            checked(GetAce(dacl, 0, &mut ace))?;
            let ace = &*ace.cast::<ACCESS_ALLOWED_ACE>();
            // ACCESS_ALLOWED_ACE_TYPE, no inheritance flags, and only the current user.
            if ace.Header.AceType != 0
                || ace.Header.AceFlags != 0
                || usize::from(ace.Header.AceSize) < size_of::<ACCESS_ALLOWED_ACE>()
                || EqualSid(std::ptr::addr_of!(ace.SidStart).cast_mut().cast(), sid) == 0
            {
                return Err(unrestricted());
            }
            Ok(())
        })();
        Ok((file, restricted))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_permission_check_never_writes_or_publishes_a_credential() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("engine-server.json");
        let payload = uuid::Uuid::new_v4().to_string();
        let error = publish_checked(&path, payload.as_bytes(), |file| {
            assert_eq!(file.metadata()?.len(), 0);
            Err(unrestricted())
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(!path.exists());
        assert!(fs::read_dir(dir.path()).unwrap().next().is_none());
    }
}
