//! Framed, bounded native Combat push transport. No v7 messages, DLL loading,
//! packet parsing or automatic retry of a mutation. Closing owns session cleanup.
use super::toolkit::{ToolkitClient, ToolkitError};
use std::{
    io, ptr,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
    },
    Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_READ_DATA, FILE_WRITE_DATA, OPEN_EXISTING,
        ReadFile, WriteFile,
    },
    System::{
        IO::{CancelIoEx, GetOverlappedResultEx, OVERLAPPED},
        Pipes::{GetNamedPipeServerProcessId, PeekNamedPipe},
        Threading::CreateEventW,
    },
};

pub const MAX_FRAME: usize = 262_144;
const IPC_CANCEL_DRAIN_TIMEOUT_MS: u32 = 250;
static QUARANTINED_HOST: Mutex<Option<(u32, u64)>> = Mutex::new(None);

fn is_host_quarantined(identity: (u32, u64)) -> bool {
    QUARANTINED_HOST
        .lock()
        .is_ok_and(|guard| *guard == Some(identity))
}

fn quarantine_host(identity: (u32, u64)) {
    if let Ok(mut guard) = QUARANTINED_HOST.lock() {
        *guard = Some(identity);
    }
}

struct OwnedHandle(HANDLE);

impl OwnedHandle {
    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if self.0.is_null() || self.0 == INVALID_HANDLE_VALUE {
            return;
        }
        // SAFETY: every constructor transfers one checked, owned Win32 handle
        // into this non-cloneable wrapper and never closes it elsewhere.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

struct OverlappedPipeOperation {
    _event: OwnedHandle,
    overlapped: Box<OVERLAPPED>,
    buffer: Box<[u8]>,
}

impl OverlappedPipeOperation {
    fn with_buffer(buffer: Box<[u8]>) -> Result<Self, ToolkitError> {
        // SAFETY: this creates one unnamed manual-reset event owned by the
        // operation. No untrusted security attributes or name are supplied.
        let event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if event.is_null() {
            return Err(ToolkitError::Failed);
        }
        let event = OwnedHandle(event);
        let mut overlapped = Box::<OVERLAPPED>::default();
        overlapped.hEvent = event.raw();
        Ok(Self {
            _event: event,
            overlapped,
            buffer,
        })
    }

