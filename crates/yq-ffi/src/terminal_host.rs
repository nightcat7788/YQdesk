//! Remote terminal host for both controlled and controller sides.
//!
//! - Controlled side ([`ControlledTerminalHost`]): enforces `permission::CONTROL`
//!   and live `SettingsStore::allow_terminal`, spawns a hidden UTF-8 shell
//!   (Windows PowerShell with `CREATE_NO_WINDOW`, fallback `cmd.exe /Q /K chcp
//!   65001 >nul`; Unix `bash`/`sh`), chunks stdout/stderr `≤ 16 KiB`, and kills
//!   the entire process tree on close or `Drop` so zero orphan child processes
//!   survive.
//! - Controller side ([`ControllerTerminalState`]): maintains the 128 KiB
//!   UTF-8-boundary-safe output ring buffer and monotonic `output_seq`.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc as std_mpsc};
use std::thread;
use std::time::Duration;

use tokio::sync::mpsc;
use yq_core::protocol::{ControlMessage, permission};
use yq_core::settings::SettingsStore;
use yq_core::transport::controlled::ControlledSession;
#[cfg(windows)]
use yq_platform_windows::job_object::KillOnCloseJob;

use crate::state::{AppState, TerminalSnapshot};

/// Maximum payload per `ControlMessage::TerminalData` frame (16 KiB).
pub const TERMINAL_CHUNK_MAX: usize = 16 * 1024;

/// Maximum retained UTF-8 output bytes in the controller snapshot (128 KiB).
pub const TERMINAL_BUFFER_MAX_BYTES: usize = 128 * 1024;

/// Exact refusal reason when the session only holds `permission::VIEW`.
pub const REFUSE_READ_ONLY: &str = "只读观摩模式不允许打开远程终端";

/// Exact refusal reason when `settings.allow_terminal == false`.
pub const REFUSE_DISABLED: &str = "被控端已在安全设置中关闭远程终端权限";

/// Internal read buffer size per reader thread (`≤ TERMINAL_CHUNK_MAX`).
const READ_BUF_LEN: usize = 8 * 1024;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
const PS_UTF8_LOOP: &str = "$utf8=[System.Text.UTF8Encoding]::new($false); \
    try { [Console]::InputEncoding=$utf8 } catch {}; \
    try { [Console]::OutputEncoding=$utf8 } catch {}; \
    $OutputEncoding=$utf8; \
    $r=[System.IO.StreamReader]::new([Console]::OpenStandardInput(),$utf8); \
    while(($l=$r.ReadLine()) -ne $null){ \
        if($l.Trim().Length -eq 0){ continue }; \
        try { Invoke-Expression $l | Out-Default } catch { [Console]::Error.WriteLine($_.ToString()) } \
    }";

/// Asynchronous events emitted by the controlled-side shell threads.
#[derive(Debug)]
pub enum TerminalEvent {
    Data { term_id: u32, data: Vec<u8> },
    Exited { term_id: u32, exit_code: i32 },
}

/// Validates controlled-side terminal open permissions against both the
/// session grant and live persisted `settings.json`.
pub fn check_open_allowed(data_dir: &Path, granted: u8) -> Result<(), &'static str> {
    if granted != permission::CONTROL {
        return Err(REFUSE_READ_ONLY);
    }
    let allow = SettingsStore::open(data_dir)
        .and_then(|store| store.load())
        .map(|file| file.allow_terminal)
        .unwrap_or(true);
    if !allow {
        return Err(REFUSE_DISABLED);
    }
    Ok(())
}

/// Resolves `%SystemRoot%\System32\<exe>` so Windows `SYSTEM` service never
/// looks up system utilities through a mutable `PATH`.
#[cfg(windows)]
fn system32_exe(name: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32").join(name)
}

