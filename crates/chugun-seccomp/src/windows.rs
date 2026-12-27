//! The calls of Windows that the standard library does not offer.

#[cfg(target_arch = "x86_64")]
pub mod debug;

use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle, RawHandle};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{mem, ptr};

use windows_sys::Win32::Foundation::{
    FILETIME, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_READONLY, FILE_BASIC_INFO, FILE_ID_INFO,
    FILE_STANDARD_INFO, FileBasicInfo, FileIdInfo, FileStandardInfo, GetCompressedFileSizeW,
    GetDiskFreeSpaceExW, GetFileAttributesW, GetFileInformationByHandle,
    GetFileInformationByHandleEx, INVALID_FILE_ATTRIBUTES, INVALID_FILE_SIZE, SetFileAttributesW,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JobObjectBasicAccountingInformation, OpenJobObjectW, QueryInformationJobObject,
    TerminateJobObject,
};
use windows_sys::Win32::System::SystemInformation::{
    GetSystemTimeAsFileTime, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows_sys::Win32::System::SystemServices::JOB_OBJECT_TERMINATE;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetSystemTimes, IDLE_PRIORITY_CLASS, SetPriorityClass,
};

/// What names a file on its volume, and when it changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileInfo {
    pub volume: u64,
    pub id: u128,
    pub links: u32,
    pub size: u64,
    /// 100 ns units since 1601. A write and each change of an attribute move the change time, also
    /// when the write time is put back.
    pub written: i64,
    pub changed: i64,
}

fn size_of<T>() -> u32 {
    u32::try_from(mem::size_of::<T>()).unwrap_or(0)
}

fn done(answer: i32) -> io::Result<()> {
    if answer == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// `T` is the structure of `class`: `FILE_BASIC_INFO`, `FILE_STANDARD_INFO` or `FILE_ID_INFO`.
fn ask<T: Copy + Default>(file: &File, class: i32) -> io::Result<T> {
    let mut answer = T::default();
    // SAFETY: the handle is open, and the system writes the structure of `class` to the local above,
    // at most its size. Each bit pattern is a value of it, because it holds integers only.
    done(unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            class,
            (&raw mut answer).cast(),
            size_of::<T>(),
        )
    })?;
    Ok(answer)
}

/// # Errors
/// Returns an error when the system refuses the question.
pub fn file_info(file: &File) -> io::Result<FileInfo> {
    let basic: FILE_BASIC_INFO = ask(file, FileBasicInfo)?;
    let standard: FILE_STANDARD_INFO = ask(file, FileStandardInfo)?;
    // ReFS has identifiers of 128 bits. A file system without them has the older ones.
    let (volume, id) = match ask::<FILE_ID_INFO>(file, FileIdInfo) {
        Ok(found) => (
            found.VolumeSerialNumber,
            u128::from_le_bytes(found.FileId.Identifier),
        ),
        Err(_) => older_id(file)?,
    };
    Ok(FileInfo {
        volume,
        id,
        links: standard.NumberOfLinks,
        size: u64::try_from(standard.EndOfFile).unwrap_or(0),
        written: basic.LastWriteTime,
        changed: basic.ChangeTime,
    })
}

fn older_id(file: &File) -> io::Result<(u64, u128)> {
    let mut found = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open, and the system fills the local above.
    done(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut found) })?;
    let id = u128::from(found.nFileIndexHigh) << 32 | u128::from(found.nFileIndexLow);
    Ok((u64::from(found.dwVolumeSerialNumber), id))
}

/// The bytes that a file takes on the disk, after compression.
///
/// # Errors
/// Returns an error when the file cannot be examined.
pub fn stored_bytes(path: &Path) -> io::Result<u64> {
    let name = wide(path)?;
    let mut high = 0;
    // SAFETY: the name ends with a zero, and the system writes one integer to the local above.
    let low = unsafe { GetCompressedFileSizeW(name.as_ptr(), &raw mut high) };
    if low == INVALID_FILE_SIZE {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(0) {
            return Err(error);
        }
    }
    Ok(u64::from(high) << 32 | u64::from(low))
}

