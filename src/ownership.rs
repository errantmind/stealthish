//! Share the existing product lock with the Python release throughout migration.
//! Never unlink the lock file, poll for the owner, or open the Chrome profile.

use std::fs::File;
use std::io;
use std::path::Path;

#[derive(Debug)]
pub enum OwnershipError {
    Busy,
    InvalidPath,
    Io(io::Error),
}

impl From<io::Error> for OwnershipError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[cfg(target_os = "linux")]
impl From<rustix::io::Errno> for OwnershipError {
    fn from(error: rustix::io::Errno) -> Self {
        Self::Io(error.into())
    }
}

/// Keep the file open for the whole session or maintenance operation. Closing
/// the last handle releases ownership, including when the process exits.
#[must_use = "dropping the guard releases the profile lock"]
#[derive(Debug)]
pub struct ProfileLock {
    file: File,
}

impl ProfileLock {
    /// Setup must first create the private data root. This function creates
    /// only its state directory and owner.lock, never parent directories.
    pub fn acquire(data_root: &Path) -> Result<Self, OwnershipError> {
        if !data_root.is_absolute() || data_root.file_name().is_none() {
            return Err(OwnershipError::InvalidPath);
        }

        #[cfg(target_os = "linux")]
        let file = {
            use rustix::fs::{
                FileType, FlockOperation, Mode, OFlags, fchmod, flock, fstat, mkdirat, open, openat,
            };
            use rustix::io::Errno;
            use rustix::process::getuid;

            // Resolve state and the lock relative to held directories. Do not
            // follow links in the final component or change another owner's mode.
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let owner = getuid().as_raw();
            let root = open(data_root, flags, Mode::empty())?;
            let restrict_directory =
                |directory: &rustix::fd::OwnedFd| -> Result<(), OwnershipError> {
                    let info = fstat(directory)?;
                    if info.st_uid != owner {
                        return Err(OwnershipError::InvalidPath);
                    }
                    if Mode::from_raw_mode(info.st_mode) != Mode::RWXU {
                        fchmod(directory, Mode::RWXU)?;
                    }
                    Ok(())
                };
            restrict_directory(&root)?;
            match mkdirat(&root, c"state", Mode::RWXU) {
                Ok(()) | Err(Errno::EXIST) => (),
                Err(error) => return Err(error.into()),
            }
            let state = openat(&root, c"state", flags, Mode::empty())?;
            restrict_directory(&state)?;
            let file = openat(
                state,
                c"owner.lock",
                OFlags::RDWR
                    | OFlags::CREATE
                    | OFlags::CLOEXEC
                    | OFlags::NOFOLLOW
                    | OFlags::NONBLOCK
                    | OFlags::NOCTTY,
                Mode::RUSR | Mode::WUSR,
            )?;
            let info = fstat(&file)?;
            if FileType::from_raw_mode(info.st_mode) != FileType::RegularFile
                || info.st_uid != owner
            {
                return Err(OwnershipError::InvalidPath);
            }
            match flock(&file, FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => File::from(file),
                Err(Errno::AGAIN) => return Err(OwnershipError::Busy),
                Err(error) => return Err(error.into()),
            }
        };

        #[cfg(target_os = "windows")]
        let file = {
            use std::fs::{OpenOptions, create_dir};
            use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
            use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
                FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
                FILE_SHARE_WRITE,
            };

            // Hold the two directory handles without delete sharing until the
            // lock is open. Do not follow a link or junction in their place.
            let open_directory = |path: &Path| -> Result<File, OwnershipError> {
                let directory = OpenOptions::new()
                    .access_mode(FILE_READ_ATTRIBUTES)
                    .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                    .open(path)?;
                let info = directory.metadata()?;
                if !info.is_dir() || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return Err(OwnershipError::InvalidPath);
                }
                Ok(directory)
            };
            let _root_guard = open_directory(data_root)?;
            let state = data_root.join("state");
            match create_dir(&state) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
                Err(error) => return Err(error.into()),
            }
            let _state_guard = open_directory(&state)?;
            // Match the dev17 CreateFileW access and share mode. LockFileEx
            // alone would not exclude a process running the previous release.
            let file = match OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(FILE_SHARE_READ)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(state.join("owner.lock"))
            {
                Ok(file) => file,
                Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {
                    return Err(OwnershipError::Busy);
                }
                Err(error) => return Err(error.into()),
            };
            let info = file.metadata()?;
            if !info.is_file() || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(OwnershipError::InvalidPath);
            }
            file
        };
        Ok(Self { file })
    }
}

// Maintenance can borrow the same lock for verification, not reopen the path.
#[cfg(target_os = "linux")]
impl std::os::fd::AsFd for ProfileLock {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.file.as_fd()
    }
}

#[cfg(target_os = "windows")]
impl std::os::windows::io::AsHandle for ProfileLock {
    fn as_handle(&self) -> std::os::windows::io::BorrowedHandle<'_> {
        self.file.as_handle()
    }
}
