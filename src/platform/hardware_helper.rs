use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Serialize, de::DeserializeOwned};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::{Authorization::*, *};
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Pipes::*;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use super::{
    firmware::{Command, Reply, Worker},
    settings, wide,
};

const MAX_FRAME: usize = 8192;
const PIPE_ACCESS: u32 = FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE;

fn name(nonce: &str) -> io::Result<Vec<u16>> {
    if nonce.len() != 64 || !nonce.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(io::Error::other("Invalid OpenGCC session identifier"));
    }
    Ok(wide(&format!(r"\\.\pipe\OpenGCC.Hardware.v1.{nonce}")))
}

fn process_token() -> io::Result<OwnedHandle> {
    let mut handle = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn is_elevated() -> io::Result<bool> {
    let token = process_token()?;
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut bytes = 0;
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&raw mut elevation).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut bytes,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(elevation.TokenIsElevated != 0)
}

pub fn connect(process_id: u32, nonce: &str) -> io::Result<File> {
    let endpoint = name(nonce)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let handle = loop {
        let handle = unsafe {
            CreateFileW(
                endpoint.as_ptr(),
                PIPE_ACCESS,
                0,
                null(),
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            )
        };
        if handle != INVALID_HANDLE_VALUE {
            break handle;
        }
        let error = io::Error::last_os_error();
        if Instant::now() >= deadline {
            return Err(error);
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let pipe = unsafe { File::from_raw_handle(handle) };
    let mut server_pid = 0;
    if unsafe { GetNamedPipeServerProcessId(handle, &mut server_pid) } == 0
        || process_id != server_pid
    {
        return Err(io::Error::other(
            "OpenGCC hardware channel does not match the approved process",
        ));
    }
    Ok(pipe)
}

fn receive<T: DeserializeOwned>(pipe: &mut File) -> io::Result<T> {
    let mut header = [0; 4];
    pipe.read_exact(&mut header)?;
    let length = u32::from_le_bytes(header) as usize;
    if !(1..=MAX_FRAME).contains(&length) {
        return Err(io::Error::other("Invalid OpenGCC hardware message length"));
    }
    let mut body = vec![0; length];
    pipe.read_exact(&mut body)?;
    Ok(serde_json::from_slice(&body)?)
}

fn send<T: Serialize>(pipe: &mut File, data: &T) -> io::Result<()> {
    let body = serde_json::to_vec(data)?;
    if body.len() > MAX_FRAME {
        return Err(io::Error::other("OpenGCC hardware message is too long"));
    }
    pipe.write_all(&(body.len() as u32).to_le_bytes())?;
    pipe.write_all(&body)
}

pub fn call(pipe: &mut File, request: &Command) -> io::Result<Reply> {
    send(pipe, request)?;
    receive(pipe)
}

fn create(sid: &str, nonce: &str) -> io::Result<File> {
    let sddl = wide(&format!(
        "D:P(A;;GA;;;BA)(A;;0x{PIPE_ACCESS:08x};;;{sid})S:(ML;;NW;;;ME)"
    ));
    let endpoint = name(nonce)?;
    let mut descriptor = null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut descriptor,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let handle = unsafe {
        CreateNamedPipeW(
            endpoint.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_REJECT_REMOTE_CLIENTS,
            1,
            MAX_FRAME as u32,
            MAX_FRAME as u32,
            0,
            &attributes,
        )
    };
    let error = io::Error::last_os_error();
    unsafe { LocalFree(descriptor) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(error);
    }
    Ok(unsafe { File::from_raw_handle(handle) })
}

pub fn serve(sid: &str, nonce: &str) -> io::Result<()> {
    if !is_elevated()? {
        return Err(io::Error::other(
            "Administrator approval is required for the OpenGCC hardware helper",
        ));
    }
    if sid.len() > 184
        || !sid.starts_with("S-1-")
        || sid[4..].split('-').any(|part| part.parse::<u32>().is_err())
    {
        return Err(io::Error::other("Invalid OpenGCC user SID"));
    }
    settings::use_hardware_session();
    let mut pipe = create(sid, nonce)?;
    static CONNECTED: AtomicBool = AtomicBool::new(false);
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(20));
        if !CONNECTED.load(Ordering::Acquire) {
            std::process::exit(1);
        }
    });
    if unsafe { ConnectNamedPipe(pipe.as_raw_handle(), null_mut()) } == 0
        && unsafe { GetLastError() } != ERROR_PIPE_CONNECTED
    {
        return Err(io::Error::last_os_error());
    }
    CONNECTED.store(true, Ordering::Release);
    let mut worker = Worker::default();
    let mut closed = false;
    while let Ok(command) = receive::<Command>(&mut pipe) {
        if closed {
            break;
        }
        closed = matches!(command, Command::Quit);
        let reply = worker.run(command);
        if send(&mut pipe, &reply).is_err() {
            break;
        }
    }
    if !closed {
        worker.run(Command::Quit);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_channel_preserves_firmware_requests_and_replies() {
        let nonce = format!("{:064X}", std::process::id());
        let mut server = create("S-1-5-11", &nonce).unwrap();
        let task = std::thread::spawn(move || {
            let connected = unsafe { ConnectNamedPipe(server.as_raw_handle(), null_mut()) };
            assert!(connected != 0 || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED);
            assert!(matches!(
                receive::<Command>(&mut server).unwrap(),
                Command::Probe
            ));
            send(&mut server, &Reply::Done).unwrap();
        });
        let mut client = connect(std::process::id(), &nonce).unwrap();
        assert!(matches!(
            call(&mut client, &Command::Probe).unwrap(),
            Reply::Done
        ));
        task.join().unwrap();
        assert!(name("not-a-session").is_err());
        assert!(serde_json::from_str::<Command>(r#"{"System":"Read"}"#).is_err());
    }
}