/// Kills a process and its entire descendant tree on Windows without flashing a
/// console window.
#[cfg(windows)]
pub fn kill_process_tree(pid: u32) {
    use std::os::windows::process::CommandExt;

    let _ = Command::new(system32_exe("taskkill.exe"))
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Assign the live shell handle before forwarding any input. Descendants
/// inherit this private job even if their immediate parent later exits.
#[cfg(windows)]
fn create_shell_job(
    process: &ShellProcess,
    service_ctx: Option<&crate::service_ipc::ServiceAgentContext>,
) -> Result<Arc<KillOnCloseJob>, String> {
    use std::os::windows::io::AsRawHandle;

    let _imp = service_ctx
        .map(|svc| svc.enter_user_impersonation())
        .transpose()?;
    let job = KillOnCloseJob::new()?;
    let shell = match process {
        ShellProcess::Std(child) => child.as_raw_handle(),
        ShellProcess::WinUser(child) => child.as_raw_handle(),
    };
    // SAFETY: both variants own their original process creation handle.
    unsafe { job.assign_raw_process_handle(shell)? };
    Ok(Arc::new(job))
}

#[cfg(windows)]
fn job_process_ids(job: &KillOnCloseJob) -> Result<Vec<u32>, String> {
    use std::mem::{offset_of, size_of, size_of_val};
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{ERROR_MORE_DATA, HANDLE};
    use windows::Win32::System::JobObjects::{
        JOBOBJECT_BASIC_PROCESS_ID_LIST, JobObjectBasicProcessIdList, QueryInformationJobObject,
    };

    // The two DWORD counters precede a variable-length array of ULONG_PTRs.
    const HEADER: usize =
        offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList) / size_of::<usize>();
    let mut words = vec![0usize; HEADER + 16];
    loop {
        // SAFETY: the allocation is pointer-aligned and includes the header
        // and at least one ID. The job remains owned throughout the query.
        let result = unsafe {
            QueryInformationJobObject(
                Some(HANDLE(job.as_raw_handle())),
                JobObjectBasicProcessIdList,
                words.as_mut_ptr().cast(),
                size_of_val(words.as_slice()) as u32,
                None,
            )
        };
        match result {
            Ok(()) => {
                // SAFETY: the successful query initialized the fixed header.
                let header = unsafe { &*words.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
                let count = header.NumberOfProcessIdsInList as usize;
                if count == header.NumberOfAssignedProcesses as usize
                    && count <= words.len() - HEADER
                {
                    return Ok(words[HEADER..HEADER + count]
                        .iter()
                        .map(|&pid| pid as u32)
                        .collect());
                }
            }
            Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() => {}
            Err(e) => return Err(e.to_string()),
        }
        if words.len() >= 1 << 20 {
            return Err("终端子进程数量超出限制".into());
        }
        words.resize(words.len() * 2, 0);
    }
}

/// Piped stdin cannot deliver console CTRL_C_EVENT. Stop only processes
/// verified as members of this shell's job, leaving the shell available.
#[cfg(windows)]
fn interrupt_shell_children(
    job: &KillOnCloseJob,
    shell_pid: u32,
    service_ctx: Option<&crate::service_ipc::ServiceAgentContext>,
) -> Result<(), String> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::IsProcessInJob;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, TerminateProcess,
    };
    use windows::core::{BOOL, Owned};

    let _imp = service_ctx
        .map(|svc| svc.enter_user_impersonation())
        .transpose()?;
    let job_handle = HANDLE(job.as_raw_handle());
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    loop {
        let mut members = job_process_ids(job)?;
        members.retain(|&pid| pid != shell_pid);
        if members.is_empty() {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err("无法终止所有终端子进程".into());
        }
        for pid in members {
            // The PID may have been reused since the query. Pin the object
            // and verify membership on the very handle used for termination.
            let rights = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE;
            let Ok(handle) = (unsafe { OpenProcess(rights, false, pid) }) else {
                continue;
            };
            // SAFETY: OpenProcess returned an owned handle. Neither Win32
            // operation below consumes it, and the job is borrowed throughout.
            let process = unsafe { Owned::new(handle) };
            let mut member = BOOL::default();
            if unsafe { IsProcessInJob(*process, Some(job_handle), &mut member) }.is_ok()
                && member.as_bool()
            {
                let _ = unsafe { TerminateProcess(*process, 1) };
            }
        }
        // Termination is asynchronous and a wrapper could have forked since
        // the query. Recheck before acknowledging or dispatching more input.
        thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(not(windows))]
pub fn kill_process_tree(_pid: u32) {}

enum ShellProcess {
    Std(Child),
    #[cfg(windows)]
    WinUser(yq_platform_windows::sysinfo::SpawnedUserProcess),
}

impl ShellProcess {
    fn try_wait(&mut self) -> Result<Option<i32>, ()> {
        match self {
            Self::Std(c) => match c.try_wait() {
                Ok(Some(st)) => Ok(Some(st.code().unwrap_or(-1))),
                Ok(None) => Ok(None),
                Err(_) => Err(()),
            },
            #[cfg(windows)]
            Self::WinUser(p) => p.try_wait().map_err(|_| ()),
        }
    }

    fn kill_and_wait(&mut self) {
        match self {
            Self::Std(c) => {
                let _ = c.kill();
                let _ = c.wait();
            }
            #[cfg(windows)]
            Self::WinUser(p) => p.kill_and_wait(),
        }
    }
}

struct SpawnedShellIo {
    process: ShellProcess,
    pid: u32,
    stdin: Box<dyn Write + Send>,
    stdout: Box<dyn Read + Send>,
    stderr: Box<dyn Read + Send>,
    shell_name: String,
    is_cmd: bool,
    init_script: Option<String>,
}

struct ActiveShell {
    term_id: u32,
    #[cfg(any(test, not(windows)))]
    pid: u32,
    #[cfg(windows)]
    job: Option<Arc<KillOnCloseJob>>,
    stdin_tx: Option<std_mpsc::SyncSender<Vec<u8>>>,
    closed_by_us: Arc<AtomicBool>,
    child: Arc<Mutex<Option<ShellProcess>>>,
}

impl ActiveShell {
    fn terminate(&mut self) {
        self.closed_by_us.store(true, Ordering::Release);
        // Drop stdin channel first so the writer thread closes stdin and exits.
        self.stdin_tx.take();
        // Closing the private job also covers workers whose parent exited.
        #[cfg(windows)]
        self.job.take();
        let mut guard = self.child.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(mut child) = guard.take() {
            #[cfg(not(windows))]
            kill_process_tree(self.pid);
            child.kill_and_wait();
        }
    }
}

impl Drop for ActiveShell {
    fn drop(&mut self) {
        self.terminate();
    }
}

