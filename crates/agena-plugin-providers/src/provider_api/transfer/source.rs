//! Open an already authorized canonical path without following replacement links.
use std::{fs::File, io, path::Path};

#[cfg(unix)]
pub(super) fn open(path: &Path) -> io::Result<File> {
    use std::{
        ffi::CString,
        fs::OpenOptions,
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::{ffi::OsStrExt, fs::OpenOptionsExt},
        },
        path::Component,
    };

    #[cfg(any(target_os = "linux", target_os = "android"))]
    const DIRECTORY_ACCESS: libc::c_int = libc::O_PATH;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    const DIRECTORY_ACCESS: libc::c_int = libc::O_RDONLY;
    const DIRECTORY: libc::c_int = DIRECTORY_ACCESS | libc::O_DIRECTORY | libc::O_NOFOLLOW;

    let mut components = path.components().peekable();
    if components.next() != Some(Component::RootDir) || components.peek().is_none() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut handle = OpenOptions::new()
        .read(true)
        .custom_flags(DIRECTORY)
        .open("/")?;
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        let name = CString::new(name.as_bytes())?;
        let flags = if components.peek().is_some() {
            DIRECTORY
        } else {
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK
        };
        // SAFETY: The parent handle and NUL-terminated name outlive the
        // call. These flags open existing entries and require no mode argument.
        let fd =
            unsafe { libc::openat(handle.as_raw_fd(), name.as_ptr(), flags | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: The successful call returned a new owned descriptor.
        handle = unsafe { File::from_raw_fd(fd) };
    }
    Ok(handle)
}

#[cfg(windows)]
pub(super) fn open(path: &Path) -> io::Result<File> {
    use std::{
        ffi::c_void,
        fs::OpenOptions,
        os::windows::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
            io::{AsRawHandle, FromRawHandle, RawHandle},
        },
        path::{Component, PathBuf},
        ptr,
    };

    const FILE_TRAVERSE: u32 = 0x20;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_GENERIC_READ: u32 = 0x120089;
    const SYNCHRONIZE: u32 = 0x100000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x00200000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x02000000;
    const FILE_SHARE_ALL: u32 = 7;
    const FILE_OPEN: u32 = 1;
    const FILE_DIRECTORY_FILE: u32 = 1;
    const FILE_NON_DIRECTORY_FILE: u32 = 0x40;
    const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
    const OBJ_CASE_INSENSITIVE: u32 = 0x40;
    const OBJ_DONT_REPARSE: u32 = 0x1000;
    const DIRECTORY_ACCESS: u32 = FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE;

    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *const u16,
    }

    #[repr(C)]
    struct ObjectAttributes {
        length: u32,
        root_directory: RawHandle,
        object_name: *const UnicodeString,
        attributes: u32,
        security_descriptor: *const c_void,
        security_quality_of_service: *const c_void,
    }

    #[repr(C)]
    struct IoStatusBlock {
        status_or_pointer: usize,
        information: usize,
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtCreateFile(
            file: *mut RawHandle,
            access: u32,
            attributes: *const ObjectAttributes,
            status: *mut IoStatusBlock,
            allocation_size: *const i64,
            file_attributes: u32,
            share_access: u32,
            disposition: u32,
            options: u32,
            ea_buffer: *const c_void,
            ea_length: u32,
        ) -> i32;
        fn RtlNtStatusToDosError(status: i32) -> u32;
    }

    let reject_link = |file: &File| -> io::Result<()> {
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "upload path contains a reparse point",
            ));
        }
        Ok(())
    };

    let mut components = path.components().peekable();
    let (Some(Component::Prefix(prefix)), Some(Component::RootDir)) =
        (components.next(), components.next())
    else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    if components.peek().is_none() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut root = PathBuf::from(prefix.as_os_str());
    root.push(r"\");
    let mut handle = OpenOptions::new()
        .access_mode(DIRECTORY_ACCESS)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(root)?;
    reject_link(&handle)?;
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        let name: Vec<u16> = name.encode_wide().collect();
        if name.contains(&0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let length = u16::try_from(name.len() * 2).map_err(|_| io::ErrorKind::InvalidInput)?;
        let name = UnicodeString {
            length,
            maximum_length: length,
            buffer: name.as_ptr(),
        };
        let attributes = ObjectAttributes {
            length: size_of::<ObjectAttributes>() as u32,
            root_directory: handle.as_raw_handle(),
            object_name: &name,
            attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
            security_descriptor: ptr::null(),
            security_quality_of_service: ptr::null(),
        };
        let (access, options) = if components.peek().is_some() {
            (DIRECTORY_ACCESS, FILE_DIRECTORY_FILE)
        } else {
            (FILE_GENERIC_READ, FILE_NON_DIRECTORY_FILE)
        };
        let mut opened = ptr::null_mut();
        let mut status = IoStatusBlock {
            status_or_pointer: 0,
            information: 0,
        };
        // SAFETY: The input structs, name buffer and directory handle remain
        // live during this synchronous relative open. Both outputs are initialized.
        let code = unsafe {
            NtCreateFile(
                &mut opened,
                access,
                &attributes,
                &mut status,
                ptr::null(),
                0,
                FILE_SHARE_ALL,
                FILE_OPEN,
                options | FILE_SYNCHRONOUS_IO_NONALERT | FILE_FLAG_OPEN_REPARSE_POINT,
                ptr::null(),
                0,
            )
        };
        if code < 0 {
            // SAFETY: This conversion accepts any NTSTATUS value.
            let error = unsafe { RtlNtStatusToDosError(code) };
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        // SAFETY: NtCreateFile returned a new owned synchronous handle.
        handle = unsafe { File::from_raw_handle(opened) };
        reject_link(&handle)?;
    }
    Ok(handle)
}

#[cfg(not(any(unix, windows)))]
pub(super) fn open(_path: &Path) -> io::Result<File> {
    Err(io::ErrorKind::Unsupported.into())
}
