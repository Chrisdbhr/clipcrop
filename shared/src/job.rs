//! Hidden child processes parked in a Windows Job Object, so a crashed or killed ClipCrop cannot
//! leave an ffmpeg running. Every spawn is logged, and the job can report how many processes are
//! still alive — that number is the leak detector.

use std::process::Command;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

static JOB: OnceLock<usize> = OnceLock::new();

/// Creates (once) a job object that kills its members when the last handle closes.
fn job_handle() -> usize {
    *JOB.get_or_init(|| unsafe {
        let job: HANDLE = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            log::error!("could not create the job object; children may survive a crash");
            return 0;
        }

        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

        let ok = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if ok == 0 {
            CloseHandle(job);
            log::error!("could not set kill-on-close on the job object");
            return 0;
        }
        job as usize
    })
}

/// Starts a command with no console window and assigns it to the shared kill-on-close job.
pub fn spawn(cmd: &mut Command) -> std::io::Result<std::process::Child> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let program = cmd.get_program().to_string_lossy().into_owned();
    let args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let command_line = crate::export_job::to_command_line(&program, &args);

    let child = cmd.spawn()?;
    let pid = child.id();

    let job = job_handle();
    if job != 0 {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            let handle = child.as_raw_handle() as HANDLE;
            unsafe {
                AssignProcessToJobObject(job as HANDLE, handle);
            }
        }
    }

    log::info!("spawn pid={pid} {command_line}");
    Ok(child)
}

/// Number of processes still alive in the job (0 when the job could not be created).
///
/// This is the leak detector: it must fall back to zero shortly after every export, grab or
/// playback stops.
pub fn active_processes() -> u32 {
    let job = job_handle();
    if job == 0 {
        return 0;
    }

    let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
    let mut returned: u32 = 0;
    let ok = unsafe {
        QueryInformationJobObject(
            job as HANDLE,
            JobObjectBasicAccountingInformation,
            &mut info as *mut _ as *mut core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
            &mut returned,
        )
    };
    if ok == 0 { 0 } else { info.ActiveProcesses }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    #[test]
    fn spawn_runs_hidden_and_reports_output() {
        let mut cmd = Command::new("cmd");
        cmd.args(["/c", "echo", "clipcrop"]).stdout(Stdio::piped());

        let child = spawn(&mut cmd).expect("spawned");
        let output = child.wait_with_output().expect("waited");
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("clipcrop"));
    }

    #[test]
    fn job_handle_is_created_once() {
        let a = job_handle();
        let b = job_handle();
        assert_eq!(a, b);
        assert_ne!(a, 0);
    }

    #[test]
    fn active_processes_tracks_children() {
        let baseline = active_processes();

        let mut cmd = Command::new("cmd");
        cmd.args(["/c", "ping", "-n", "3", "127.0.0.1"])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = spawn(&mut cmd).expect("spawned");

        let mut seen = false;
        for _ in 0..20 {
            if active_processes() > baseline {
                seen = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(seen, "child should be counted inside the job");

        let _ = child.kill();
        let _ = child.wait();

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if active_processes() <= baseline {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            active_processes() <= baseline,
            "child still counted after being killed: {}",
            active_processes()
        );
    }
}