/// Controlled-side single-active-shell host tied to one `ControlledSession`.
/// Dropping this host unconditionally terminates the active shell process tree.
pub struct ControlledTerminalHost {
    data_dir: PathBuf,
    service_ctx: Option<crate::service_ipc::ServiceAgentContext>,
    event_tx: mpsc::UnboundedSender<TerminalEvent>,
    active: Option<ActiveShell>,
}

impl ControlledTerminalHost {
    #[cfg(test)]
    pub fn new(data_dir: PathBuf) -> (Self, mpsc::UnboundedReceiver<TerminalEvent>) {
        Self::new_with_service(data_dir, None)
    }

    pub fn new_with_service(
        data_dir: PathBuf,
        service_ctx: Option<crate::service_ipc::ServiceAgentContext>,
    ) -> (Self, mpsc::UnboundedReceiver<TerminalEvent>) {
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        (
            Self {
                data_dir,
                service_ctx,
                event_tx,
                active: None,
            },
            event_rx,
        )
    }

    /// Returns the OS PID of the currently active shell, if any (used in tests).
    #[cfg(test)]
    pub fn active_pid(&self) -> Option<u32> {
        self.active.as_ref().map(|s| s.pid)
    }

    /// Opens a fresh shell for `term_id`, closing any previously active shell.
    pub fn open(
        &mut self,
        granted: u8,
        term_id: u32,
        _cols: u16,
        _rows: u16,
    ) -> Result<String, String> {
        check_open_allowed(&self.data_dir, granted).map_err(str::to_owned)?;
        let spawned = if let Some(ref svc_ctx) = self.service_ctx {
            spawn_service_user_shell(svc_ctx)?
        } else {
            spawn_portable_shell()?
        };
        #[cfg(windows)]
        let job = match create_shell_job(&spawned.process, self.service_ctx.as_ref()) {
            Ok(job) => job,
            Err(err) => {
                let mut process = spawned.process;
                process.kill_and_wait();
                return Err(format!("无法跟踪终端子进程：{err}"));
            }
        };
        self.close_all();

        let SpawnedShellIo {
            process,
            pid,
            stdin: child_stdin,
            stdout: child_stdout,
            stderr: child_stderr,
            shell_name,
            is_cmd,
            init_script,
        } = spawned;

        let (stdin_tx, stdin_rx) = std_mpsc::sync_channel::<Vec<u8>>(128);
        if let Some(init) = init_script {
            let _ = stdin_tx.try_send(init.into_bytes());
        }

        let closed_by_us = Arc::new(AtomicBool::new(false));
        let child_arc = Arc::new(Mutex::new(Some(process)));

        // Stdin writer thread.
        #[cfg(windows)]
        let (writer_event_tx, writer_svc_ctx, writer_job) = (
            self.event_tx.clone(),
            self.service_ctx.clone(),
            Arc::downgrade(&job),
        );
        thread::Builder::new()
            .name(format!("yq-term-in-{term_id}"))
            .spawn(move || {
                let mut stdin = child_stdin;
                while let Ok(bytes) = stdin_rx.recv() {
                    #[cfg(windows)]
                    if bytes == [0x03] {
                        let Some(job) = writer_job.upgrade() else {
                            break;
                        };
                        let data =
                            match interrupt_shell_children(&job, pid, writer_svc_ctx.as_ref()) {
                                Ok(()) => b"^C\r\n".to_vec(),
                                Err(err) => format!("中断失败：{err}\r\n").into_bytes(),
                            };
                        let _ = writer_event_tx.send(TerminalEvent::Data { term_id, data });
                        continue;
                    }
                    let payload = if is_cmd {
                        normalize_crlf(&bytes)
                    } else {
                        bytes
                    };
                    if stdin.write_all(&payload).is_err() || stdin.flush().is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| format!("启动终端输入线程失败：{e}"))?;

        // Stdout & stderr reader threads (UTF-8-boundary-aware, ≤ 16 KiB).
        spawn_pipe_reader(
            format!("yq-term-out-{term_id}"),
            child_stdout,
            term_id,
            self.event_tx.clone(),
        )?;
        spawn_pipe_reader(
            format!("yq-term-err-{term_id}"),
            child_stderr,
            term_id,
            self.event_tx.clone(),
        )?;

        // Exit monitor thread.
        let exit_child = Arc::clone(&child_arc);
        let exit_closed = Arc::clone(&closed_by_us);
        let exit_tx = self.event_tx.clone();
        thread::Builder::new()
            .name(format!("yq-term-wait-{term_id}"))
            .spawn(move || {
                loop {
                    if exit_closed.load(Ordering::Acquire) {
                        break;
                    }
                    let status = {
                        let mut guard = exit_child.lock().unwrap_or_else(PoisonError::into_inner);
                        match guard.as_mut() {
                            Some(c) => match c.try_wait() {
                                Ok(Some(code)) => {
                                    guard.take();
                                    Some(code)
                                }
                                Ok(None) => None,
                                Err(()) => {
                                    guard.take();
                                    Some(-1)
                                }
                            },
                            None => break,
                        }
                    };
                    if let Some(exit_code) = status {
                        if !exit_closed.load(Ordering::Acquire) {
                            let _ = exit_tx.send(TerminalEvent::Exited { term_id, exit_code });
                        }
                        break;
                    }
                    thread::sleep(Duration::from_millis(40));
                }
            })
            .map_err(|e| format!("启动终端监控线程失败：{e}"))?;

        self.active = Some(ActiveShell {
            term_id,
            #[cfg(any(test, not(windows)))]
            pid,
            #[cfg(windows)]
            job: Some(job),
            stdin_tx: Some(stdin_tx),
            closed_by_us,
            child: child_arc,
        });
        Ok(shell_name)
    }

    pub fn write_input(&self, term_id: u32, data: Vec<u8>) {
        if let Some(active) = self.active.as_ref()
            && active.term_id == term_id
            && let Some(tx) = active.stdin_tx.as_ref()
        {
            let _ = tx.try_send(data);
        }
    }

    pub fn close(&mut self, term_id: u32) {
        if self.active.as_ref().is_some_and(|a| a.term_id == term_id) {
            self.active.take();
        }
    }

    pub fn close_all(&mut self) {
        self.active.take();
    }

    /// Handles incoming controlled-side terminal control frames.
    /// Returns `true` if `msg` was a terminal message handled here.
    pub async fn handle_control_message(
        &mut self,
        session: &Arc<ControlledSession>,
        msg: ControlMessage,
    ) -> bool {
        match msg {
            ControlMessage::TerminalOpen {
                term_id,
                cols,
                rows,
            } => {
                match self.open(session.granted(), term_id, cols, rows) {
                    Ok(shell) => {
                        let _ = session
                            .send_control(ControlMessage::TerminalOpened { term_id, shell })
                            .await;
                    }
                    Err(reason) => {
                        let _ = session
                            .send_control(ControlMessage::TerminalRefused { term_id, reason })
                            .await;
                    }
                }
                true
            }
            ControlMessage::TerminalData { term_id, data } => {
                self.write_input(term_id, data);
                true
            }
            ControlMessage::TerminalResize { .. } => true,
            ControlMessage::TerminalClose { term_id } => {
                self.close(term_id);
                true
            }
            _ => false,
        }
    }

    /// Forwards one [`TerminalEvent`] to the controller over the control stream.
    pub async fn forward_event(&mut self, session: &Arc<ControlledSession>, event: TerminalEvent) {
        match event {
            TerminalEvent::Data { term_id, data } => {
                for chunk in split_utf8_chunks(&data, TERMINAL_CHUNK_MAX) {
                    let _ = session
                        .send_control(ControlMessage::TerminalData {
                            term_id,
                            data: chunk.to_vec(),
                        })
                        .await;
                }
            }
            TerminalEvent::Exited { term_id, exit_code } => {
                if self.active.as_ref().is_some_and(|a| a.term_id == term_id) {
                    self.active.take();
                }
                let _ = session
                    .send_control(ControlMessage::TerminalExited { term_id, exit_code })
                    .await;
            }
        }
    }
}

impl Drop for ControlledTerminalHost {
    fn drop(&mut self) {
        self.close_all();
    }
}

fn spawn_pipe_reader<R: Read + Send + 'static>(
    name: String,
    mut reader: R,
    term_id: u32,
    tx: mpsc::UnboundedSender<TerminalEvent>,
) -> Result<(), String> {
    thread::Builder::new()
        .name(name)
        .spawn(move || {
            let mut buf = [0u8; READ_BUF_LEN];
            let mut pending: Vec<u8> = Vec::with_capacity(4);
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => {
                        if !pending.is_empty() {
                            let text = String::from_utf8_lossy(&pending).into_owned();
                            let _ = tx.send(TerminalEvent::Data {
                                term_id,
                                data: text.into_bytes(),
                            });
                            pending.clear();
                        }
                        break;
                    }
                    Ok(n) => {
                        let mut combined = Vec::with_capacity(pending.len() + n);
                        combined.extend_from_slice(&pending);
                        combined.extend_from_slice(&buf[..n]);
                        pending.clear();

                        let valid_prefix = split_valid_utf8_prefix(&combined, &mut pending);
                        if !valid_prefix.is_empty() {
                            let _ = tx.send(TerminalEvent::Data {
                                term_id,
                                data: valid_prefix,
                            });
                        }
                    }
                    Err(_) => break,
                }
            }
        })
        .map(|_| ())
        .map_err(|e| format!("启动终端输出读取线程失败：{e}"))
}

