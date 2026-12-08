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
}

struct AclAllocation(NonNull<c_void>);

impl Drop for AclAllocation {
    fn drop(&mut self) {
        let _freed = unsafe { acl_free(self.0.as_ptr()) };
    }
}

fn principal(uid: u32) -> io::Result<Principal> {
    let mut uuid = [0; 16];
    let error = unsafe { mbr_uid_to_uuid(uid, uuid.as_mut_ptr()) };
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
    let mut trusted = None;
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
            let (root, owner) = match trusted {
                Some(principals) => principals,
                None => *trusted.insert((principal(0)?, principal(user)?)),
            };
            if uuid != root && uuid != owner {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "extended ACL grants write access to an untrusted principal",
                ));
            }
        }
    }
}
