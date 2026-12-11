// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

#![cfg(target_os = "macos")]

use std::ffi::{c_int, c_uint, c_void};
use std::io;
use std::os::fd::{AsFd, AsRawFd};
use std::ptr::{self, NonNull};

const ACL_TYPE_EXTENDED: c_uint = 0x100;
const ACL_FIRST_ENTRY: c_int = 0;
const ACL_NEXT_ENTRY: c_int = -1;
const ACL_EXTENDED_ALLOW: c_uint = 1;
const ACL_EXTENDED_DENY: c_uint = 2;
const ACL_WRITE_DATA: u64 = 1 << 2;
const ACL_DELETE: u64 = 1 << 4;
const ACL_APPEND_DATA: u64 = 1 << 5;
const ACL_DELETE_CHILD: u64 = 1 << 6;
const ACL_WRITE_ATTRIBUTES: u64 = 1 << 8;
const ACL_WRITE_EXTATTRIBUTES: u64 = 1 << 10;
const ACL_WRITE_SECURITY: u64 = 1 << 12;
const ACL_CHANGE_OWNER: u64 = 1 << 13;
const MUTATING_RIGHTS: u64 = ACL_WRITE_DATA
    | ACL_DELETE
    | ACL_APPEND_DATA
    | ACL_DELETE_CHILD
    | ACL_WRITE_ATTRIBUTES
    | ACL_WRITE_EXTATTRIBUTES
    | ACL_WRITE_SECURITY
    | ACL_CHANGE_OWNER;

type Principal = [u8; 16];

unsafe extern "C" {
    fn acl_get_fd_np(fd: c_int, acl_type: c_uint) -> *mut c_void;
    fn acl_free(value: *mut c_void) -> c_int;
    fn acl_valid(acl: *mut c_void) -> c_int;
    fn acl_get_entry(acl: *mut c_void, index: c_int, entry: *mut *mut c_void) -> c_int;
    fn acl_get_tag_type(entry: *mut c_void, tag: *mut c_uint) -> c_int;
    fn acl_get_permset_mask_np(entry: *mut c_void, mask: *mut u64) -> c_int;
    fn acl_get_qualifier(entry: *mut c_void) -> *mut c_void;
    fn mbr_uid_to_uuid(uid: c_uint, uuid: *mut u8) -> c_int;
    fn mbr_gid_to_uuid(gid: c_uint, uuid: *mut u8) -> c_int;
}

struct AclAllocation(NonNull<c_void>);

impl Drop for AclAllocation {
    fn drop(&mut self) {
        let _freed = unsafe { acl_free(self.0.as_ptr()) };
    }
}

fn principal(id: u32, group: bool) -> io::Result<Principal> {
    let mut uuid = [0; 16];
    let error = unsafe {
        if group {
            mbr_gid_to_uuid(id, uuid.as_mut_ptr())
        } else {
            mbr_uid_to_uuid(id, uuid.as_mut_ptr())
        }
    };
    if error == 0 {
        Ok(uuid)
    } else {
        Err(io::Error::from_raw_os_error(error))
    }
}

fn permits_mutation(entry: NonNull<c_void>) -> io::Result<bool> {
    let mut tag = 0;
    if unsafe { acl_get_tag_type(entry.as_ptr(), &mut tag) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if tag == ACL_EXTENDED_DENY {
        return Ok(false);
    }
    if tag != ACL_EXTENDED_ALLOW {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unrecognized extended ACL entry",
        ));
    }
    let mut mask = 0;
    if unsafe { acl_get_permset_mask_np(entry.as_ptr(), &mut mask) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(mask & MUTATING_RIGHTS != 0)
}

pub fn verify_trusted_write_access(file: impl AsFd, user: u32) -> io::Result<()> {
    verify_trusted_write_access_for_groups(file, user, &[])
}

