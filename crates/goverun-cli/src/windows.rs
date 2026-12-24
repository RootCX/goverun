//! Windows mode bits cannot express which principals can read a session.
//! Create the profile with a protected DACL before putting any data in it.
use anyhow::{Context, Result, ensure};
use std::{
    ffi::c_void,
    fs,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Component, Path, Prefix},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{Authorization::*, *},
    Storage::FileSystem::{CreateDirectoryW, FILE_ALL_ACCESS},
    System::{
        SystemServices::{
            ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE, SECURITY_DESCRIPTOR_REVISION,
        },
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

struct Local(*mut c_void);
impl Drop for Local {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

// TOKEN_USER contains a SID pointing into the same allocation. Keep the
// aligned allocation alive for the entire tree walk.
struct Identity(Vec<usize>);

impl Identity {
    fn current() -> Result<Self> {
        unsafe {
            let mut handle = null_mut();
            ensure!(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) != 0);
            let token = OwnedHandle::from_raw_handle(handle);
            let mut size = 0;
            GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut size);
            ensure!(size as usize >= size_of::<TOKEN_USER>());
            let mut storage = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
            ensure!(
                GetTokenInformation(
                    token.as_raw_handle(),
                    TokenUser,
                    storage.as_mut_ptr().cast(),
                    size,
                    &mut size
                ) != 0
            );
            Ok(Self(storage))
        }
    }

    fn sid(&self) -> PSID {
        unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    fn create(&self, path: &Path) -> Result<()> {
        unsafe {
            let mut access = EXPLICIT_ACCESS_W {
                grfAccessPermissions: FILE_ALL_ACCESS,
                grfAccessMode: SET_ACCESS,
                grfInheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
                ..Default::default()
            };
            BuildTrusteeWithSidW(&mut access.Trustee, self.sid());
            let mut acl = null_mut();
            ensure!(SetEntriesInAclW(1, &access, null(), &mut acl) == 0);
            let _acl = Local(acl.cast());
            let mut sd = SECURITY_DESCRIPTOR::default();
            let descriptor = (&raw mut sd).cast();
            ensure!(InitializeSecurityDescriptor(descriptor, SECURITY_DESCRIPTOR_REVISION) != 0);
            ensure!(SetSecurityDescriptorDacl(descriptor, 1, acl, 0) != 0);
            ensure!(
                SetSecurityDescriptorControl(descriptor, SE_DACL_PROTECTED, SE_DACL_PROTECTED) != 0
            );
            let attributes = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor,
                bInheritHandle: 0,
            };
            if CreateDirectoryW(wide(path).as_ptr(), &attributes) == 0 {
                let err = std::io::Error::last_os_error();
                ensure!(err.kind() == std::io::ErrorKind::AlreadyExists, "{err}");
            }
            Ok(())
        }
    }

    fn check(&self, path: &Path) -> Result<()> {
        unsafe {
            let (mut owner, mut acl, mut sd) = (null_mut(), null_mut(), null_mut());
            ensure!(
                GetNamedSecurityInfoW(
                    wide(path).as_ptr(),
                    SE_FILE_OBJECT,
                    OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                    &mut owner,
                    null_mut(),
                    &mut acl,
                    null_mut(),
                    &mut sd
                ) == 0
            );
            let _descriptor = Local(sd);
            let trusted = |sid: PSID| {
                !sid.is_null()
                    && (EqualSid(self.sid(), sid) != 0
                        || IsWellKnownSid(sid, WinLocalSystemSid) != 0
                        || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0)
            };
            ensure!(
                trusted(owner) && !acl.is_null() && IsValidAcl(acl) != 0 && (*acl).AceCount > 0
            );
            for index in 0..(*acl).AceCount {
                let mut raw = null_mut();
                ensure!(GetAce(acl, index.into(), &mut raw) != 0);
                let header = raw.cast::<ACE_HEADER>();
                if u32::from((*header).AceType) == ACCESS_DENIED_ACE_TYPE {
                    continue;
                }
                ensure!(
                    u32::from((*header).AceType) == ACCESS_ALLOWED_ACE_TYPE
                        && usize::from((*header).AceSize) >= size_of::<ACCESS_ALLOWED_ACE>()
                );
                let sid = (&raw mut (*raw.cast::<ACCESS_ALLOWED_ACE>()).SidStart).cast();
                ensure!(trusted(sid));
            }
        }
        Ok(())
    }
}

pub fn verify_windows(path: &Path, file: bool) -> Result<()> {
    let path = std::path::absolute(path)?;
    ensure!(
        matches!(path.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_))),
        "Use a private local Windows drive for Goverun."
    );
    (|| -> Result<()> {
        let identity=Identity::current()?;
        if !file && !path.try_exists()? {
            if let Some(parent)=path.parent() { fs::create_dir_all(parent)?; }
            identity.create(&path)?;
        }
        ensure!(if file {path.is_file()} else {path.is_dir()});
        let mut pending=vec![path];
        while let Some(item)=pending.pop() {
            let meta=fs::symlink_metadata(&item)?;
            ensure!(crate::platform::private(&meta));
            identity.check(&item)?;
            if meta.is_dir() {
                for child in fs::read_dir(item)? {pending.push(child?.path());}
            }
        }
        Ok(())
    })().context(if file {"Use a private Windows key file."} else {"Cannot verify your Goverun profile. Use a private local NTFS directory without links or shared permissions."})
}