    fn quarantine(self, host_identity: (u32, u64)) {
        // A cancellation that did not reach a terminal state may still access
        // OVERLAPPED, its event, and the transfer buffer. Retain the allocation
        // and fail closed for this host session rather than freeing memory that
        // the kernel may still touch; a restarted game host receives a new identity.
        quarantine_host(host_identity);
        std::mem::forget(self);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlappedWaitError {
    Terminal,
    TimedOut,
    Undrained,
}

impl OverlappedWaitError {
    fn requires_quarantine(self) -> bool {
        matches!(self, Self::Undrained)
    }

    fn into_toolkit_error(self) -> ToolkitError {
        match self {
            Self::Terminal => ToolkitError::Failed,
            Self::TimedOut => ToolkitError::Timeout,
            Self::Undrained => ToolkitError::Unavailable,
        }
    }
}

fn remaining_timeout_ms(deadline: Instant) -> u32 {
    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
        return 0;
    };
    if remaining.is_zero() {
        return 0;
    }
    remaining.as_millis().max(1).min(u128::from(u32::MAX)) as u32
}

fn overlapped_status_is_terminal(error: &io::Error) -> bool {
    let code = error.raw_os_error().map(|value| value as u32);
    code == Some(ERROR_OPERATION_ABORTED)
        || !matches!(
            code,
            Some(ERROR_IO_PENDING) | Some(ERROR_IO_INCOMPLETE) | Some(WAIT_TIMEOUT)
        )
}

fn await_overlapped(
    pipe: HANDLE,
    operation: &mut OverlappedPipeOperation,
    deadline: Instant,
) -> Result<u32, OverlappedWaitError> {
    // Always probe completion first (0ms wait if the deadline already passed) so
    // an I/O that completed synchronously is never misreported as TimedOut.
    let timeout = remaining_timeout_ms(deadline);
    let mut transferred = 0_u32;
    // SAFETY: pipe, OVERLAPPED, event, and transfer buffer remain alive for
    // this wait on the exclusively owned handle.
    if unsafe {
        GetOverlappedResultEx(
            pipe,
            operation.overlapped.as_ref(),
            &mut transferred,
            timeout,
            0,
        )
    } != 0
    {
        return Ok(transferred);
    }
    let error = io::Error::last_os_error();
    if overlapped_status_is_terminal(&error) {
        return Err(OverlappedWaitError::Terminal);
    }

    // SAFETY: the OVERLAPPED belongs to this exact pipe operation and both stay
    // alive through the bounded terminal-drain attempt.
    unsafe {
        CancelIoEx(pipe, operation.overlapped.as_ref());
    }
    let mut transferred = 0_u32;
    // SAFETY: same lifetime proof as above; the additional deadline bounds the
    // cancellation drain independently of a stalled peer.
    if unsafe {
        GetOverlappedResultEx(
            pipe,
            operation.overlapped.as_ref(),
            &mut transferred,
            IPC_CANCEL_DRAIN_TIMEOUT_MS,
            0,
        )
    } != 0
    {
        // The kernel completed the transfer before cancellation took effect;
        // report the completed byte count so pipe framing stays in sync.
        return Ok(transferred);
    }
    let drain_error = io::Error::last_os_error();
    if overlapped_status_is_terminal(&drain_error) {
        return Err(OverlappedWaitError::TimedOut);
    }

    Err(OverlappedWaitError::Undrained)
}

fn overlapped_write_exact(
    pipe: HANDLE,
    host_identity: (u32, u64),
    bytes: &[u8],
    deadline: Instant,
) -> Result<(), ToolkitError> {
    let mut operation = OverlappedPipeOperation::with_buffer(bytes.to_vec().into_boxed_slice())?;
    // SAFETY: pipe is opened for overlapped writes and the boxed buffer plus
    // OVERLAPPED remain stable until completion or quarantine.
    let started = unsafe {
        WriteFile(
            pipe,
            operation.buffer.as_ptr(),
            operation.buffer.len() as u32,
            ptr::null_mut(),
            operation.overlapped.as_mut(),
        )
    };
    if started == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error().map(|code| code as u32) != Some(ERROR_IO_PENDING) {
            return Err(ToolkitError::Failed);
        }
    }
    // Even when WriteFile returns TRUE on an overlapped handle, only the
    // OVERLAPPED completion result is authoritative for the byte count.
    let transferred = match await_overlapped(pipe, &mut operation, deadline) {
        Ok(transferred) => transferred,
        Err(error) => {
            if error.requires_quarantine() {
                operation.quarantine(host_identity);
            }
            return Err(error.into_toolkit_error());
        }
    };
    if transferred != bytes.len() as u32 {
        return Err(ToolkitError::Failed);
    }
    Ok(())
}

fn overlapped_read_exact(
    pipe: HANDLE,
    host_identity: (u32, u64),
    byte_len: usize,
    deadline: Instant,
) -> Result<Box<[u8]>, ToolkitError> {
    let mut operation =
        OverlappedPipeOperation::with_buffer(vec![0_u8; byte_len].into_boxed_slice())?;
    // SAFETY: pipe is opened for overlapped reads and the boxed buffer plus
    // OVERLAPPED remain stable until completion or quarantine.
    let started = unsafe {
        ReadFile(
            pipe,
            operation.buffer.as_mut_ptr(),
            operation.buffer.len() as u32,
            ptr::null_mut(),
            operation.overlapped.as_mut(),
        )
    };
    if started == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error().map(|code| code as u32) != Some(ERROR_IO_PENDING) {
            return Err(ToolkitError::Failed);
        }
    }
    // ReadFile's synchronous return does not make lpNumberOfBytesRead reliable
    // for an overlapped handle; consume the same bounded completion path.
    let transferred = match await_overlapped(pipe, &mut operation, deadline) {
        Ok(transferred) => transferred,
        Err(error) => {
            if error.requires_quarantine() {
                operation.quarantine(host_identity);
            }
            return Err(error.into_toolkit_error());
        }
    };
    if transferred != byte_len as u32 {
        return Err(ToolkitError::Failed);
    }
    Ok(operation.buffer)
}

/// A presence handle, not a thread-owned mutex. Only native battle recording
/// participates; a HUD, inventory query or idle application never takes it.
#[cfg(feature = "desktop")]
type Marker = std::os::windows::io::OwnedHandle;

#[cfg(feature = "desktop")]
pub(crate) fn reserve_battle(pid: u32) -> io::Result<Option<(Marker, Marker)>> {
    let Some(battle) = reserve_marker("BattleCapture", pid)? else {
        return Ok(None);
    };
    // Only the winning plugin recording asks Calc to yield. Both handles
    // follow the producer, including failed starts and process termination.
    Ok(reserve_marker("DpsBattle", pid)?.map(|request| (request, battle)))
}

