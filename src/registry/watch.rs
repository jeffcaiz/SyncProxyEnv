use super::{ENVIRONMENT_KEY, INTERNET_SETTINGS_KEY, MACHINE_ENVIRONMENT_KEY, SETTINGS_KEY};
use crate::process::{create_event, StopEvent};
use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use windows_sys::Win32::Foundation::{WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Registry::{
    RegNotifyChangeKeyValue, REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME,
};
use windows_sys::Win32::System::Threading::WaitForMultipleObjects;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_NOTIFY};
use winreg::RegKey;

const RECHECK_MS: u32 = 60_000;
pub(crate) const RETRY_MS: u32 = 5_000;
const COALESCE_MS: u32 = 200;

// One event per sync cycle. Closing a watched key can signal its event, so
// drop all keys before closing the event and never reuse it for the next cycle.
pub(crate) struct Watch {
    keys: Vec<RegKey>,
    changed: OwnedHandle,
}

impl Watch {
    fn new() -> io::Result<Self> {
        Ok(Self {
            keys: Vec::new(),
            changed: create_event(None, false)?,
        })
    }

    pub(crate) fn arm() -> io::Result<Self> {
        let mut watch = Self::new()?;
        let user = RegKey::predef(HKEY_CURRENT_USER);
        let machine = RegKey::predef(HKEY_LOCAL_MACHINE);
        // Include Connections, where Windows stores automatic proxy settings.
        watch.add(
            &user,
            INTERNET_SETTINGS_KEY,
            true,
            REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_CHANGE_NAME,
        )?;
        watch.add(&user, ENVIRONMENT_KEY, false, REG_NOTIFY_CHANGE_LAST_SET)?;
        watch.add(
            &machine,
            MACHINE_ENVIRONMENT_KEY,
            false,
            REG_NOTIFY_CHANGE_LAST_SET,
        )?;
        // The settings key need not exist before the first mode change. Only
        // watch immediate subkey names in Software, never its whole subtree.
        if let Err(e) = watch.add(&user, SETTINGS_KEY, false, REG_NOTIFY_CHANGE_LAST_SET) {
            if e.kind() != io::ErrorKind::NotFound {
                return Err(e);
            }
            watch.add(&user, "Software", false, REG_NOTIFY_CHANGE_NAME)?;
            // Close the race between the failed open and arming the parent.
            if let Err(e) = watch.add(&user, SETTINGS_KEY, false, REG_NOTIFY_CHANGE_LAST_SET) {
                if e.kind() != io::ErrorKind::NotFound {
                    return Err(e);
                }
            }
        }
        Ok(watch)
    }

    fn add(&mut self, root: &RegKey, path: &str, subtree: bool, filter: u32) -> io::Result<()> {
        let key = root.open_subkey_with_flags(path, KEY_NOTIFY)?;
        // SAFETY: the daemon thread owns both handles through the wait.
        let code = unsafe {
            RegNotifyChangeKeyValue(
                key.raw_handle() as _,
                subtree.into(),
                filter,
                self.changed.as_raw_handle(),
                1,
            )
        };
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        self.keys.push(key);
        Ok(())
    }

    pub(crate) fn wait(self, stop: &StopEvent, retry: bool) -> io::Result<bool> {
        self.wait_for(stop, if retry { RETRY_MS } else { RECHECK_MS })
    }

    fn wait_for(self, stop: &StopEvent, timeout: u32) -> io::Result<bool> {
        // Stop wins if both events fire. Coalesce bursts without delaying stop
        // or indefinitely postponing a sync during continuous changes.
        let handles = [stop.raw_handle(), self.changed.as_raw_handle()];
        // SAFETY: both handles in the array stay open until this call returns.
        match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, timeout) } {
            WAIT_OBJECT_0 => Ok(true),
            n if n == WAIT_OBJECT_0 + 1 => stop.wait(COALESCE_MS),
            WAIT_TIMEOUT => Ok(false),
            WAIT_FAILED => Err(io::Error::last_os_error()),
            n => Err(io::Error::other(format!(
                "unexpected notification wait result: {n}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the current Windows profile to have all standard registry keys"]
    fn live_profile_subscriptions() {
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        for index in 0..4 {
            let mut watch = Watch::arm().unwrap();
            assert!(watch.keys.len() >= 4);
            drop(watch.keys.remove(index));
            assert_eq!(
                // SAFETY: watch owns this event for the duration of the wait.
                unsafe { WaitForSingleObject(watch.changed.as_raw_handle(), 1000) },
                WAIT_OBJECT_0
            );
        }
    }

    #[test]
    fn timeout_requests_recheck() {
        assert!(!Watch::new()
            .unwrap()
            .wait_for(&StopEvent::for_test(false), 1)
            .unwrap());
    }

    #[test]
    fn stop_takes_priority_over_pending_changes() {
        let watch = Watch::new().unwrap();
        // SAFETY: watch owns a live event with permission to signal it.
        unsafe {
            windows_sys::Win32::System::Threading::SetEvent(watch.changed.as_raw_handle());
        }
        assert!(watch.wait_for(&StopEvent::for_test(true), 0).unwrap());
    }

    #[test]
    fn closing_watched_key_wakes_each_new_subscription() {
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        let user = RegKey::predef(HKEY_CURRENT_USER);
        for _ in 0..2 {
            let mut watch = Watch::new().unwrap();
            watch
                .add(&user, "Software", false, REG_NOTIFY_CHANGE_NAME)
                .unwrap();
            watch.keys.clear();
            assert_eq!(
                // SAFETY: watch owns this event for the duration of the wait.
                unsafe { WaitForSingleObject(watch.changed.as_raw_handle(), 1000) },
                WAIT_OBJECT_0
            );
            assert!(!watch.wait_for(&StopEvent::for_test(false), 0).unwrap());
        }
    }
}
