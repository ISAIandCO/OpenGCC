use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::{Authorization::*, *};
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::{IO::*, Pipes::*, RemoteDesktop::*, Services::*, Threading::*};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    PostMessageW, WTS_CONSOLE_CONNECT, WTS_CONSOLE_DISCONNECT, WTS_REMOTE_CONNECT,
    WTS_REMOTE_DISCONNECT, WTS_SESSION_LOGOFF, WTS_SESSION_LOGON,
};
use windows_sys::core::{PCWSTR, w};

use super::{
    WM_ACPI_KEY,
    firmware::{Command, Reply, Worker},
    hotkeys, settings,
};

const SERVICE: PCWSTR = w!("OpenGCCHardware");
const LEGACY_MUTEX: PCWSTR = w!("Local\\OpenGCC.ControlPanel");
static HOLDING_LEGACY_MUTEX: AtomicBool = AtomicBool::new(false);
const ENDPOINT: PCWSTR = w!(r"\\.\pipe\OpenGCC.Hardware.v3");
const MAX_FRAME: usize = 8192;
// CreateFileW also needs read-attributes access when opening the client end.
const PIPE_ACCESS: u32 = FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
static STOP: AtomicBool = AtomicBool::new(false);

#[derive(Serialize, Deserialize)]
enum Packet {
    Reply(Reply),
    Key(u8, u8),
}

fn frame(data: &impl Serialize) -> io::Result<Vec<u8>> {
    let body = serde_json::to_vec(data)?;
    if !(1..=MAX_FRAME).contains(&body.len()) {
        return Err(io::Error::other("Invalid hardware frame size"));
    }
    let mut buffer = Vec::with_capacity(body.len() + 4);
    buffer.extend_from_slice(&(body.len() as u32).to_le_bytes());
    buffer.extend_from_slice(&body);
    Ok(buffer)
}

fn receive(pipe: &File, interrupt: &OwnedHandle) -> io::Result<Packet> {
    let read = |mut buffer: &mut [u8]| -> io::Result<()> {
        while !buffer.is_empty() {
            let n = operation(pipe, interrupt, INFINITE, |op| unsafe {
                ReadFile(
                    pipe.as_raw_handle(),
                    buffer.as_mut_ptr(),
                    buffer.len() as u32,
                    null_mut(),
                    op,
                )
            })? as usize;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            buffer = &mut buffer[n..];
        }
        Ok(())
    };
    let mut size = [0; 4];
    read(&mut size)?;
    let size = u32::from_le_bytes(size) as usize;
    if !(1..=MAX_FRAME).contains(&size) {
        return Err(io::Error::other("Invalid hardware reply size"));
    }
    let mut bytes = vec![0; size];
    read(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn sid(token: OwnedHandle) -> io::Result<String> {
    let mut size = 0;
    unsafe {
        GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut size);
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut data = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            data.as_mut_ptr().cast(),
            size,
            &mut size,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let user = &*data.as_ptr().cast::<TOKEN_USER>();
        let mut value = null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut value) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut n = 0;
        while *value.add(n) != 0 {
            n += 1;
        }
        let result = String::from_utf16_lossy(std::slice::from_raw_parts(value, n));
        LocalFree(value.cast());
        Ok(result)
    }
}

pub fn current_sid() -> io::Result<String> {
    let mut token = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    sid(unsafe { OwnedHandle::from_raw_handle(token) })
}

pub fn available() -> bool {
    service_pid().is_ok()
}

