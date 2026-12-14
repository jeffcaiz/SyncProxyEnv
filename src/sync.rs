use crate::process::Instance;
use crate::proxy::ENVIRONMENT_VARIABLES;
use crate::registry::{self, Backup, Mode, Snapshot, Value};
use std::io;
use std::iter;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
};
use winreg::types::ToRegValue;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Keep,
    Protected,
    Machine,
    Create,
    Update,
    Remove,
    Restore,
}

fn decide(mode: Mode, current: &Value, backup: Option<&Backup>, desired: Option<&Value>) -> Action {
    let external = backup.map_or(current.is_some(), |b| b.last != *current);
    if external && (mode == Mode::Follow || desired.is_none()) {
        return Action::Protected;
    }
    let Some(target) = desired else {
        return if backup.is_some() {
            Action::Restore
        } else {
            Action::Keep
        };
    };
    if current == target {
        Action::Keep
    } else if target.is_none() {
        Action::Remove
    } else if current.is_none() {
        Action::Create
    } else {
        Action::Update
    }
}

pub struct Row {
    pub name: &'static str,
    pub action: Action,
    pub(crate) managed: bool,
    pub(crate) before: Value,
    pub(crate) after: Value,
}

impl Row {
    pub fn changes_environment(&self) -> bool {
        matches!(
            self.action,
            Action::Create | Action::Remove | Action::Update | Action::Restore
        ) && self.before != self.after
    }
}

pub struct Plan {
    pub source: &'static str,
    pub(crate) automatic: bool,
    pub mode: Mode,
    pub rows: Vec<Row>,
}

impl Plan {
    pub fn read(uninstall: bool) -> io::Result<Self> {
        let mode = if uninstall {
            Mode::Follow
        } else {
            registry::mode()?
        };
        let config = if uninstall {
            None
        } else {
            registry::read_proxy_config()?
        };
        let source = match &config {
            Some(c) if c.enabled => "manual",
            Some(_) => "direct",
            None => "automatic (PAC/WPAD, synchronization paused)",
        };
        let values = config
            .map(|c| c.environment())
            .transpose()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let snapshot = Snapshot::read(values.is_some() && mode == Mode::Follow)?;
        let mut rows = Vec::new();
        for name in ENVIRONMENT_VARIABLES {
            let before = snapshot.current(name)?;
            let backup = snapshot.backup(name)?;
            let target = values
                .as_ref()
                .map(|v| v[name].as_ref().map(ToRegValue::to_reg_value));
            let action = if before.is_none() && snapshot.machine_has(name)? {
                Action::Machine
            } else {
                decide(mode, &before, backup.as_ref(), target.as_ref())
            };
            let managed = backup.is_some();
            let after = match target {
                Some(value) => value,
                None => backup.and_then(|b| b.original),
            };
            rows.push(Row {
                name,
                action,
                managed,
                before,
                after,
            });
        }
        Ok(Self {
            source,
            automatic: !uninstall && values.is_none(),
            mode,
            rows,
        })
    }

    fn apply(&self) -> io::Result<bool> {
        let mut changed = false;
        for row in &self.rows {
            if matches!(
                row.action,
                Action::Protected | Action::Machine | Action::Keep
            ) {
                continue;
            }
            let result = registry::update(
                row.name,
                &row.before,
                &row.after,
                !row.managed,
                row.action == Action::Restore,
            );
            if let Err(e) = result {
                broadcast_environment_change();
                return Err(e);
            }
            changed |= row.changes_environment();
        }
        if changed {
            broadcast_environment_change();
        }
        Ok(changed)
    }
}

pub fn sync_once() -> io::Result<(Plan, bool)> {
    let _guard = Instance::writer()?;
    let plan = Plan::read(false)?;
    let changed = plan.apply()?;
    Ok((plan, changed))
}

pub fn uninstall() -> io::Result<(usize, Vec<&'static str>)> {
    let _guard = Instance::writer()?;
    let plan = Plan::read(true)?;
    plan.apply()?;
    registry::reset()?;
    let restored = plan
        .rows
        .iter()
        .filter(|r| r.action == Action::Restore)
        .count();
    let skipped = plan
        .rows
        .iter()
        .filter(|r| r.managed && r.action == Action::Protected)
        .map(|r| r.name)
        .collect();
    Ok((restored, skipped))
}

pub fn broadcast_environment_change() {
    let value: Vec<u16> = "Environment".encode_utf16().chain(iter::once(0)).collect();
    // SAFETY: WM_SETTINGCHANGE expects a NUL-terminated UTF-16 string.
    // The buffer remains live for the synchronous broadcast.
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            value.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            1000,
            std::ptr::null_mut(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn value(s: &str) -> Value {
        Some(s.to_reg_value())
    }
    #[test]
    fn follow_never_claims_existing_values() {
        for target in [None, value("other"), value("user")] {
            assert_eq!(
                decide(Mode::Follow, &value("user"), None, Some(&target)),
                Action::Protected
            );
        }
        assert_eq!(
            decide(Mode::Enforce, &value("user"), None, Some(&None)),
            Action::Remove
        );
    }

    #[test]
    fn managed_values_follow_changes_and_respect_user_edits() {
        let b = Backup {
            original: None,
            last: value("old"),
        };
        for (current, target, expected) in [
            (value("old"), value("new"), Action::Update),
            (value("old"), value("old"), Action::Keep),
            (value("old"), None, Action::Remove),
            (None, value("new"), Action::Protected),
            (value("user"), value("new"), Action::Protected),
        ] {
            assert_eq!(
                decide(Mode::Follow, &current, Some(&b), Some(&target)),
                expected
            );
        }
        assert_eq!(
            decide(Mode::Follow, &None, None, Some(&value("new"))),
            Action::Create
        );
    }

    #[test]
    fn automatic_or_uninstall_only_restores_exact_matches() {
        let b = Backup {
            original: value("original"),
            last: value("managed"),
        };
        let mut modified = value("managed").unwrap();
        modified.vtype = winreg::enums::REG_EXPAND_SZ;
        let modified = Some(modified);
        for mode in [Mode::Follow, Mode::Enforce] {
            assert_eq!(
                decide(mode, &value("managed"), Some(&b), None),
                Action::Restore
            );
            assert_eq!(decide(mode, &modified, Some(&b), None), Action::Protected);
            assert_eq!(decide(mode, &None, None, None), Action::Keep);
        }
    }
}