/// Splits `bytes` into slices each at most `max_bytes` bytes long without
/// slicing inside a multi-byte UTF-8 codepoint.
pub fn split_utf8_chunks(bytes: &[u8], max_bytes: usize) -> Vec<&[u8]> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let limit = max_bytes.max(4);
    let mut chunks = Vec::with_capacity(bytes.len().div_ceil(limit));
    let mut rest = bytes;
    while !rest.is_empty() {
        if rest.len() <= limit {
            chunks.push(rest);
            break;
        }
        let mut cut = limit;
        // Back up over any UTF-8 continuation bytes (`0b10xxxxxx`) so the next
        // slice begins on a UTF-8 codepoint boundary.
        while cut > 0 && limit - cut < 4 && (rest[cut] & 0xC0) == 0x80 {
            cut -= 1;
        }
        if cut == 0 || (rest[cut] & 0xC0) == 0x80 {
            cut = limit;
        }
        chunks.push(&rest[..cut]);
        rest = &rest[cut..];
    }
    chunks
}

/// Converts `bytes` into valid UTF-8 chunks, holding back up to 3 trailing
/// bytes of an incomplete multi-byte UTF-8 sequence in `remainder`.
fn split_valid_utf8_prefix(bytes: &[u8], remainder: &mut Vec<u8>) -> Vec<u8> {
    match std::str::from_utf8(bytes) {
        Ok(_) => bytes.to_vec(),
        Err(err) => {
            if err.error_len().is_none() {
                // Incomplete trailing UTF-8 sequence at the end of the buffer.
                let valid_up_to = err.valid_up_to();
                remainder.extend_from_slice(&bytes[valid_up_to..]);
                bytes[..valid_up_to].to_vec()
            } else {
                // Genuine invalid UTF-8 byte(s) (e.g. legacy non-UTF8 tool):
                // lossily convert while preserving any incomplete tail.
                let mut out = String::with_capacity(bytes.len());
                let mut rest = bytes;
                while !rest.is_empty() {
                    match std::str::from_utf8(rest) {
                        Ok(s) => {
                            out.push_str(s);
                            break;
                        }
                        Err(e) => {
                            let valid = e.valid_up_to();
                            if valid > 0 {
                                out.push_str(
                                    std::str::from_utf8(&rest[..valid]).unwrap_or_default(),
                                );
                            }
                            if let Some(bad_len) = e.error_len() {
                                out.push('\u{FFFD}');
                                rest = &rest[valid + bad_len..];
                            } else {
                                remainder.extend_from_slice(&rest[valid..]);
                                break;
                            }
                        }
                    }
                }
                out.into_bytes()
            }
        }
    }
}