pub fn verify_trusted_write_access_for_groups(
    file: impl AsFd,
    user: u32,
    groups: &[u32],
) -> io::Result<()> {
    let fd = file.as_fd();
    let raw_acl = unsafe { acl_get_fd_np(fd.as_raw_fd(), ACL_TYPE_EXTENDED) };
    let Some(acl) = NonNull::new(raw_acl).map(AclAllocation) else {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::NotFound {
            Ok(())
        } else {
            Err(error)
        };
    };
    if unsafe { acl_valid(acl.0.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let mut index = ACL_FIRST_ENTRY;
    let mut trusted: Option<Vec<Principal>> = None;
    loop {
        let mut entry = ptr::null_mut();
        if unsafe { acl_get_entry(acl.0.as_ptr(), index, &mut entry) } != 0 {
            let error = io::Error::last_os_error();
            return if error.kind() == io::ErrorKind::InvalidInput {
                Ok(())
            } else {
                Err(error)
            };
        }
        index = ACL_NEXT_ENTRY;
        let entry =
            NonNull::new(entry).ok_or_else(|| io::Error::other("missing extended ACL entry"))?;
        if permits_mutation(entry)? {
            let qualifier = NonNull::new(unsafe { acl_get_qualifier(entry.as_ptr()) })
                .map(AclAllocation)
                .ok_or_else(io::Error::last_os_error)?;
            let uuid = unsafe { qualifier.0.cast::<Principal>().as_ptr().read() };
            if trusted.is_none() {
                let mut principals = vec![principal(0, false)?, principal(user, false)?];
                for group in groups {
                    principals.push(principal(*group, true)?);
                }
                trusted = Some(principals);
            }
            if !trusted.iter().flatten().any(|trusted| *trusted == uuid) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "extended ACL grants write access to an untrusted principal",
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use super::{verify_trusted_write_access, verify_trusted_write_access_for_groups};

    const ADMIN: u32 = 80;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jackin-acl-{name}-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    fn grant(path: &Path, rule: &str) {
        let status = Command::new("/bin/chmod")
            .args(["+a", rule])
            .arg(path)
            .status()
            .expect("chmod");
        assert!(status.success(), "chmod +a {rule}");
    }

    fn me() -> u32 {
        rustix::process::geteuid().as_raw()
    }

    #[test]
    fn a_file_without_an_acl_is_trusted() {
        let dir = scratch("none");
        let file = dir.join("f");
        fs::write(&file, "x").expect("write");
        verify_trusted_write_access(File::open(&file).expect("open"), me()).expect("no acl");
        fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_write_grant_to_everyone_is_refused() {
        let dir = scratch("everyone");
        let file = dir.join("f");
        fs::write(&file, "x").expect("write");
        grant(&file, "everyone allow write");
        let error = verify_trusted_write_access(File::open(&file).expect("open"), me())
            .expect_err("refused");
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_deny_entry_and_a_read_grant_are_not_a_write_grant() {
        let dir = scratch("read");
        let file = dir.join("f");
        fs::write(&file, "x").expect("write");
        grant(&file, "everyone deny write");
        grant(&file, "everyone allow read");
        verify_trusted_write_access(File::open(&file).expect("open"), me()).expect("no write");
        fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_write_grant_to_a_listed_group_is_trusted_only_when_the_group_is_listed() {
        let dir = scratch("admin");
        let file = dir.join("f");
        fs::write(&file, "x").expect("write");
        grant(&file, "group:admin allow write");
        let open = || File::open(&file).expect("open");
        assert!(verify_trusted_write_access(open(), me()).is_err());
        verify_trusted_write_access_for_groups(open(), me(), &[ADMIN]).expect("admin listed");
        fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_directory_grant_of_add_file_to_everyone_is_refused() {
        let dir = scratch("dir");
        grant(&dir, "everyone allow add_file");
        let result =
            verify_trusted_write_access_for_groups(File::open(&dir).expect("open"), me(), &[ADMIN]);
        assert!(result.is_err());
        fs::remove_dir_all(dir).expect("cleanup");
    }
}