#[cfg(feature = "desktop")]
fn reserve_marker(kind: &str, pid: u32) -> io::Result<Option<Marker>> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle as Reservation};
    use windows_sys::Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GetLastError, SetLastError},
        System::Threading::{CreateMutexExW, SYNCHRONIZATION_SYNCHRONIZE},
    };

    let name: Vec<u16> = format!("Local\\NTE.{kind}.v1.{pid}\0")
        .encode_utf16()
        .collect();
    // SAFETY: terminated name, no inherited handle, no thread ownership.
    // Read the creation result before calling any other Win32 function.
    unsafe {
        SetLastError(0);
        let raw = CreateMutexExW(ptr::null(), name.as_ptr(), 0, SYNCHRONIZATION_SYNCHRONIZE);
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let existing = GetLastError() == ERROR_ALREADY_EXISTS;
        let handle = Reservation::from_raw_handle(raw);
        Ok((!existing).then_some(handle))
    }
}

fn pipe_name(pid: u32, created: u64) -> Vec<u16> {
    format!("\\\\.\\pipe\\nte.capture.v1.{pid}.{created}")
        .encode_utf16()
        .chain(Some(0))
        .collect()
}

// A non-recording Calc session can hold the single provider connection. Do
// not label that as a battle owner or discard the current report on a busy pipe.
#[cfg(feature = "desktop")]
pub(crate) fn connection_busy(pid: u32) -> bool {
    use windows_sys::Win32::{
        Foundation::{ERROR_PIPE_BUSY, ERROR_SEM_TIMEOUT, GetLastError},
        System::Pipes::WaitNamedPipeW,
    };
    let Some(created) = super::toolkit::creation_time(pid) else {
        return false;
    };
    let name = pipe_name(pid, created);
    // Available pipes return immediately. Give Calc a bounded window to drain
    // its automatic inventory lease; never disconnect a busy provider.
    const HANDOFF_MS: u32 = 1800;
    // SAFETY: read-only availability probe; NUL-terminated, timeout in ms.
    unsafe {
        WaitNamedPipeW(name.as_ptr(), HANDOFF_MS) == 0
            && matches!(GetLastError(), ERROR_PIPE_BUSY | ERROR_SEM_TIMEOUT)
    }
}