fn normalize_crlf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 4);
    let mut prev_cr = false;
    for &b in bytes {
        if b == b'\n' && !prev_cr {
            out.push(b'\r');
        }
        out.push(b);
        prev_cr = b == b'\r';
    }
    out
}

fn spawn_service_user_shell(
    svc_ctx: &crate::service_ipc::ServiceAgentContext,
) -> Result<SpawnedShellIo, String> {
    #[cfg(test)]
    if svc_ctx.has_fake_probe() {
        let _ = svc_ctx.resolve_logged_in_user_profile()?;
    }

    #[cfg(windows)]
    {
        let spawned = yq_platform_windows::sysinfo::spawn_shell_as_console_user(
            svc_ctx.console_session_id,
            PS_UTF8_LOOP,
        )?;
        let pid = spawned.process.pid;
        Ok(SpawnedShellIo {
            process: ShellProcess::WinUser(spawned.process),
            pid,
            stdin: Box::new(spawned.stdin),
            stdout: Box::new(spawned.stdout),
            stderr: Box::new(spawned.stderr),
            shell_name: spawned.shell_name,
            is_cmd: spawned.is_cmd,
            init_script: None,
        })
    }
    #[cfg(not(windows))]
    {
        let _ = svc_ctx;
        Err(crate::service_ipc::SERVICE_LOCKED_REFUSAL_MSG.to_owned())
    }
}

fn spawn_portable_shell() -> Result<SpawnedShellIo, String> {
    let (mut child, shell_name, is_cmd, init_script) = spawn_platform_shell()?;
    let pid = child.id();
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "无法接管远程终端标准输入".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "无法接管远程终端标准输出".to_owned())?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| "无法接管远程终端标准错误".to_owned())?;
    Ok(SpawnedShellIo {
        process: ShellProcess::Std(child),
        pid,
        stdin: Box::new(stdin),
        stdout: Box::new(stdout),
        stderr: Box::new(stderr),
        shell_name,
        is_cmd,
        init_script,
    })
}

#[cfg(windows)]
fn spawn_platform_shell() -> Result<(Child, String, bool, Option<String>), String> {
    use std::os::windows::process::CommandExt;

    // Set UTF-8 encodings BEFORE reading lines from raw stdin via StreamReader;
    // `-Command -` would otherwise capture the host ANSI/GBK code page for its
    // stdin reader before any user script line can update `[Console]::InputEncoding`.
    let ps = Command::new("powershell.exe")
        .args(["-NoLogo", "-NoProfile", "-Command", PS_UTF8_LOOP])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    if let Ok(child) = ps {
        return Ok((child, "powershell".to_owned(), false, None));
    }

    let cmd = Command::new("cmd.exe")
        .args(["/Q", "/K", "chcp 65001 >nul"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("启动远程终端失败（PowerShell 与 cmd 均不可用）：{e}"))?;
    Ok((cmd, "cmd".to_owned(), true, None))
}

#[cfg(not(windows))]
fn spawn_platform_shell() -> Result<(Child, String, bool, Option<String>), String> {
    if let Ok(child) = Command::new("bash")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        return Ok((child, "bash".to_owned(), false, None));
    }
    let child = Command::new("sh")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("启动远程终端失败（bash 与 sh 均不可用）：{e}"))?;
    Ok((child, "sh".to_owned(), false, None))
}

// ===========================================================================
// Controller-side terminal state (128 KiB UTF-8 ring buffer + output_seq)
// ===========================================================================

