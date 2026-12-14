use crate::proxy::ProxyConfig;
use std::io;
use std::path::Path;
use windows_sys::Win32::Foundation::GlobalFree;
use windows_sys::Win32::Networking::WinHttp::{
    WinHttpGetIEProxyConfigForCurrentUser, WINHTTP_CURRENT_USER_IE_PROXY_CONFIG,
};
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE};
use winreg::{RegKey, RegValue};

pub(crate) mod watch;

pub const APP_NAME: &str = "SyncProxyEnv";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const ENVIRONMENT_KEY: &str = "Environment";
const MACHINE_ENVIRONMENT_KEY: &str =
    r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
const INTERNET_SETTINGS_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";
const BACKUP_KEY: &str = r"Software\SyncProxyEnv\Backup";

const SETTINGS_KEY: &str = r"Software\SyncProxyEnv";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Follow,
    Enforce,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Follow => "follow",
            Self::Enforce => "enforce",
        }
    }
}

fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn open(path: &str) -> io::Result<Option<RegKey>> {
    optional(RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(path, KEY_READ))
}

pub fn mode() -> io::Result<Mode> {
    if let Some(key) = open(SETTINGS_KEY)? {
        if optional(key.get_value::<u32, _>("Enforce"))? == Some(1) {
            return Ok(Mode::Enforce);
        }
    }
    Ok(Mode::Follow)
}

pub fn set_mode(mode: Mode) -> io::Result<()> {
    RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(SETTINGS_KEY)?
        .0
        .set_value("Enforce", &u32::from(mode == Mode::Enforce))
}

pub fn reset() -> io::Result<()> {
    let root = RegKey::predef(HKEY_CURRENT_USER);
    if let Some(settings) = optional(root.open_subkey_with_flags(SETTINGS_KEY, KEY_WRITE))? {
        optional(settings.delete_value("Enforce"))?;
    }
    optional(root.delete_subkey_all(BACKUP_KEY))?;
    Ok(())
}

// Consult the active Windows connection without downloading or executing a PAC.
fn automatic_enabled() -> io::Result<bool> {
    // SAFETY: WinHTTP fills a zeroed output struct. Each returned allocation
    // belongs to the caller and is freed exactly once, after checking the URL.
    unsafe {
        let mut config: WINHTTP_CURRENT_USER_IE_PROXY_CONFIG = std::mem::zeroed();
        if WinHttpGetIEProxyConfigForCurrentUser(&mut config) == 0 {
            return Err(io::Error::last_os_error());
        }
        let enabled = config.fAutoDetect != 0
            || (!config.lpszAutoConfigUrl.is_null() && *config.lpszAutoConfigUrl != 0);
        for ptr in [
            config.lpszProxy,
            config.lpszProxyBypass,
            config.lpszAutoConfigUrl,
        ] {
            if !ptr.is_null() {
                GlobalFree(ptr.cast());
            }
        }
        Ok(enabled)
    }
}

// None means automatic only. Manual settings take precedence over auto-detect.
pub fn read_proxy_config() -> io::Result<Option<ProxyConfig>> {
    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(INTERNET_SETTINGS_KEY, KEY_READ)?;
    let enabled = optional(key.get_value::<u32, _>("ProxyEnable"))? == Some(1);
    if !enabled {
        if optional(key.get_value::<String, _>("AutoConfigURL"))?
            .is_some_and(|s| !s.trim().is_empty())
            || optional(key.get_value::<u32, _>("AutoDetect"))? == Some(1)
            || automatic_enabled()?
        {
            return Ok(None);
        }
        return Ok(Some(ProxyConfig::default()));
    }
    Ok(Some(ProxyConfig {
        enabled,
        server: optional(key.get_value("ProxyServer"))?,
        bypass: optional(key.get_value("ProxyOverride"))?,
    }))
}

pub type Value = Option<RegValue>;
pub struct Backup {
    pub original: Value,
    pub last: Value,
}

pub struct Snapshot {
    environment: Option<RegKey>,
    machine: Option<RegKey>,
    backup: Option<RegKey>,
}