fn service_pid() -> io::Result<u32> {
    unsafe {
        let manager = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        if manager.is_null() {
            return Err(io::Error::last_os_error());
        }
        let service = OpenServiceW(manager, SERVICE, SERVICE_QUERY_STATUS);
        let err = io::Error::last_os_error();
        CloseServiceHandle(manager);
        if service.is_null() {
            return Err(err);
        }
        let mut status: SERVICE_STATUS_PROCESS = std::mem::zeroed();
        let mut needed = 0;
        let ok = QueryServiceStatusEx(
            service,
            SC_STATUS_PROCESS_INFO,
            (&raw mut status).cast(),
            size_of_val(&status) as u32,
            &mut needed,
        );
        let err = io::Error::last_os_error();
        CloseServiceHandle(service);
        if ok == 0 {
            return Err(err);
        }
        if status.dwCurrentState != SERVICE_RUNNING || status.dwProcessId == 0 {
            return Err(io::Error::other("OpenGCC hardware service is stopped"));
        }
        Ok(status.dwProcessId)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u8,
    sequence: u64,
    command: Command,
}

fn decode_request(bytes: &[u8], expected: u64) -> io::Result<Command> {
    if bytes.len() > MAX_FRAME {
        return Err(io::Error::other("Oversized hardware frame"));
    }
    let packet: Request = serde_json::from_slice(bytes)?;
    if packet.version != 3
        || packet.sequence != expected
        || (expected == 1 && !matches!(packet.command, Command::Probe))
    {
        return Err(io::Error::other(
            "Incompatible or duplicate hardware command",
        ));
    }
    Ok(packet.command)
}

pub struct Client {
    sequence: u64,
    pipe: File,
    _legacy_mutex: OwnedHandle,
    replies: Receiver<Reply>,
    interrupt: Arc<OwnedHandle>,
    reader: Option<JoinHandle<()>>,
}

pub fn legacy_controller_active() -> io::Result<bool> {
    if HOLDING_LEGACY_MUTEX.load(Ordering::Acquire) {
        return Ok(false);
    }
    let handle = unsafe { OpenMutexW(SYNCHRONIZE, 0, LEGACY_MUTEX) };
    if handle.is_null() {
        let error = io::Error::last_os_error();
        return match error.raw_os_error().map(|v| v as u32) {
            Some(ERROR_FILE_NOT_FOUND) => Ok(false),
            Some(ERROR_ACCESS_DENIED) => Ok(true),
            _ => Err(error),
        };
    }
    drop(unsafe { OwnedHandle::from_raw_handle(handle) });
    Ok(true)
}

impl Client {
    pub fn connect(window: usize) -> io::Result<Self> {
        let pid = service_pid()?;
        // Older backends use existence of this session mutex to decide who owns the hardware.
        let legacy = unsafe { CreateMutexW(null(), 0, LEGACY_MUTEX) };
        let already_running = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        if legacy.is_null() {
            return Err(io::Error::last_os_error());
        }
        let legacy_mutex = unsafe { OwnedHandle::from_raw_handle(legacy) };
        if already_running {
            return Err(io::Error::other(
                "Another OpenGCC hardware backend is running",
            ));
        }
        Self::open(window, pid, ENDPOINT, legacy_mutex)
    }

    fn open(
        window: usize,
        pid: u32,
        endpoint: PCWSTR,
        legacy_mutex: OwnedHandle,
    ) -> io::Result<Self> {
        let handle = unsafe {
            CreateFileW(
                endpoint,
                PIPE_ACCESS,
                0,
                null(),
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION | FILE_FLAG_OVERLAPPED,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let pipe = unsafe { File::from_raw_handle(handle) };
        let mut server_pid = 0;
        if unsafe { GetNamedPipeServerProcessId(handle, &mut server_pid) } == 0 || server_pid != pid
        {
            return Err(io::Error::other("Invalid hardware service identity"));
        }
        let input = pipe.try_clone()?;
        let interrupt = Arc::new(event()?);
        let end = interrupt.clone();
        let (send, replies) = mpsc::sync_channel(1);
        let reader = std::thread::spawn(move || {
            loop {
                match receive(&input, &end) {
                    Ok(Packet::Reply(reply)) => {
                        if send.try_send(reply).is_err() {
                            break;
                        }
                    }
                    Ok(Packet::Key(code @ (202 | 204 | 246), state)) => unsafe {
                        PostMessageW(window as HWND, WM_ACPI_KEY, code.into(), state.into());
                    },
                    _ => break,
                }
            }
            if unsafe { WaitForSingleObject(end.as_raw_handle(), 0) } != WAIT_OBJECT_0 {
                unsafe {
                    PostMessageW(window as HWND, super::WM_SERVICE_LOST, 0, 0);
                }
            }
        });
        HOLDING_LEGACY_MUTEX.store(true, Ordering::Release);
        Ok(Self {
            pipe,
            sequence: 0,
            _legacy_mutex: legacy_mutex,
            replies,
            interrupt,
            reader: Some(reader),
        })
    }

    pub fn call(&mut self, command: &Command) -> io::Result<Reply> {
        // The entire command is one pipe message, so a client cannot reserve the worker with a partial frame.
        self.sequence += 1;
        let bytes = serde_json::to_vec(
            &serde_json::json!({"version":3,"sequence":self.sequence,"command":command}),
        )?;
        if bytes.len() > MAX_FRAME {
            return Err(io::Error::other("Hardware command too long"));
        }
        write_message(&self.pipe, &self.interrupt, &bytes)?;
        self.replies
            .recv_timeout(Duration::from_secs(42))
            .map_err(io::Error::other)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        HOLDING_LEGACY_MUTEX.store(false, Ordering::Release);
        unsafe {
            SetEvent(self.interrupt.as_raw_handle());
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn event() -> io::Result<OwnedHandle> {
    let value = unsafe { CreateEventW(null(), 1, 0, null()) };
    if value.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(value) })
}

fn create(endpoint: PCWSTR, client_sid: &str) -> io::Result<File> {
    let sddl = super::wide(&format!(
        "D:P(A;;GA;;;SY)(A;;0x{PIPE_ACCESS:08x};;;{client_sid})S:(ML;;NW;;;ME)"
    ));
    let mut descriptor = null_mut();
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut descriptor,
            null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let handle = CreateNamedPipeW(
            endpoint,
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            (MAX_FRAME + 4) as u32,
            MAX_FRAME as u32,
            0,
            &attributes,
        );
        let err = io::Error::last_os_error();
        LocalFree(descriptor);
        if handle == INVALID_HANDLE_VALUE {
            return Err(err);
        }
        Ok(File::from_raw_handle(handle))
    }
}

// Buffers and OVERLAPPED stay alive until the operation completes, including cancellation.
fn operation(
    pipe: &File,
    interrupt: &OwnedHandle,
    timeout: u32,
    start: impl FnOnce(*mut OVERLAPPED) -> BOOL,
) -> io::Result<u32> {
    let signal = event()?;
    let mut pending: OVERLAPPED = unsafe { std::mem::zeroed() };
    pending.hEvent = signal.as_raw_handle();
    let raw = pipe.as_raw_handle();
    let mut bytes = 0;
    unsafe {
        if start(&raw mut pending) == 0 {
            let code = GetLastError();
            if code == ERROR_PIPE_CONNECTED {
                return Ok(0);
            }
            if code != ERROR_IO_PENDING {
                return Err(io::Error::from_raw_os_error(code as i32));
            }
            let handles = [interrupt.as_raw_handle(), signal.as_raw_handle()];
            if WaitForMultipleObjects(2, handles.as_ptr(), 0, timeout) != WAIT_OBJECT_0 + 1 {
                CancelIoEx(raw, &pending);
                GetOverlappedResult(raw, &pending, &mut bytes, 1);
                return Err(io::Error::other("Hardware channel interrupted"));
            }
        }
        if GetOverlappedResult(raw, &pending, &mut bytes, 1) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(bytes)
}

fn deliver(pipe: &File, interrupt: &OwnedHandle, packet: Packet) -> io::Result<()> {
    write_message(pipe, interrupt, &frame(&packet)?)
}

fn write_message(pipe: &File, interrupt: &OwnedHandle, bytes: &[u8]) -> io::Result<()> {
    let sent = operation(pipe, interrupt, 2000, |pending| unsafe {
        WriteFile(
            pipe.as_raw_handle(),
            bytes.as_ptr(),
            bytes.len() as u32,
            null_mut(),
            pending,
        )
    })?;
    if sent as usize != bytes.len() {
        return Err(io::Error::other("Incomplete hardware reply"));
    }
    Ok(())
}

fn sole_active(sessions: &[WTS_SESSION_INFOW]) -> Option<u32> {
    let mut active = sessions
        .iter()
        .filter(|s| s.SessionId != 0 && s.State == WTSActive);
    let id = active.next()?.SessionId;
    active.next().is_none().then_some(id)
}

fn session(pipe: &File) -> io::Result<u32> {
    let mut id = 0;
    if unsafe { GetNamedPipeClientSessionId(pipe.as_raw_handle(), &mut id) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut list = null_mut();
    let mut count = 0;
    if unsafe { WTSEnumerateSessionsW(WTS_CURRENT_SERVER_HANDLE, 0, 1, &mut list, &mut count) } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let active = if list.is_null() {
        None
    } else {
        let active = sole_active(unsafe { std::slice::from_raw_parts(list, count as usize) });
        unsafe { WTSFreeMemory(list.cast()) };
        active
    };
    active.filter(|&active_id| active_id == id).ok_or_else(|| {
        io::Error::other("Hardware control requires the sole active Windows desktop")
    })
}

fn desktop_user(pipe: &File, session_id: u32) -> io::Result<()> {
    let mut logged_in = null_mut();
    let mut caller = null_mut();
    unsafe {
        if WTSQueryUserToken(session_id, &mut logged_in) == 0 {
            return Err(io::Error::last_os_error());
        }
        let logged_in = OwnedHandle::from_raw_handle(logged_in);
        if ImpersonateNamedPipeClient(pipe.as_raw_handle()) == 0 {
            return Err(io::Error::last_os_error());
        }
        let ok = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut caller);
        let err = io::Error::last_os_error();
        if RevertToSelf() == 0 {
            std::process::abort();
        }
        if ok == 0 {
            return Err(err);
        }
        if sid(OwnedHandle::from_raw_handle(caller))? != sid(logged_in)? {
            return Err(io::Error::other(
                "Only the signed-in desktop user can control the hardware",
            ));
        }
    }
    Ok(())
}

fn conversation(pipe: &File, interrupt: &OwnedHandle, worker: &mut Worker) -> io::Result<()> {
    session(pipe)?;
    let mut buffer = [0u8; MAX_FRAME];
    let mut events = None;
    let mut sequence = 1;
    let mut deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let read_timeout = deadline
            .saturating_duration_since(std::time::Instant::now())
            .as_millis() as u32;
        if read_timeout == 0 {
            return Err(io::Error::other("Desktop lease expired"));
        }
        let size = operation(pipe, interrupt, read_timeout, |pending| unsafe {
            ReadFile(
                pipe.as_raw_handle(),
                buffer.as_mut_ptr(),
                MAX_FRAME as u32,
                null_mut(),
                pending,
            )
        })?;
        desktop_user(pipe, session(pipe)?)?;
        let command = decode_request(&buffer[..size as usize], sequence)?;
        if std::time::Instant::now() >= deadline {
            return Err(io::Error::other("Desktop lease expired"));
        }
        if matches!(command, Command::Probe | Command::Heartbeat) {
            deadline = std::time::Instant::now() + Duration::from_secs(60);
        }
        sequence += 1;
        let done = matches!(command, Command::Quit);
        let reply = worker.run(command);
        if let Reply::Machine {
            connected, profile, ..
        } = &reply
        {
            // Join the previous WMI subscription before sharing this pipe with another session.
            drop(events.take());
            if let (true, Some(profile)) = (*connected, *profile) {
                let output = pipe.try_clone()?;
                let wake = interrupt.try_clone()?;
                events = Some(hotkeys::subscribe(profile, move |code, state| {
                    session(&output)
                        .and_then(|_| deliver(&output, &wake, Packet::Key(code, state)))
                        .is_ok()
                }));
            }
        }
        deliver(pipe, interrupt, Packet::Reply(reply))?;
        if done {
            // DisconnectNamedPipe discards unread replies. Wait for the client's close or acknowledgement.
            let _ = operation(pipe, interrupt, 2000, |pending| unsafe {
                ReadFile(
                    pipe.as_raw_handle(),
                    buffer.as_mut_ptr(),
                    MAX_FRAME as u32,
                    null_mut(),
                    pending,
                )
            });
            return Ok(());
        }
    }
}

unsafe extern "system" fn control(
    code: u32,
    kind: u32,
    _: *mut std::ffi::c_void,
    wake: *mut std::ffi::c_void,
) -> u32 {
    match code {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            STOP.store(true, Ordering::Release);
        }
        SERVICE_CONTROL_SESSIONCHANGE
            if matches!(
                kind,
                WTS_CONSOLE_CONNECT
                    | WTS_CONSOLE_DISCONNECT
                    | WTS_REMOTE_CONNECT
                    | WTS_REMOTE_DISCONNECT
                    | WTS_SESSION_LOGON
                    | WTS_SESSION_LOGOFF
            ) => {}
        SERVICE_CONTROL_POWEREVENT if matches!(kind, 4 | 7 | 18) => {}
        SERVICE_CONTROL_INTERROGATE
        | SERVICE_CONTROL_SESSIONCHANGE
        | SERVICE_CONTROL_POWEREVENT => return NO_ERROR,
        _ => return ERROR_CALL_NOT_IMPLEMENTED,
    }
    unsafe {
        SetEvent(wake);
    }
    NO_ERROR
}

fn status(handle: SERVICE_STATUS_HANDLE, state: u32, result: u32) {
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP
                | SERVICE_ACCEPT_SHUTDOWN
                | SERVICE_ACCEPT_SESSIONCHANGE
                | SERVICE_ACCEPT_POWEREVENT
        } else {
            0
        },
        dwWin32ExitCode: result,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: 0,
    };
    unsafe {
        SetServiceStatus(handle, &status);
    }
}