/// Appends `chunk` to `buf`, truncating from the front on a valid UTF-8 char
/// boundary so `buf.len() <= max_bytes`. Return the number of UTF-16 code
/// units removed from the old text for Dart's String.substring.
pub fn append_terminal_output(buf: &mut String, chunk: &str, max_bytes: usize) -> usize {
    // Discard the prefix before appending. A full scrollback must not double
    // its capacity on the first byte past the cap. Never split UTF-8.
    if chunk.len() >= max_bytes {
        let removed = buf.encode_utf16().count();
        buf.clear();
        let start = chunk.ceil_char_boundary(chunk.len() - max_bytes);
        buf.reserve_exact(chunk.len() - start);
        buf.push_str(&chunk[start..]);
        return removed;
    }
    let cut = buf.len().saturating_sub(max_bytes - chunk.len());
    let cut = buf.ceil_char_boundary(cut);
    let removed = buf[..cut].encode_utf16().count();
    buf.drain(..cut);
    if buf.capacity() < buf.len() + chunk.len() {
        let target = max_bytes.min((buf.len() + chunk.len()).max(buf.capacity().saturating_mul(2)));
        buf.reserve_exact(target - buf.len());
    }
    buf.push_str(chunk);
    removed
}

/// Keep the only copy of the transcript in AppState. The session task owns
/// the id counter. Never republish an old 128 KiB buffer on every packet.
pub struct ControllerTerminalState {
    next_term_id: u32,
    state: Arc<AppState>,
}

impl ControllerTerminalState {
    pub fn new(state: Arc<AppState>) -> Self {
        Self {
            next_term_id: 1,
            state,
        }
    }

    pub fn begin_open(&mut self) -> u32 {
        let id = self.next_term_id;
        self.next_term_id = self.next_term_id.wrapping_add(1).max(1);
        let mut state = self.state.lock();
        let terminal = &mut state.session.terminal;
        *terminal = TerminalSnapshot {
            phase: "opening".to_owned(),
            term_id: id,
            output_seq: terminal.output_seq.wrapping_add(1),
            ..TerminalSnapshot::default()
        };
        id
    }

    pub fn active_term_id(&self) -> Option<u32> {
        let state = self.state.lock();
        let terminal = &state.session.terminal;
        (matches!(terminal.phase.as_str(), "opening" | "open") && terminal.term_id > 0)
            .then_some(terminal.term_id)
    }

    // Filter delayed messages before taking mutable access. Even a rejected
    // write through AppStateGuard::deref_mut would publish a full revision.
    fn update_active(&self, id: u32, f: impl FnOnce(&mut TerminalSnapshot)) {
        let mut s = self.state.lock();
        if id != 0
            && s.session.terminal.term_id == id
            && matches!(s.session.terminal.phase.as_str(), "open" | "opening")
        {
            f(&mut s.session.terminal);
        }
    }

    pub fn on_opened(&self, term_id: u32, shell: String) {
        self.update_active(term_id, |t| {
            t.phase = "open".to_owned();
            t.shell = shell;
            t.error.clear();
        });
    }

    pub fn on_refused(&self, term_id: u32, reason: String) {
        self.update_active(term_id, |t| {
            t.phase = "error".to_owned();
            t.error = reason;
        });
    }

    pub fn on_data(&self, term_id: u32, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let text = String::from_utf8_lossy(data);
        self.state.append_terminal(term_id, &text);
    }

    pub fn on_exited(&self, term_id: u32, exit_code: i32) {
        self.update_active(term_id, |t| {
            t.phase = "exited".to_owned();
            t.exit_code = exit_code;
        });
    }

    pub fn clear(&self) {
        let mut s = self.state.lock();
        let t = &mut s.session.terminal;
        t.output = Arc::default();
        t.output_seq = t.output_seq.wrapping_add(1);
    }

    pub fn close(&self) -> Option<u32> {
        let active = self.active_term_id();
        let mut s = self.state.lock();
        s.session.terminal.phase = "closed".to_owned();
        s.session.terminal.error.clear();
        active
    }

    pub fn set_error(&self, msg: String) {
        let mut s = self.state.lock();
        s.session.terminal.phase = "error".to_owned();
        s.session.terminal.error = msg;
    }

    pub fn reset(terminal: &mut TerminalSnapshot) {
        *terminal = TerminalSnapshot {
            output_seq: terminal.output_seq.wrapping_add(1),
            ..TerminalSnapshot::default()
        };
    }

