//! For the tests of an app (feature `session-end-test`): the end of the session without ending one, and the count of
//! the processes started.
//!
//! What [`watch`](super::watch) learns stays for the whole process, so such a test runs in a process of its own
//! (the test program started again with the test's name), or alone.

use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
    QueryInformationJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, SendMessageW, WM_ENDSESSION, WM_QUERYENDSESSION,
};

unsafe extern "system" fn collect(window: HWND, list: LPARAM) -> BOOL {
    // SAFETY: `list` is the list that `tell` passed
    unsafe { &mut *(list.0 as *mut Vec<HWND>) }.push(window);
    true.into()
}

/// Sends the message to every top-level window of this thread, as Windows does at the end of a session; their answers.
fn tell(message: u32, wparam: usize) -> Vec<isize> {
    let mut windows: Vec<HWND> = Vec::new();
    // SAFETY: the list outlives the call; the windows are this thread's, which calls their procedures
    unsafe {
        let _ = EnumThreadWindows(
            GetCurrentThreadId(),
            Some(collect),
            LPARAM(&mut windows as *mut Vec<HWND> as isize),
        );
        windows
            .into_iter()
            .map(|window| SendMessageW(window, message, Some(WPARAM(wparam)), Some(LPARAM(0))).0)
            .collect()
    }
}

/// Windows asks whether the session may end (`WM_QUERYENDSESSION`); what the windows answered (0: no). Call it on the
/// thread that called [`watch`](super::watch).
pub fn query() -> Vec<isize> {
    tell(WM_QUERYENDSESSION, 0)
}

/// Windows says that the session ends, or that it goes on after all (`WM_ENDSESSION`).
pub fn end(ends: bool) {
    tell(WM_ENDSESSION, usize::from(ends));
}

/// Counts the processes that this process and its children start (a job of its own).
pub struct Started {
    job: windows::Win32::Foundation::HANDLE,
}

impl Started {
    /// Counts from now on. Panics when this process cannot be put in a job.
    pub fn watch() -> Self {
        // SAFETY: a job without a name or limits; the handle lives as long as the process
        let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.expect("a job");
        // SAFETY: the pseudo handle of this process
        unsafe { AssignProcessToJobObject(job, GetCurrentProcess()) }.expect("this process in it");
        Self { job }
    }

    /// How many processes were ever in the job: this one, and every one started since.
    pub fn total(&self) -> u32 {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: the buffer is as large as said
        unsafe {
            QueryInformationJobObject(
                Some(self.job),
                JobObjectBasicAccountingInformation,
                &mut info as *mut _ as *mut _,
                std::mem::size_of_val(&info) as u32,
                None,
            )
        }
        .expect("the job's count");
        info.TotalProcesses
    }
}
