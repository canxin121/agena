//! Open the already authorized source without following a replacement link.

use std::path::Path;

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub(super) fn open(path: &Path) -> std::io::Result<std::fs::File> {
    use std::ffi::{CString, c_char, c_int};
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Component;

    const O_CLOEXEC: c_int = 0x80000;
    const O_NONBLOCK: c_int = 0x800;
    #[cfg(target_arch = "x86_64")]
    const O_NOFOLLOW: c_int = 0x20000;
    #[cfg(target_arch = "aarch64")]
    const O_NOFOLLOW: c_int = 0x8000;

    unsafe extern "C" {
        fn openat(directory: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
    }

    let mut components = path.components().peekable();
    if components.next() != Some(Component::RootDir) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected an absolute source path",
        ));
    }
    let mut current = std::fs::File::open("/")?;
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a resolved source path",
            ));
        };
        let name = CString::new(name.as_bytes())?;
        // SAFETY: The directory descriptor and NUL-terminated name are live.
        // Read-only flags do not require the optional mode argument.
        let fd = unsafe {
            openat(
                current.as_raw_fd(),
                name.as_ptr(),
                O_CLOEXEC | O_NONBLOCK | O_NOFOLLOW,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openat returned a new owned descriptor.
        current = unsafe { std::fs::File::from_raw_fd(fd) };
        if components.peek().is_some() && !current.metadata()?.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "source parent is not a directory",
            ));
        }
    }
    Ok(current)
}

#[cfg(target_os = "macos")]
pub(super) fn open(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;

    const O_NOFOLLOW_ANY: i32 = 0x20000000;
    const O_NONBLOCK: i32 = 0x4;

    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW_ANY | O_NONBLOCK)
        .open(path)
}

#[cfg(windows)]
pub(super) fn open(path: &Path) -> std::io::Result<std::fs::File> {
    use std::io;
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};

    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x00200000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x02000000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    const FILE_SHARE_READ_WRITE: u32 = 0x3;

    let open_component = |path: &Path| {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ_WRITE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "source path contains a reparse point",
            ));
        }
        Ok(file)
    };

    // Keeping these handles open without FILE_SHARE_DELETE pins the parent
    // names until the next component and eventually the source are opened.
    let mut parents = path
        .ancestors()
        .skip(1)
        .filter(|parent| parent.has_root())
        .collect::<Vec<_>>();
    parents.reverse();
    let _parents = parents
        .into_iter()
        .map(open_component)
        .collect::<io::Result<Vec<_>>>()?;
    open_component(path)
}

#[cfg(any(
    windows,
    target_os = "macos",
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
))]
pub(super) fn copy(
    path: &Path,
    target: &mut std::fs::File,
    deadline: tokio::time::Instant,
) -> super::SdkResult<String> {
    use super::{MAX_SOURCE, PluginError, check_deadline, fs_error};
    use sha2::{Digest as _, Sha256};
    use std::io::{Read as _, Write as _};

    let mut source = open(path).map_err(fs_error)?;
    let before = source.metadata().map_err(fs_error)?;
    if !before.is_file() || before.len() > MAX_SOURCE as u64 {
        return Err(PluginError::invalid_params(
            "document source must be a regular file up to 32 MiB",
        ));
    }
    let mut digest = Sha256::new();
    let mut copied = 0;
    let mut buffer = [0; 64 * 1024];
    loop {
        check_deadline(deadline)?;
        let count = source.read(&mut buffer).map_err(fs_error)?;
        if count == 0 {
            break;
        }
        copied += count as u64;
        if copied > MAX_SOURCE as u64 {
            return Err(PluginError::invalid_params(
                "document source exceeded 32 MiB while copying",
            ));
        }
        digest.update(&buffer[..count]);
        target.write_all(&buffer[..count]).map_err(fs_error)?;
    }
    let after = source.metadata().map_err(fs_error)?;
    if copied != before.len()
        || copied != after.len()
        || before.modified().map_err(fs_error)? != after.modified().map_err(fs_error)?
    {
        return Err(PluginError::invalid_params(
            "document source changed while copying; retry",
        ));
    }
    Ok(hex::encode(digest.finalize()))
}

#[cfg(not(any(
    windows,
    target_os = "macos",
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
)))]
pub(super) fn copy(
    path: &Path,
    target: &mut std::fs::File,
    deadline: tokio::time::Instant,
) -> super::SdkResult<String> {
    use super::{MAX_SOURCE, PluginError, check_deadline, fs_error, sha256_bytes};
    use std::io::Write as _;

    check_deadline(deadline)?;
    let bytes =
        agena_runtime_tools::read_regular_file_nofollow(path, MAX_SOURCE).map_err(|error| {
            if error.kind() == std::io::ErrorKind::InvalidData {
                PluginError::invalid_params_error(&error)
            } else {
                fs_error(error)
            }
        })?;
    target.write_all(&bytes).map_err(fs_error)?;
    Ok(sha256_bytes(&bytes))
}