    #[cfg(test)]
    fn snapshot(&self) -> TerminalSnapshot {
        self.state.lock().session.terminal.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_permission_checks_enforce_control_and_live_setting() {
        let dir = tempfile::tempdir().unwrap();
        // Default allow_terminal is true.
        assert_eq!(
            check_open_allowed(dir.path(), permission::VIEW),
            Err(REFUSE_READ_ONLY)
        );
        assert_eq!(check_open_allowed(dir.path(), permission::CONTROL), Ok(()));

        // Disabling in settings.json takes effect immediately without restart.
        SettingsStore::open(dir.path())
            .unwrap()
            .set_allow_terminal(false)
            .unwrap();
        assert_eq!(
            check_open_allowed(dir.path(), permission::CONTROL),
            Err(REFUSE_DISABLED)
        );
        // Read-only refusal still takes precedence.
        assert_eq!(
            check_open_allowed(dir.path(), permission::VIEW),
            Err(REFUSE_READ_ONLY)
        );
    }

    #[test]
    fn full_buffer_stays_bounded_and_late_output_cannot_reopen_a_closed_shell() {
        let state = Arc::new(AppState::default());
        let mut terminal = ControllerTerminalState::new(state.clone());
        let id = terminal.begin_open();
        terminal.on_opened(id, "test".into());
        terminal.on_data(id, &vec![b'x'; TERMINAL_BUFFER_MAX_BYTES]);
        let cap = state.lock().session.terminal.output.capacity();
        for _ in 0..100 {
            terminal.on_data(id, "测试".as_bytes());
        }
        assert_eq!(state.lock().session.terminal.output.capacity(), cap);
        assert_eq!(terminal.close(), Some(id));
        let revision = state.revision();
        terminal.on_data(id, b"late");
        terminal.on_opened(id, "stale".into());
        assert_eq!(state.revision(), revision);
        let id2 = terminal.begin_open();
        assert_ne!(id, id2);
        terminal.on_data(id, b"old");
        assert!(terminal.snapshot().output.is_empty());
        terminal.on_data(id2, b"current");
        assert_eq!(terminal.snapshot().output.as_str(), "current");
        terminal.clear();
        assert_eq!(state.lock().session.terminal.output.capacity(), 0);
    }

    #[test]
    fn controller_terminal_buffer_truncates_on_utf8_char_boundary() {
        let mut state = ControllerTerminalState::new(Arc::new(AppState::default()));
        let tid = state.begin_open();
        state.on_opened(tid, "powershell".to_owned());
        assert_eq!(state.snapshot().phase, "open");

        let seq_before = state.snapshot().output_seq;
        // Fill > 128 KiB with 3-byte Chinese + 4-byte emoji characters.
        let chunk = "你好世界🚀终端输出测试\n".repeat(400);
        for _ in 0..20 {
            state.on_data(tid, chunk.as_bytes());
        }
        let snap = state.snapshot();
        assert!(snap.output.len() <= TERMINAL_BUFFER_MAX_BYTES);
        assert!(snap.output.len() > TERMINAL_BUFFER_MAX_BYTES - 64);
        assert!(snap.output_seq >= seq_before + 20);
        assert!(snap.output.ends_with("终端输出测试\n"));

        let seq_clear = snap.output_seq;
        state.clear();
        assert!(state.snapshot().output.is_empty());
        assert_eq!(state.snapshot().output_seq, seq_clear + 1);
    }

    #[test]
    fn split_valid_utf8_prefix_holds_incomplete_multibyte_tail() {
        let full = "测试🎉完成".as_bytes();
        // Split right inside the 4-byte emoji.
        let cut = "测试".len() + 2;
        let mut rem = Vec::new();
        let first = split_valid_utf8_prefix(&full[..cut], &mut rem);
        assert_eq!(std::str::from_utf8(&first).unwrap(), "测试");
        assert_eq!(rem.len(), 2);

        let mut second_in = rem.clone();
        rem.clear();
        second_in.extend_from_slice(&full[cut..]);
        let second = split_valid_utf8_prefix(&second_in, &mut rem);
        assert!(rem.is_empty());
        assert_eq!(std::str::from_utf8(&second).unwrap(), "🎉完成");
    }

    #[test]
    fn split_utf8_chunks_preserves_multibyte_chinese_and_emoji_past_16kib() {
        // 3-byte Chinese + 4-byte Emoji repeated well past 2 * 16 KiB (> 36 KiB).
        let unit = "中文终端测试🚀边界校验";
        let payload = unit.repeat(1200);
        assert!(payload.len() > TERMINAL_CHUNK_MAX * 2);

        let chunks = split_utf8_chunks(payload.as_bytes(), TERMINAL_CHUNK_MAX);
        assert!(chunks.len() >= 3);

        let mut term = ControllerTerminalState::new(Arc::new(AppState::default()));
        let tid = term.begin_open();
        term.on_opened(tid, "powershell".to_owned());

        for chunk in &chunks {
            assert!(!chunk.is_empty());
            assert!(chunk.len() <= TERMINAL_CHUNK_MAX);
            assert!(
                std::str::from_utf8(chunk).is_ok(),
                "every chunk must be valid UTF-8 without splitting a codepoint"
            );
            term.on_data(tid, chunk);
        }

        let snap = term.snapshot();
        assert!(!snap.output.contains('\u{FFFD}'));
        assert_eq!(snap.output.as_str(), payload);
    }

    #[tokio::test]
    async fn controlled_terminal_executes_utf8_and_kills_process_tree_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let (mut host, mut rx) = ControlledTerminalHost::new(dir.path().to_path_buf());
        let shell = host.open(permission::CONTROL, 1, 120, 32).unwrap();
        assert!(!shell.is_empty());
        let pid = host.active_pid().expect("active shell must have PID");

        #[cfg(windows)]
        let echo_cmd = if shell == "powershell" {
            "Write-Output 'YQ_UTF8_你好_OK'\r\n"
        } else {
            "echo YQ_UTF8_你好_OK\r\n"
        };
        #[cfg(not(windows))]
        let echo_cmd = "echo YQ_UTF8_你好_OK\n";

        host.write_input(1, echo_cmd.as_bytes().to_vec());

        let mut collected = String::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        while !collected.contains("YQ_UTF8_你好_OK") && tokio::time::Instant::now() < deadline {
            if let Ok(Some(TerminalEvent::Data { data, .. })) =
                tokio::time::timeout(Duration::from_secs(2), rx.recv()).await
            {
                collected.push_str(&String::from_utf8_lossy(&data));
            }
        }
        assert!(
            collected.contains("YQ_UTF8_你好_OK"),
            "expected UTF-8 output, got: {collected:?}"
        );

        // Drop host and verify process is terminated with zero orphans.
        drop(host);

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let out = Command::new("tasklist")
                .args(["/FI", &format!("PID eq {pid}"), "/NH"])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(
                !text.contains(&pid.to_string()),
                "shell PID {pid} must not survive drop: {text}"
            );
        }
    }

    #[test]
    #[cfg(windows)]
    fn shell_job_nests_inside_an_existing_job() {
        use std::os::windows::process::CommandExt;
        let outer = KillOnCloseJob::new().unwrap();
        let shell = Command::new(system32_exe("cmd.exe"))
            .args(["/D", "/Q"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        outer.assign_child(&shell).unwrap();
        let pid = shell.id();
        let mut process = ShellProcess::Std(shell);
        let job = create_shell_job(&process, None).unwrap();
        assert_eq!(job_process_ids(&job).unwrap(), [pid]);
        assert_eq!(job_process_ids(&outer).unwrap(), [pid]);
        process.kill_and_wait();
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn ctrl_c_stops_nested_workers_and_keeps_the_shell_usable() {
        use windows::Win32::Foundation::WAIT_OBJECT_0;
        use windows::Win32::System::Threading::{
            OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
        };
        use windows::core::Owned;

        let dir = tempfile::tempdir().unwrap();
        let (mut host, mut events) = ControlledTerminalHost::new(dir.path().to_owned());
        host.open(permission::CONTROL, 1, 120, 32).unwrap();
        let shell = host.active_pid().unwrap();
        let job = host.active.as_ref().unwrap().job.as_ref().unwrap();
        // A bounded loopback command, with cmd.exe as an intermediate parent.
        host.write_input(1, b"cmd.exe /D /C ping.exe -n 25 127.0.0.1\r\n".to_vec());
        // PowerShell startup can create transient children. Wait for the
        // nested ping's first reply before pinning the command processes.
        tokio::time::timeout(Duration::from_secs(8), async {
            let mut out = String::new();
            while !out.to_ascii_uppercase().contains("TTL=") {
                let Some(TerminalEvent::Data { data, .. }) = events.recv().await else {
                    panic!("shell exited before the worker started: {out}");
                };
                out.push_str(&String::from_utf8_lossy(&data));
            }
        })
        .await
        .expect("wrapper and worker never started");
        let workers: Vec<_> = job_process_ids(job)
            .unwrap()
            .into_iter()
            .filter(|&pid| pid != shell)
            .map(|pid| {
                // SAFETY: pin the test processes across Ctrl+C so PID reuse
                // cannot produce a false positive.
                unsafe { Owned::new(OpenProcess(PROCESS_SYNCHRONIZE, false, pid).unwrap()) }
            })
            .collect();
        assert!(workers.len() >= 2, "expected the wrapper and nested worker");

        host.write_input(1, vec![0x03]);
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut out = String::new();
            while !out.contains("^C") {
                let Some(TerminalEvent::Data { data, .. }) = events.recv().await else {
                    panic!("shell exited during interrupt: {out}");
                };
                out.push_str(&String::from_utf8_lossy(&data));
            }
        })
        .await
        .expect("missing Ctrl+C acknowledgement");
        for worker in workers {
            // SAFETY: these are owned process handles opened for synchronization.
            assert_eq!(unsafe { WaitForSingleObject(*worker, 0) }, WAIT_OBJECT_0);
        }
        assert_eq!(job_process_ids(job).unwrap(), [shell]);
        host.write_input(1, b"echo YQ_AFTER_INTERRUPT\r\n".to_vec());
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut out = String::new();
            while !out.contains("YQ_AFTER_INTERRUPT") {
                let Some(TerminalEvent::Data { data, .. }) = events.recv().await else {
                    panic!("shell exited after interrupt: {out}");
                };
                out.push_str(&String::from_utf8_lossy(&data));
            }
        })
        .await
        .expect("shell did not resume after Ctrl+C");
    }

    #[test]
    fn service_agent_terminal_refuses_when_locked_or_without_user_token() {
        let dir = tempfile::tempdir().unwrap();
        let locked_ctx = crate::service_ipc::ServiceAgentContext::with_fake_probe(
            dir.path().to_path_buf(),
            || Err(crate::service_ipc::SERVICE_LOCKED_REFUSAL_MSG.to_owned()),
        );
        let (mut host, _rx) =
            ControlledTerminalHost::new_with_service(dir.path().to_path_buf(), Some(locked_ctx));
        let err = host.open(permission::CONTROL, 1, 120, 32).unwrap_err();
        assert_eq!(err, crate::service_ipc::SERVICE_LOCKED_REFUSAL_MSG);
        assert!(host.active_pid().is_none());

        // Real session_id = 0xFFFF_FFFF (no console session) must also fail closed
        // without ever falling back to a local SYSTEM shell.
        let no_session_ctx =
            crate::service_ipc::ServiceAgentContext::new(0xFFFF_FFFF, dir.path().to_path_buf());
        let (mut real_host, _rx2) = ControlledTerminalHost::new_with_service(
            dir.path().to_path_buf(),
            Some(no_session_ctx),
        );
        let err2 = real_host.open(permission::CONTROL, 2, 120, 32).unwrap_err();
        assert_eq!(err2, crate::service_ipc::SERVICE_LOCKED_REFUSAL_MSG);
        assert!(real_host.active_pid().is_none());
    }
}
