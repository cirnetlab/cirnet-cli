use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io,
    mem::{MaybeUninit, size_of},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle},
        process::ExitStatusExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, GetLastError, HANDLE, WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    },
    System::{JobObjects::*, Threading::*},
};

pub(crate) struct ProcessJob(OwnedHandle);

const JOB_OBJECT_QUERY: u32 = 0x0004;

impl ProcessJob {
    pub(crate) fn attach(child: &Child) -> Result<Self> {
        Self::attach_handle(child.as_raw_handle())
    }

    pub(crate) fn attach_handle(child: RawHandle) -> Result<Self> {
        let job = Self::create(null())?;
        if unsafe { AssignProcessToJobObject(job.0.as_raw_handle(), child) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(job)
    }

    pub(crate) fn named(session: &str) -> Result<Self> {
        let name = job_name(session)?;
        Self::create(name.as_ptr())
    }

    fn create(name: *const u16) -> Result<Self> {
        // Null security attributes create a non-inheritable handle.
        let handle = unsafe { CreateJobObjectW(null(), name) };
        let created = unsafe { GetLastError() };
        let job = Self(owned(handle)?);
        if !name.is_null() && created == ERROR_ALREADY_EXISTS {
            bail!("A Windows Job Object already owns this CNL session");
        }
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if unsafe {
            SetInformationJobObject(
                job.0.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        Ok(job)
    }

    /// Call only after the recorded owner has exited. A live observer must never
    /// keep a second handle to a kill-on-close job.
    pub(crate) fn verify_released(session: &str) -> Result<()> {
        let name = job_name(session)?;
        let handle = unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, name.as_ptr()) };
        if handle.is_null() {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
                Ok(())
            } else {
                Err(error.into())
            };
        }
        Self(owned(handle)?).wait_empty(Duration::from_secs(5))
    }