fn serve(handle: SERVICE_STATUS_HANDLE, interrupt: &OwnedHandle) -> io::Result<()> {
    let pipe = create(ENDPOINT, "IU")?;
    settings::use_hardware_session();
    let mut worker = Worker::default();
    if settings::read_num("FanRestorePending") == Some(1)
        || !matches!(
            super::recovery::current(),
            Ok(super::recovery::State::Clear)
        )
    {
        worker.run(Command::Probe);
        worker.run(Command::Safe);
    }
    status(handle, SERVICE_RUNNING, 0);
    loop {
        unsafe {
            ResetEvent(interrupt.as_raw_handle());
        }
        if STOP.load(Ordering::Acquire) {
            break;
        }
        let accepted = operation(&pipe, interrupt, INFINITE, |pending| unsafe {
            ConnectNamedPipe(pipe.as_raw_handle(), pending)
        });
        if accepted.is_ok() {
            if conversation(&pipe, interrupt, &mut worker).is_err() {
                worker.run(Command::Quit);
            }
            worker = Worker::default();
            settings::write_num("HardwareControl", 0)?;
        } else if unsafe { WaitForSingleObject(interrupt.as_raw_handle(), 0) } != WAIT_OBJECT_0 {
            accepted?;
        }
        unsafe {
            DisconnectNamedPipe(pipe.as_raw_handle());
        }
    }
    Ok(())
}