/// # Errors
/// Returns an error when the attribute cannot be changed.
pub fn clear_read_only(path: &Path) -> io::Result<()> {
    let name = wide(path)?;
    // SAFETY: the name ends with a zero, and the call only reads it.
    let attributes = unsafe { GetFileAttributesW(name.as_ptr()) };
    if attributes == INVALID_FILE_ATTRIBUTES {
        return Err(io::Error::last_os_error());
    }
    if attributes & FILE_ATTRIBUTE_READONLY == 0 {
        return Ok(());
    }
    // SAFETY: the name ends with a zero, and the call only reads it.
    done(unsafe { SetFileAttributesW(name.as_ptr(), attributes & !FILE_ATTRIBUTE_READONLY) })
}

/// The free space that this user can take on the volume of `dir`.
///
/// # Errors
/// Returns an error when the volume does not answer.
pub fn free_bytes(dir: &Path) -> io::Result<u64> {
    let name = wide(dir)?;
    let mut free = 0;
    // SAFETY: the name ends with a zero, the system writes one integer to the local above, and it
    // takes null for an answer that nobody wants.
    done(unsafe {
        GetDiskFreeSpaceExW(
            name.as_ptr(),
            &raw mut free,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    })?;
    Ok(free)
}

/// The clock of the file system. It moves on once in some milliseconds, so it is behind the one of
/// [`SystemTime::now`].
#[must_use]
pub fn file_clock() -> SystemTime {
    let mut now = FILETIME::default();
    // SAFETY: the system fills the local above.
    unsafe { GetSystemTimeAsFileTime(&raw mut now) };
    let since_1970 = ticks(now).saturating_sub(116_444_736_000_000_000);
    UNIX_EPOCH + Duration::from_nanos(since_1970.saturating_mul(100))
}

fn ticks(time: FILETIME) -> u64 {
    u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)
}

#[derive(Clone, Copy)]
pub struct SystemTimes {
    pub idle: u64,
    pub kernel: u64,
    pub user: u64,
}

/// # Errors
/// Returns an error when the system does not answer.
pub fn system_times() -> io::Result<SystemTimes> {
    let [mut idle, mut kernel, mut user] = [FILETIME::default(); 3];
    // SAFETY: the system fills the three locals above.
    done(unsafe { GetSystemTimes(&raw mut idle, &raw mut kernel, &raw mut user) })?;
    Ok(SystemTimes {
        idle: ticks(idle),
        kernel: ticks(kernel),
        user: ticks(user),
    })
}

/// The memory that the system can hand out without paging.
#[must_use]
pub fn available_memory() -> Option<u64> {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>(),
        ..Default::default()
    };
    // SAFETY: the system fills the local above, whose first field gives its size.
    done(unsafe { GlobalMemoryStatusEx(&raw mut status) }).ok()?;
    Some(status.ullAvailPhys)
}

/// Each program that this process starts from now on gets the handle.
///
/// # Errors
/// Returns an error when the system refuses the change.
pub fn hand_down(file: &File) -> io::Result<()> {
    set_inherit(file.as_raw_handle(), HANDLE_FLAG_INHERIT)
}

/// No program that this process starts gets the standard handles by accident. A program in the
/// background would keep the pipe of the caller open, and the caller waits for the end of it.
/// `Command` still gives a child the streams that it names.
pub fn keep_standard_handles() {
    let handles = [
        io::stdin().as_raw_handle(),
        io::stdout().as_raw_handle(),
        io::stderr().as_raw_handle(),
    ];
    for handle in handles {
        if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
            // Best effort: a handle that is closed already is not inherited.
            let _ = set_inherit(handle, 0);
        }
    }
}

fn set_inherit(handle: RawHandle, flag: u32) -> io::Result<()> {
    // SAFETY: the call changes one flag of a handle of this process and touches no memory.
    done(unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, flag) })
}

