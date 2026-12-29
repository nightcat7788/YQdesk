//! Lightweight Win32 Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) RAII
//! wrapper using direct `kernel32` FFI bindings so no extra `windows` Cargo
//! features are required.
//!
//! Dropping [`KillOnCloseJob`] closes the job handle, instructing the Windows
//! kernel to terminate every assigned child process automatically even if the
//! parent crashes or exits abruptly without running destructors.

use std::ffi::c_void;
use std::mem::size_of;
use std::os::windows::io::AsRawHandle;
use std::process::Child;

const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

#[repr(C)]
#[derive(Default)]
struct JobObjectBasicLimitInformation {
    per_process_user_time_limit: i64,
    per_job_user_time_limit: i64,
    limit_flags: u32,
    minimum_working_set_size: usize,
    maximum_working_set_size: usize,
    active_process_limit: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

#[repr(C)]
#[derive(Default)]
struct IoCounters {
    read_operation_count: u64,
    write_operation_count: u64,
    other_operation_count: u64,
    read_transfer_count: u64,
    write_transfer_count: u64,
    other_transfer_count: u64,
}

#[repr(C)]
#[derive(Default)]
struct JobObjectExtendedLimitInformation {
    basic_limit_information: JobObjectBasicLimitInformation,
    io_info: IoCounters,
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory_used: usize,
    peak_job_memory_used: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateJobObjectW(lp_job_attributes: *mut c_void, lp_name: *const u16) -> *mut c_void;
    fn SetInformationJobObject(
        h_job: *mut c_void,
        job_object_information_class: u32,
        lp_job_object_information: *const c_void,
        cb_job_object_information_length: u32,
    ) -> i32;
    fn AssignProcessToJobObject(h_job: *mut c_void, h_process: *mut c_void) -> i32;
    fn CloseHandle(h_object: *mut c_void) -> i32;
    fn GetLastError() -> u32;
}

/// RAII Win32 Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
pub struct KillOnCloseJob {
    handle: *mut c_void,
}

// SAFETY: Win32 Job Object kernel handles are thread-safe OS objects.
unsafe impl Send for KillOnCloseJob {}
unsafe impl Sync for KillOnCloseJob {}

impl AsRawHandle for KillOnCloseJob {
    fn as_raw_handle(&self) -> std::os::windows::io::RawHandle {
        self.handle
    }
}

impl KillOnCloseJob {
    /// Creates an anonymous Win32 Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
    pub fn new() -> Result<Self, String> {
        // SAFETY: creating an anonymous job object with default security attributes.
        let handle = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
        if handle.is_null() {
            let err = unsafe { GetLastError() };
            return Err(format!("CreateJobObjectW 失败（错误码 {err}）"));
        }
        let job = Self { handle };
        let mut info = JobObjectExtendedLimitInformation::default();
        info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `job.handle` is a valid job object handle and `info` matches
        // Win32 `JOBOBJECT_EXTENDED_LIMIT_INFORMATION`.
        let ok = unsafe {
            SetInformationJobObject(
                job.handle,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                (&info as *const JobObjectExtendedLimitInformation).cast::<c_void>(),
                size_of::<JobObjectExtendedLimitInformation>() as u32,
            )
        };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            return Err(format!("SetInformationJobObject 失败（错误码 {err}）"));
        }
        Ok(job)
    }

    /// Assigns a raw Win32 process handle (`HANDLE`) to this job object.
    ///
    /// # Safety
    /// `process_handle` must be a valid open process handle with
    /// `PROCESS_SET_QUOTA | PROCESS_TERMINATE`.
    pub unsafe fn assign_raw_process_handle(
        &self,
        process_handle: *mut c_void,
    ) -> Result<(), String> {
        if process_handle.is_null() {
            return Err("无效的进程句柄，无法绑定 Job Object".to_owned());
        }
        // SAFETY: caller guarantees `process_handle` is a valid process handle.
        let ok = unsafe { AssignProcessToJobObject(self.handle, process_handle) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            return Err(format!("AssignProcessToJobObject 失败（错误码 {err}）"));
        }
        Ok(())
    }

    /// Assigns a `std::process::Child` to this job object.
    pub fn assign_child(&self, child: &Child) -> Result<(), String> {
        let raw = child.as_raw_handle();
        // SAFETY: `Child::as_raw_handle` returns a valid live Win32 process handle.
        unsafe { self.assign_raw_process_handle(raw) }
    }
}

impl Drop for KillOnCloseJob {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` is uniquely owned by this `KillOnCloseJob`.
            unsafe {
                let _ = CloseHandle(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn extended_limit_info_matches_win64_abi_size() {
        assert_eq!(size_of::<JobObjectBasicLimitInformation>(), 64);
        assert_eq!(size_of::<IoCounters>(), 48);
        assert_eq!(size_of::<JobObjectExtendedLimitInformation>(), 144);
    }

    #[test]
    fn dropping_kill_on_close_job_terminates_assigned_child_process() {
        let job = KillOnCloseJob::new().expect("CreateJobObjectW + SetInformationJobObject");
        let mut child = Command::new("cmd.exe")
            .args(["/C", "ping -n 30 127.0.0.1 >nul"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .spawn()
            .expect("spawn child");

        job.assign_child(&child)
            .expect("AssignProcessToJobObject succeeds");
        assert!(
            child.try_wait().unwrap().is_none(),
            "child should still be running while job is alive"
        );

        // Dropping the job must kill the child immediately via kernel kill-on-close.
        drop(job);

        let deadline = Instant::now() + Duration::from_secs(3);
        let exited = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Some(status);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(25));
        };
        assert!(
            exited.is_some(),
            "child process must terminate promptly when KillOnCloseJob drops"
        );
    }
}