impl Snapshot {
    pub fn read(include_machine: bool) -> io::Result<Self> {
        Ok(Self {
            environment: open(ENVIRONMENT_KEY)?,
            machine: if include_machine {
                optional(
                    RegKey::predef(HKEY_LOCAL_MACHINE)
                        .open_subkey_with_flags(MACHINE_ENVIRONMENT_KEY, KEY_READ),
                )?
            } else {
                None
            },
            backup: open(BACKUP_KEY)?,
        })
    }

    pub fn machine_has(&self, name: &str) -> io::Result<bool> {
        match &self.machine {
            Some(key) => Ok(optional(key.get_raw_value(name))?.is_some()),
            None => Ok(false),
        }
    }

    pub fn current(&self, name: &str) -> io::Result<Value> {
        match &self.environment {
            Some(key) => optional(key.get_raw_value(name)),
            None => Ok(None),
        }
    }

    pub fn backup(&self, name: &str) -> io::Result<Option<Backup>> {
        let Some(key) = &self.backup else {
            return Ok(None);
        };
        if optional(key.get_value::<u32, _>(format!("{name}.Initialized")))? != Some(1) {
            return Ok(None);
        }
        Ok(Some(Backup {
            original: stored(key, name)?,
            last: stored(key, &format!("Last.{name}"))?,
        }))
    }
}

// Missing metadata must never be interpreted as permission to delete a value.
fn stored(key: &RegKey, name: &str) -> io::Result<Value> {
    let present = key.get_value::<u32, _>(format!("{name}.Present"))?;
    let value = optional(key.get_raw_value(name))?;
    if present != u32::from(value.is_some()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "inconsistent proxy backup",
        ));
    }
    Ok(value)
}

fn put(key: &RegKey, name: &str, value: &Value) -> io::Result<()> {
    match value {
        Some(v) => key.set_raw_value(name, v),
        None => optional(key.delete_value(name)).map(|_| ()),
    }
}

fn store(key: &RegKey, name: &str, value: &Value) -> io::Result<()> {
    put(key, name, value)?;
    key.set_value(format!("{name}.Present"), &u32::from(value.is_some()))
}

pub fn update(
    name: &str,
    before: &Value,
    after: &Value,
    first: bool,
    release: bool,
) -> io::Result<()> {
    let root = RegKey::predef(HKEY_CURRENT_USER);
    let backup = root.create_subkey(BACKUP_KEY)?.0;
    let environment = root.create_subkey(ENVIRONMENT_KEY)?.0;
    if optional(environment.get_raw_value(name))? != *before {
        return Err(io::Error::other("environment changed during sync; retry"));
    }
    if first {
        store(&backup, name, before)?;
        store(&backup, &format!("Last.{name}"), before)?;
        backup.set_value(format!("{name}.Initialized"), &1u32)?;
    }
    if before != after {
        put(&environment, name, after)?;
    }
    if release {
        backup.set_value(format!("{name}.Initialized"), &0u32)
    } else {
        store(&backup, &format!("Last.{name}"), after)
    }
}

pub fn set_startup(executable: &Path) -> io::Result<()> {
    let executable = executable.to_str().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "executable path is not UTF-8")
    })?;
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN_KEY)?;
    key.set_value(APP_NAME, &format!("\"{executable}\""))
}

pub fn remove_startup() -> io::Result<bool> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = match hkcu.open_subkey_with_flags(RUN_KEY, KEY_READ | KEY_WRITE) {
        Ok(key) => key,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    match key.delete_value(APP_NAME) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub fn startup(executable: &Path) -> io::Result<&'static str> {
    let Some(key) = open(RUN_KEY)? else {
        return Ok("not installed");
    };
    let Some(command) = optional(key.get_value::<String, _>(APP_NAME))? else {
        return Ok("not installed");
    };
    Ok(if command != format!("\"{}\"", executable.display()) {
        "unexpected command"
    } else if !executable.is_file() {
        "missing executable"
    } else {
        "registered"
    })
}