unsafe extern "system" fn service_main(_: u32, _: *mut *mut u16) {
    let Ok(interrupt) = event() else { return };
    let handle =
        unsafe { RegisterServiceCtrlHandlerExW(SERVICE, Some(control), interrupt.as_raw_handle()) };
    if handle.is_null() {
        return;
    }
    status(handle, SERVICE_START_PENDING, 0);
    let result = serve(handle, &interrupt);
    status(
        handle,
        SERVICE_STOPPED,
        result.map_or_else(|e| e.raw_os_error().unwrap_or(1) as u32, |()| 0),
    );
}

pub fn dispatch() -> io::Result<()> {
    let entries = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: SERVICE.cast_mut(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: null_mut(),
            lpServiceProc: None,
        },
    ];
    if unsafe { StartServiceCtrlDispatcherW(entries.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_one_active_interactive_session_is_eligible() {
        let row = |id, state| WTS_SESSION_INFOW {
            SessionId: id,
            pWinStationName: null_mut(),
            State: state,
        };
        let service = row(0, WTSActive);
        let console = row(2, WTSDisconnected);
        let desktop = row(1, WTSActive);
        assert_eq!(sole_active(&[service, console, desktop]), Some(1));
        assert_eq!(sole_active(&[console, service]), None);
        assert_eq!(sole_active(&[desktop, row(2, WTSActive)]), None);
    }

    #[test]
    #[ignore = "requires installed service, active SE4 desktop and an idle hardware channel"]
    fn installed_service_reads_live_sensors_as_desktop_user() {
        let mut client = Client::connect(0).unwrap();
        assert!(matches!(
            client.call(&Command::Probe).unwrap(),
            Reply::Machine {
                profile: Some(crate::model::FirmwareProfile::Se4Fb0f),
                connected: true,
                writable: true,
                ..
            }
        ));
        let Reply::Telemetry(sample) = client.call(&Command::Sample).unwrap() else {
            panic!("Missing telemetry reply")
        };
        assert!(sample.cpu.is_some() && sample.rpm1.is_some() && sample.rpm2.is_some());
        println!(
            "CPU {:?} C, GPU {:?} C, fans {:?}/{:?} RPM",
            sample.cpu, sample.gpu, sample.rpm1, sample.rpm2
        );
    }

    #[test]
    #[ignore = "requires idle SE4 v3 service and a previously saved curve"]
    fn installed_service_matches_saved_table_without_writes() {
        let expected = super::super::firmware::saved_curve().expect("No saved curve");
        let mut client = Client::connect(0).unwrap();
        assert!(matches!(
            client.call(&Command::Probe).unwrap(),
            Reply::Machine {
                profile: Some(crate::model::FirmwareProfile::Se4Fb0f),
                connected: true,
                writable: true,
                ..
            }
        ));
        let Reply::Curve(live) = client.call(&Command::Curve).unwrap() else {
            panic!("Curve read failed")
        };
        assert!(live == expected, "One or more EC slots changed");
        assert!(matches!(client.call(&Command::Quit).unwrap(), Reply::Quit));
        println!("Verified all 15 live EC pairs against the saved profile.");
    }

    #[test]
    fn stale_duplicate_or_wrong_protocol_fails_before_dispatch() {
        let bytes = br#"{"version":3,"sequence":1,"command":"Probe"}"#;
        assert!(decode_request(bytes, 1).is_ok());
        assert!(decode_request(bytes, 2).is_err());
        assert!(decode_request(br#"{"version":2,"sequence":1,"command":"Probe"}"#, 1).is_err());
        assert!(
            decode_request(br#"{"version":3,"sequence":1,"command":{"Boost":true}}"#, 1).is_err()
        );
        assert!(decode_request(&[0; MAX_FRAME + 1], 1).is_err());
    }

    #[test]
    fn local_message_pipe_preserves_typed_request_and_reply() {
        let name = super::super::wide(&format!(r"\\.\pipe\OpenGCC.test.{}", std::process::id()));
        let server = create(name.as_ptr(), &current_sid().unwrap()).unwrap();
        let worker = std::thread::spawn(move || {
            let wake = event().unwrap();
            operation(&server, &wake, 5000, |op| unsafe {
                ConnectNamedPipe(server.as_raw_handle(), op)
            })
            .unwrap();
            let mut data = [0; MAX_FRAME];
            let size = operation(&server, &wake, 5000, |op| unsafe {
                ReadFile(
                    server.as_raw_handle(),
                    data.as_mut_ptr(),
                    MAX_FRAME as u32,
                    null_mut(),
                    op,
                )
            })
            .unwrap();
            assert!(matches!(
                decode_request(&data[..size as usize], 1).unwrap(),
                Command::Probe
            ));
            deliver(&server, &wake, Packet::Key(204, 1)).unwrap();
            deliver(&server, &wake, Packet::Reply(Reply::Done)).unwrap();
            // The client must consume both messages before the server instance closes.
            operation(&server, &wake, 5000, |op| unsafe {
                ReadFile(
                    server.as_raw_handle(),
                    data.as_mut_ptr(),
                    MAX_FRAME as u32,
                    null_mut(),
                    op,
                )
            })
            .unwrap();
        });
        let mut client =
            Client::open(0, std::process::id(), name.as_ptr(), event().unwrap()).unwrap();
        assert!(matches!(client.call(&Command::Probe).unwrap(), Reply::Done));
        write_message(&client.pipe, &client.interrupt, b"done").unwrap();
        worker.join().unwrap();
        assert!(serde_json::from_str::<Command>(r#"{"System":"Read"}"#).is_err());
    }
}