/// Lowers the priority of this process. Each program that it starts inherits it.
///
/// # Errors
/// Returns an error when the system refuses the change.
pub fn lower_priority() -> io::Result<()> {
    // SAFETY: the call takes the pseudo handle of this process and touches no memory.
    done(unsafe { SetPriorityClass(GetCurrentProcess(), IDLE_PRIORITY_CLASS) })
}

fn wide(path: &Path) -> io::Result<Vec<u16>> {
    let mut name: Vec<u16> = path.as_os_str().encode_wide().collect();
    if name.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    name.push(0);
    Ok(name)
}

/// Counts the processes that this process and its programs start.
pub struct Offspring {
    job: Job,
}

impl Offspring {
    /// # Errors
    /// Returns an error when the system refuses the job object.
    pub fn watch() -> io::Result<Self> {
        Ok(Self {
            job: Job::around_this_process(None)?,
        })
    }

    /// The number of processes since [`Offspring::watch`].
    ///
    /// # Errors
    /// Returns an error when the system does not answer.
    pub fn count(&self) -> io::Result<u32> {
        let mut found = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: the handle is valid, and the system writes the structure of the class to the local
        // above, at most its size.
        done(unsafe {
            QueryInformationJobObject(
                self.job.handle.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&raw mut found).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>(),
                ptr::null_mut(),
            )
        })?;
        // The job holds this process too.
        Ok(found.TotalProcesses.saturating_sub(1))
    }
}

pub struct Job {
    handle: OwnedHandle,
}

impl Job {
    /// # Errors
    /// Returns `AlreadyExists` when the name is taken, and an error when the system refuses.
    pub fn enter(name: &str) -> io::Result<Self> {
        Self::around_this_process(Some(name))
    }

    fn around_this_process(name: Option<&str>) -> io::Result<Self> {
        let name = name.map(|name| wide(Path::new(name))).transpose()?;
        let pointer = name.as_ref().map_or(ptr::null(), Vec::as_ptr);
        // SAFETY: null security gives the default rights, and `pointer` is null or points to a name
        // that ends with a zero and lives past the call.
        let handle = unsafe { CreateJobObjectW(ptr::null(), pointer) };
        let status = io::Error::last_os_error();
        if handle.is_null() {
            return Err(status);
        }
        // SAFETY: the handle is valid, and nothing else owns it.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        if name.is_some() && status.kind() == io::ErrorKind::AlreadyExists {
            return Err(status);
        }
        // SAFETY: both handles are valid, and the call touches no memory.
        done(unsafe { AssignProcessToJobObject(handle.as_raw_handle(), GetCurrentProcess()) })?;
        Ok(Self { handle })
    }

    /// # Errors
    /// Returns `NotFound` when no job has the name, and an error when the system refuses.
    pub fn open(name: &str) -> io::Result<Self> {
        let name = wide(Path::new(name))?;
        // SAFETY: the name ends with a zero, and the call only reads it.
        let handle = unsafe { OpenJobObjectW(JOB_OBJECT_TERMINATE, 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the handle is valid, and nothing else owns it.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        Ok(Self { handle })
    }

    /// # Errors
    /// Returns an error when the system refuses.
    pub fn terminate(&self) -> io::Result<()> {
        // SAFETY: the handle is valid, and the call touches no memory.
        done(unsafe { TerminateJobObject(self.handle.as_raw_handle(), 1) })
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::Job;

    #[test]
    fn a_job_name_is_taken_once_and_ends_with_its_value() {
        let name = format!(r"Local\chugun-test-{}", std::process::id());
        let job = Job::enter(&name).unwrap();
        let taken = Job::enter(&name).map(drop).unwrap_err();
        assert_eq!(taken.kind(), io::ErrorKind::AlreadyExists);
        assert!(Job::open(&name).is_ok());
        drop(job);
        let gone = Job::open(&name).map(drop).unwrap_err();
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
    }
}