    pub(crate) fn wait_empty(&self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            let mut counts = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            if unsafe {
                QueryInformationJobObject(
                    self.0.as_raw_handle(),
                    JobObjectBasicAccountingInformation,
                    (&mut counts as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                    size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    null_mut(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error().into());
            }
            if counts.ActiveProcesses == 0 {
                return Ok(());
            }
            if Instant::now() >= deadline {
                bail!(
                    "The owned Windows process tree is still active. Inspect the CNL session logs and retry."
                );
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    pub(crate) fn terminate(&self) -> Result<()> {
        if unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        self.wait_empty(Duration::from_secs(5))
    }

    pub(crate) fn spawn(&self, command: &Command, log: &Path) -> Result<ManagedChild> {
        self.spawn_logged(command, log, None)
    }

    pub(crate) fn capture(
        &self,
        command: &Command,
        output: &Path,
        timeout: Duration,
        cancelled: &impl Fn() -> bool,
    ) -> Result<String> {
        let error_log = output.with_extension("stderr.log");
        let mut child = self.spawn_logged(command, output, Some(error_log.clone()))?;
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = child.try_wait()? {
                if !status.success() {
                    let detail = fs::read(&error_log)
                        .map(|bytes| super::sanitize_console_output(&bytes))
                        .unwrap_or_default();
                    bail!(
                        "{:?} exited with {status}. {} · {}",
                        command.get_program(),
                        detail.trim(),
                        error_log.display()
                    );
                }
                return Ok(fs::read_to_string(output)?.trim().to_owned());
            }
            if cancelled() || Instant::now() >= deadline {
                bail!(
                    "CNL probe was cancelled or timed out. Inspect {}",
                    output.display()
                );
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn spawn_logged(
        &self,
        command: &Command,
        log: &Path,
        stderr: Option<PathBuf>,
    ) -> Result<ManagedChild> {
        let spec = log.with_extension("command.json");
        let invocation = Invocation {
            program: command.get_program().into(),
            args: command.get_args().map(OsStr::to_owned).collect(),
            env: command
                .get_envs()
                .map(|(key, value)| (key.to_owned(), value.map(OsStr::to_owned)))
                .collect(),
            directory: command.get_current_dir().map(Path::to_owned),
            log: log.to_owned(),
            stderr,
        };
        crate::environment::write_json(&spec, &invocation)?;
        let result = self.spawn_exec(&spec);
        if result.is_err() {
            let _ = fs::remove_file(spec);
        }
        result
    }

    fn spawn_exec(&self, spec: &Path) -> Result<ManagedChild> {
        let exe = std::env::current_exe()?;
        // Both values are Windows file paths. Windows forbids embedded quotes,
        // and neither filename ends with a backslash.
        let mut command = OsString::from("\"");
        command.push(&exe);
        command.push("\" __managed-exec \"");
        command.push(spec);
        command.push("\"");
        self.spawn_image(&exe, &command)
    }

    fn spawn_image(&self, exe: &Path, command: &OsStr) -> Result<ManagedChild> {
        let application = wide(exe.as_os_str());
        let mut command = wide(command);
        let mut handles = [self.0.as_raw_handle()];
        let mut bytes = 0;
        // The first call obtains the required allocation size.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes) };
        let mut storage = vec![MaybeUninit::<usize>::uninit(); bytes.div_ceil(size_of::<usize>())];
        let list = storage.as_mut_ptr().cast();
        if unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut bytes) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        struct Attributes(LPPROC_THREAD_ATTRIBUTE_LIST);
        impl Drop for Attributes {
            fn drop(&mut self) {
                unsafe { DeleteProcThreadAttributeList(self.0) };
            }
        }
        let attributes = Attributes(list);
        if unsafe {
            UpdateProcThreadAttribute(
                attributes.0,
                0,
                PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
                handles.as_mut_ptr().cast(),
                size_of::<[HANDLE; 1]>(),
                null_mut(),
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error())
                .context("Windows Job Object creation-time assignment is unavailable");
        }
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.lpAttributeList = attributes.0;
        let mut process = PROCESS_INFORMATION::default();
        // The kernel assigns the worker before any user code can run. Request
        // neither breakaway nor handle inheritance, even under an outer job.
        if unsafe {
            CreateProcessW(
                application.as_ptr(),
                command.as_mut_ptr(),
                null(),
                null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW,
                null(),
                null(),
                &startup.StartupInfo,
                &mut process,
            )
        } == 0
        {
            return Err(io::Error::last_os_error()).context(
                "Could not launch inside the CNL Windows Job Object. The host may prohibit nested jobs. Use a supported Windows terminal or inspect the host's process policy.",
            );
        }
        let handle = owned(process.hProcess)?;
        drop(owned(process.hThread)?);
        Ok(ManagedChild {
            handle,
            pid: process.dwProcessId,
        })
    }
}

pub(crate) struct ManagedChild {
    handle: OwnedHandle,
    pub(crate) pid: u32,
}

impl ManagedChild {
    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match unsafe { WaitForSingleObject(self.handle.as_raw_handle(), 0) } {
            WAIT_TIMEOUT => Ok(None),
            WAIT_OBJECT_0 => {
                let mut exit = 0;
                if unsafe { GetExitCodeProcess(self.handle.as_raw_handle(), &mut exit) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Some(ExitStatus::from_raw(exit)))
            }
            _ => Err(io::Error::last_os_error()),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Invocation {
    program: OsString,
    args: Vec<OsString>,
    env: Vec<(OsString, Option<OsString>)>,
    directory: Option<PathBuf>,
    log: PathBuf,
    stderr: Option<PathBuf>,
}

pub(crate) fn exec_managed(spec: &Path) -> Result<()> {
    let invocation: Invocation = serde_json::from_slice(&fs::read(spec)?)?;
    let mut command = Command::new(&invocation.program);
    command.args(invocation.args).env_remove("CNL_TUI_REPORT");
    for (name, value) in invocation.env {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    if let Some(dir) = invocation.directory {
        command.current_dir(dir);
    }
    let output = File::options()
        .create_new(true)
        .write(true)
        .open(invocation.log)?;
    let error_output = match invocation.stderr {
        Some(path) => File::options().create_new(true).write(true).open(path)?,
        None => output.try_clone()?,
    };
    let mut diagnostic = error_output.try_clone()?;
    super::hidden(
        command
            .stdin(Stdio::null())
            .stdout(output)
            .stderr(error_output),
    );
    let status = match command.status() {
        Ok(status) => status,
        Err(error) => {
            use std::io::Write;
            writeln!(
                diagnostic,
                "Could not start {:?}: {error}",
                invocation.program
            )?;
            return Err(error.into());
        }
    };
    std::process::exit(status.code().unwrap_or(1));
}

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain([0]).collect()
}

fn job_name(session: &str) -> Result<Vec<u16>> {
    if session.len() > 128
        || session.is_empty()
        || !session
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        bail!("Invalid CNL session identity");
    }
    Ok(wide(OsStr::new(&format!(
        "Global\\CIRNETLAB-CNL-{session}"
    ))))
}

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() {
        Err(io::Error::last_os_error())
    } else {
        // The Win32 creation call returned a valid, uniquely owned handle.
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build::output_dir, environment::write_json, runtime::Process};

    const FIXTURE: &str = "CNL_WINDOWS_JOB_FIXTURE";

    fn test_command(case: &str) -> (PathBuf, OsString) {
        let exe = std::env::current_exe().unwrap();
        let mut line = OsString::from("\"");
        line.push(&exe);
        line.push(format!("\" --exact process::windows_job::tests::{case}"));
        (exe, line)
    }

    fn fixture_command(case: &str, dir: &Path) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        super::super::hidden(
            command
                .args(["--exact", &format!("process::windows_job::tests::{case}")])
                .env(FIXTURE, dir)
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        );
        command
    }

    #[test]
    fn owner_fixture() {
        let Some(dir) = std::env::var_os(FIXTURE).map(PathBuf::from) else {
            return;
        };
        let job = ProcessJob::named(dir.file_name().unwrap().to_str().unwrap()).unwrap();
        let (exe, args) = test_command("root_fixture");
        let _child = job.spawn_image(&exe, &args).unwrap();
        thread::sleep(Duration::from_secs(30));
    }

    #[test]
    fn root_fixture() {
        let Some(dir) = std::env::var_os(FIXTURE).map(PathBuf::from) else {
            return;
        };
        let mut child = fixture_command("leaf_fixture", &dir).spawn().unwrap();
        write_json(
            &dir.join("tree.json"),
            &[
                Process::identify(std::process::id()).unwrap(),
                Process::identify(child.id()).unwrap(),
            ],
        )
        .unwrap();
        let _ = child.wait();
    }

    #[test]
    fn leaf_fixture() {
        if std::env::var_os(FIXTURE).is_some() {
            thread::sleep(Duration::from_secs(30));
        }
    }

    #[test]
    fn killing_the_job_owner_releases_descendants_and_preserves_an_unrelated_process() {
        let dir = output_dir(&std::env::temp_dir(), "cnl-job-test").unwrap();
        struct Fixture(Child);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut owner = Fixture(fixture_command("owner_fixture", &dir).spawn().unwrap());
        let mut unrelated = Fixture(fixture_command("leaf_fixture", &dir).spawn().unwrap());
        let record = dir.join("tree.json");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !record.exists() && Instant::now() < deadline {
            assert!(owner.0.try_wait().unwrap().is_none());
            thread::sleep(Duration::from_millis(50));
        }
        let tree: [Process; 2] = serde_json::from_slice(&fs::read(record).unwrap()).unwrap();
        assert!(tree.iter().all(|process| process.active().unwrap()));
        owner.0.kill().unwrap();
        owner.0.wait().unwrap();
        ProcessJob::verify_released(dir.file_name().unwrap().to_str().unwrap()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        for process in tree {
            while process.active().unwrap() {
                assert!(
                    Instant::now() < deadline,
                    "owned PID {} survived owner exit",
                    process.pid
                );
                thread::sleep(Duration::from_millis(50));
            }
        }
        assert!(unrelated.0.try_wait().unwrap().is_none());
        drop(unrelated);
        let _ = fs::remove_dir_all(dir);
    }
}
