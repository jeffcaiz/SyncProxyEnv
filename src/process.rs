use std::io;
use std::iter;
use std::marker::PhantomData;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, OpenMutexW, ReleaseMutex, SetEvent,
    WaitForSingleObject, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS, EVENT_MODIFY_STATE,
    SYNCHRONIZATION_SYNCHRONIZE,
};

const INSTANCE_NAME: &str = r"Local\SyncProxyEnv.Instance";
const STOP_EVENT_NAME: &str = r"Local\SyncProxyEnv.Stop";

pub struct Instance {
    handle: OwnedHandle,
    // ReleaseMutex must run on the acquiring thread. OwnedHandle alone is Send.
    _thread: PhantomData<*mut ()>,
}

fn create_mutex(name: &str, own: bool) -> io::Result<(OwnedHandle, bool)> {
    let name = wide(name);
    // SAFETY: name is NUL-terminated and lives through the call. A successful
    // create or open returns a new handle that we transfer to OwnedHandle once.
    unsafe {
        let raw = CreateMutexW(std::ptr::null(), own.into(), name.as_ptr());
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let existed = GetLastError() == ERROR_ALREADY_EXISTS;
        Ok((OwnedHandle::from_raw_handle(raw), existed))
    }
}

impl Instance {
    pub fn writer() -> io::Result<Self> {
        // Serialize writes across sessions sharing the same Windows profile.
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut profile = DefaultHasher::new();
        std::env::var_os("USERPROFILE").hash(&mut profile);
        let name = format!(r"Global\SyncProxyEnv.Writer.{:x}", profile.finish());
        let (handle, _) = create_mutex(&name, false)?;
        // SAFETY: the mutex stays open throughout the wait.
        match unsafe { WaitForSingleObject(handle.as_raw_handle(), 10000) } {
            WAIT_OBJECT_0 | windows_sys::Win32::Foundation::WAIT_ABANDONED => Ok(Self {
                handle,
                _thread: PhantomData,
            }),
            WAIT_TIMEOUT => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "sync lock timed out",
            )),
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub fn acquire() -> io::Result<Option<Self>> {
        let (handle, existed) = create_mutex(INSTANCE_NAME, true)?;
        if existed {
            return Ok(None);
        }
        Ok(Some(Self {
            handle,
            _thread: PhantomData,
        }))
    }

    pub fn is_running() -> io::Result<bool> {
        let name = wide(INSTANCE_NAME);
        // SAFETY: name is NUL-terminated. A successful probe owns one new
        // handle, closed on return without acquiring the mutex.
        unsafe {
            let raw = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr());
            if raw.is_null() {
                let error = io::Error::last_os_error();
                return if error.kind() == io::ErrorKind::NotFound {
                    Ok(false)
                } else {
                    Err(error)
                };
            }
            drop(OwnedHandle::from_raw_handle(raw));
            Ok(true)
        }
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: Instance is thread-bound and constructed only on acquisition.
        unsafe {
            ReleaseMutex(self.handle.as_raw_handle());
        }
    }
}

pub(crate) fn create_event(name: Option<&str>, signaled: bool) -> io::Result<OwnedHandle> {
    let name = name.map(wide);
    let ptr = name.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
    // SAFETY: ptr is null or borrows the live NUL-terminated name. On success
    // the returned event handle has exactly one owner.
    unsafe {
        let raw = CreateEventW(std::ptr::null(), 1, signaled.into(), ptr);
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(raw))
    }
}

pub struct StopEvent {
    handle: OwnedHandle,
}

impl StopEvent {
    pub(crate) fn raw_handle(&self) -> HANDLE {
        self.handle.as_raw_handle()
    }

    #[cfg(test)]
    pub(crate) fn for_test(signaled: bool) -> Self {
        Self {
            handle: create_event(None, signaled).unwrap(),
        }
    }

    pub fn create() -> io::Result<Self> {
        Ok(Self {
            handle: create_event(Some(STOP_EVENT_NAME), false)?,
        })
    }

    fn open() -> io::Result<Option<Self>> {
        let name = wide(STOP_EVENT_NAME);
        // SAFETY: the NUL-terminated name remains valid during OpenEventW.
        // Transfer the new handle exactly once if the event exists.
        unsafe {
            let raw = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
            if raw.is_null() {
                let error = io::Error::last_os_error();
                return if error.kind() == io::ErrorKind::NotFound {
                    Ok(None)
                } else {
                    Err(error)
                };
            }
            Ok(Some(Self {
                handle: OwnedHandle::from_raw_handle(raw),
            }))
        }
    }

    fn signal(&self) -> io::Result<()> {
        // SAFETY: the borrowed event is open with EVENT_MODIFY_STATE.
        if unsafe { SetEvent(self.raw_handle()) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn wait(&self, milliseconds: u32) -> io::Result<bool> {
        // SAFETY: the borrowed event stays open throughout the wait.
        match unsafe { WaitForSingleObject(self.raw_handle(), milliseconds) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            WAIT_FAILED => Err(io::Error::last_os_error()),
            result => Err(io::Error::other(format!(
                "unexpected wait result: {result}"
            ))),
        }
    }
}

pub fn daemon_path() -> io::Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name("sync-proxyenvd.exe"))
}

pub fn start_process(executable: &Path) -> io::Result<()> {
    if Instance::is_running()? {
        return Ok(());
    }
    let mut child = Command::new(executable)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .spawn()?;
    for _ in 0..30 {
        if Instance::is_running()? && StopEvent::open()?.is_some() {
            return Ok(());
        }
        if child.try_wait()?.is_some() {
            return Err(io::Error::other(
                "daemon exited during startup; check daemon.log",
            ));
        }
        thread::sleep(Duration::from_millis(100));
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "daemon did not become ready within 3 seconds",
    ))
}

pub fn stop_process() -> io::Result<bool> {
    let mut event = StopEvent::open()?;
    for _ in 0..30 {
        if event.is_some() {
            break;
        }
        if !Instance::is_running()? {
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(100));
        event = StopEvent::open()?;
    }
    let event = event.ok_or_else(|| io::Error::other("daemon stop event unavailable"))?;
    event.signal()?;
    drop(event);

    for _ in 0..50 {
        if !Instance::is_running()? {
            return Ok(true);
        }
        thread::sleep(Duration::from_millis(100));
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "daemon did not stop within 5 seconds",
    ))
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_mutex_disappears_after_last_handle_closes() {
        let name = format!(r"Local\SyncProxyEnv.Test.{}", std::process::id());
        let (first, existed) = create_mutex(&name, false).unwrap();
        assert!(!existed);
        let (second, existed) = create_mutex(&name, false).unwrap();
        assert!(existed);
        drop(first);
        assert!(create_mutex(&name, false).unwrap().1);
        drop(second);
        assert!(!create_mutex(&name, false).unwrap().1);
    }

    #[test]
    fn stop_event_stays_signaled() {
        let stop = StopEvent::for_test(false);
        assert!(!stop.wait(0).unwrap());
        stop.signal().unwrap();
        assert!(stop.wait(0).unwrap());
        assert!(stop.wait(0).unwrap());
    }
}