pub struct CapturePipe {
    handle: HANDLE,
    host_identity: (u32, u64),
    corrupted: AtomicBool,
}
impl Drop for CapturePipe {
    fn drop(&mut self) {
        // SAFETY: sole owned handle, every transfer completed or retained its
        // owned operation storage on cancellation failure before this close.
        unsafe {
            CloseHandle(self.handle);
        }
    }
}
impl CapturePipe {
    pub fn open(host: &ToolkitClient) -> Result<Self, ToolkitError> {
        let host_identity = host.process_identity();
        if is_host_quarantined(host_identity) {
            return Err(ToolkitError::Unavailable);
        }
        let (pid, created) = host_identity;
        let name = pipe_name(pid, created);
        // SAFETY: terminated name; the handle is exclusively owned, and all I/O uses
        // stable owned OVERLAPPED buffers with cancellation/drain in shared helpers.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                FILE_READ_DATA | FILE_WRITE_DATA,
                0,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(ToolkitError::Unavailable);
        }
        let pipe = Self {
            handle,
            host_identity,
            corrupted: AtomicBool::new(false),
        };
        let mut server = 0;
        // SAFETY: live pipe handle and valid DWORD output; bind to the inspected host.
        if unsafe { GetNamedPipeServerProcessId(handle, &mut server) } == 0 || server != pid {
            return Err(ToolkitError::InvalidProtocol);
        }
        Ok(pipe)
    }
    fn check_ready(&self) -> Result<(), ToolkitError> {
        if self.corrupted.load(Ordering::Acquire) || is_host_quarantined(self.host_identity) {
            return Err(ToolkitError::Unavailable);
        }
        Ok(())
    }
    pub fn send(
        &self,
        id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> Result<(), ToolkitError> {
        self.check_ready()?;
        let bytes = serde_json::to_vec(
            &serde_json::json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
        )
        .map_err(|_| ToolkitError::InvalidProtocol)?;
        if bytes.len() > 16384 {
            return Err(ToolkitError::TooLarge);
        }
        let mut frame = (bytes.len() as u32).to_le_bytes().to_vec();
        frame.extend(bytes);
        if let Err(error) = overlapped_write_exact(
            self.handle,
            self.host_identity,
            &frame,
            Instant::now() + Duration::from_secs(2),
        ) {
            self.corrupted.store(true, Ordering::Release);
            return Err(error);
        }
        Ok(())
    }
    fn available(&self) -> Result<usize, ToolkitError> {
        let mut n = 0;
        // SAFETY: live sole-reader pipe, valid DWORD output; no payload access here.
        if unsafe {
            PeekNamedPipe(
                self.handle,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                &mut n,
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(ToolkitError::Unavailable);
        }
        Ok(n as usize)
    }
    fn exact(
        &self,
        n: usize,
        deadline: Instant,
        stop: &AtomicBool,
    ) -> Result<Vec<u8>, ToolkitError> {
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            if stop.load(Ordering::Acquire) {
                return Err(ToolkitError::Cancelled);
            }
            if Instant::now() >= deadline {
                return Err(ToolkitError::Timeout);
            }
            let count = self.available()?.min(n - out.len());
            if count == 0 {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            let bytes = overlapped_read_exact(self.handle, self.host_identity, count, deadline)?;
            out.extend_from_slice(&bytes);
        }
        Ok(out)
    }
    pub fn read(&self, stop: &AtomicBool) -> Result<Option<Vec<u8>>, ToolkitError> {
        self.check_ready()?;
        if stop.load(Ordering::Acquire) {
            return Err(ToolkitError::Cancelled);
        }
        if self.available()? == 0 {
            return Ok(None);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        let header = match self.exact(4, deadline, stop) {
            Ok(header) => header,
            Err(error) => {
                self.corrupted.store(true, Ordering::Release);
                return Err(error);
            }
        };
        let size = u32::from_le_bytes(header.try_into().map_err(|_| {
            self.corrupted.store(true, Ordering::Release);
            ToolkitError::InvalidProtocol
        })?) as usize;
        if size == 0 || size > MAX_FRAME {
            self.corrupted.store(true, Ordering::Release);
            return Err(ToolkitError::TooLarge);
        }
        match self.exact(size, deadline, stop) {
            Ok(payload) => Ok(Some(payload)),
            Err(error) => {
                self.corrupted.store(true, Ordering::Release);
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapped_wait_errors_preserve_timeout_distinctly_from_failed() {
        assert_eq!(
            OverlappedWaitError::TimedOut.into_toolkit_error(),
            ToolkitError::Timeout
        );
        assert_eq!(
            OverlappedWaitError::Terminal.into_toolkit_error(),
            ToolkitError::Failed
        );
        assert_eq!(
            OverlappedWaitError::Undrained.into_toolkit_error(),
            ToolkitError::Unavailable
        );
        assert!(OverlappedWaitError::Undrained.requires_quarantine());
        assert!(!OverlappedWaitError::TimedOut.requires_quarantine());
    }

    #[test]
    fn host_quarantine_is_scoped_to_process_identity_so_restarts_recover() {
        let dead_host = (42_424, 9_999_001);
        let restarted_host = (42_424, 9_999_002);
        quarantine_host(dead_host);
        assert!(is_host_quarantined(dead_host));
        assert!(!is_host_quarantined(restarted_host));
        if let Ok(mut guard) = QUARANTINED_HOST.lock() {
            *guard = None;
        }
    }
}

#[cfg(all(test, feature = "desktop"))]
#[test]
#[ignore = "requires a Calc checkout and its Python environment"]
fn calc_and_dps_share_native_battle_reservation() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    let mut child = Command::new(std::env::var_os("NTE_CALC_LEASE_PYTHON").unwrap())
        .current_dir(std::env::var_os("NTE_CALC_LEASE_WORKTREE").unwrap())
        .args([
            "-B",
            "-u",
            "-c",
            r#"
from src.integrations.game_runtime import native_capture_process as game
import os
game.native_game_pid = os.getpid
with game.reserve_native_battle():
    print(os.getpid())
    input()
print('released')
input()
try:
    with game.reserve_native_battle():
        raise AssertionError('Calc stole DPS recording')
except game.NativeBattleInUse:
    assert game.dps_battle_requested(os.getpid())
    assert not game.dps_battle_requested(os.getpid()+1)
    print('blocked')
input()
with game.reserve_native_battle():
    assert not game.dps_battle_requested(os.getpid())
    print('recovered')
"#,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // The Windows venv launcher PID may differ from the interpreter owning the reservation.
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut input = child.stdin.take().unwrap();
    let pid: u32 = output.next().unwrap().unwrap().parse().unwrap();
    assert!(reserve_battle(pid).unwrap().is_none());
    assert!(reserve_battle(pid + 1).unwrap().is_some());
    writeln!(input).unwrap();
    assert_eq!(output.next().unwrap().unwrap(), "released");
    let ours = reserve_battle(pid).unwrap().unwrap();
    writeln!(input).unwrap();
    assert_eq!(output.next().unwrap().unwrap(), "blocked");
    drop(ours);
    writeln!(input).unwrap();
    assert_eq!(output.next().unwrap().unwrap(), "recovered");
    assert!(child.wait().unwrap().success());
}
