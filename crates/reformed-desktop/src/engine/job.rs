//! A kill-on-close job object around the engine on Windows: when the app's last handle to it
//! closes, however the app ends, the operating system ends the engine and anything it started.
//! Elsewhere there is nothing to hold: the engine's standard input pipe does that work.

#[cfg(windows)]
pub use windows::Job;

#[cfg(not(windows))]
pub use other::Job;

#[cfg(not(windows))]
mod other {
    use std::io;
    use std::process::Child;

    /// Nothing to hold on this system.
    pub struct Job;

    impl Job {
        pub fn attach(_child: &Child) -> io::Result<Job> {
            Ok(Job)
        }
    }
}

#[cfg(windows)]
mod windows {
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    /// The job; dropping it (or the app ending) ends every process in it. Its handle is not
    /// inheritable, so no child holds it open.
    pub struct Job(HANDLE);

    // SAFETY: a job handle is a kernel object reference usable from any thread.
    unsafe impl Send for Job {}

    /// The system's last error, when `ok` is false.
    fn check(ok: bool) -> io::Result<()> {
        ok.then_some(()).ok_or_else(io::Error::last_os_error)
    }

    impl Job {
        /// Puts `child` in a new kill-on-close job. The child runs for a moment before this: a
        /// process it starts in that gap is not in the job.
        pub fn attach(child: &Child) -> io::Result<Job> {
            // SAFETY: no arguments to validate: no attributes and no name.
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            check(!handle.is_null())?;
            let job = Job(handle);
            // SAFETY: an all-zero limit structure is a valid, empty one.
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: the handle is a live job and the pointer and size describe `limits`.
            let set = unsafe {
                SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    std::ptr::addr_of!(limits).cast::<c_void>(),
                    std::mem::size_of_val(&limits) as u32,
                )
            };
            check(set != 0)?;
            // SAFETY: both handles are live; `child` owns its process handle for this call.
            let assigned = unsafe { AssignProcessToJobObject(handle, child.as_raw_handle()) };
            check(assigned != 0)?;
            Ok(job)
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: the handle was created here and is closed once, here.
            unsafe { CloseHandle(self.0) };
        }
    }
}
