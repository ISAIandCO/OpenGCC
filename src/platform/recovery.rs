//! Service-owned state. No paths or recovery values are accepted from IPC.
use super::{firmware::Mode, settings};
use crate::model::Curve;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};

const CONTRACT: &str = "OpenGCC/3 RX5MSE FB0F EC3.11";
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum State {
    Clear,
    Changing { before: Mode, requested: Mode },
    Editing { baseline: Curve, draft: Curve },
    Owned(Mode),
    Restoring,
}

fn path() -> io::Result<PathBuf> {
    if !settings::hardware_session() {
        return Err(io::Error::other("Recovery requires the service"));
    }
    let exe = std::env::current_exe()?;
    Ok(exe.with_file_name("cooling-v3.json"))
}

fn checksum(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

fn encode(state: State) -> io::Result<Vec<u8>> {
    let body = serde_json::to_string(&(CONTRACT, state))?;
    Ok(serde_json::to_vec(&(checksum(body.as_bytes()), body))?)
}

fn decode(bytes: &[u8]) -> io::Result<State> {
    let (crc, body): (u32, String) = serde_json::from_slice(bytes)?;
    let (contract, state): (String, State) = serde_json::from_str(&body)?;
    if checksum(body.as_bytes()) != crc || contract != CONTRACT {
        return Err(io::Error::other(
            "Cooling journal damaged or incompatible. Verify Normal before service repair.",
        ));
    }
    Ok(state)
}

fn load(path: &Path) -> io::Result<State> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(State::Clear),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes)?;
    if bytes.len() > 4096 {
        return Err(io::Error::other("Oversized cooling journal"));
    }
    decode(&bytes)
}

fn persist(path: &Path, state: State) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    let bytes = encode(state)?;
    {
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    if unsafe {
        MoveFileExW(
            wide(&tmp).as_ptr(),
            wide(path).as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if load(path)? != state {
        return Err(io::Error::other("Cooling journal verification failed"));
    }
    Ok(())
}

pub fn current() -> io::Result<State> {
    load(&path()?)
}
pub fn record(state: State) -> io::Result<()> {
    persist(&path()?, state)
}

pub fn begin(before: Mode, requested: Mode) -> io::Result<()> {
    match current()? {
        State::Clear if settings::read_num("FanRestorePending") != Some(1) => {}
        State::Owned(last) if last == before || before == Mode::Normal => {}
        _ => {
            return Err(io::Error::other(
                "Pending cooling recovery or external change. Verify Normal and reconnect.",
            ));
        }
    }
    record(State::Changing { before, requested })?;
    settings::write_num("FanRestorePending", 1)
}

pub fn clear() -> io::Result<()> {
    settings::write_num("FanRestorePending", 0)?;
    record(State::Clear)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restart_rejects_torn_or_corrupt_records() {
        for state in [
            State::Changing {
                before: Mode::Normal,
                requested: Mode::Maximum,
            },
            State::Editing {
                baseline: Curve::default(),
                draft: [crate::model::FanPoint {
                    temperature: 100,
                    duty: 229,
                }; 15],
            },
            State::Owned(Mode::Gaming),
            State::Restoring,
            State::Clear,
        ] {
            let record = encode(state).unwrap();
            assert_eq!(decode(&record).unwrap(), state);
            for end in 0..record.len() {
                assert!(decode(&record[..end]).is_err());
            }
            let mut changed = record;
            let index = changed.iter().position(|v| *v == b'F').unwrap();
            changed[index] = b'X';
            assert!(decode(&changed).is_err());
        }
    }

    #[test]
    fn atomic_replace_persists_only_complete_records() {
        let dir = std::env::temp_dir().join(format!(
            "openGCC-journal-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("state.json");
        assert_eq!(load(&file).unwrap(), State::Clear);
        persist(&file, State::Owned(Mode::Eco)).unwrap();
        fs::write(file.with_extension("tmp"), b"partial").unwrap();
        assert_eq!(load(&file).unwrap(), State::Owned(Mode::Eco));
        persist(&file, State::Clear).unwrap();
        assert_eq!(load(&file).unwrap(), State::Clear);
        assert!(persist(&file.join("bad"), State::Restoring).is_err());
        fs::remove_file(file).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
