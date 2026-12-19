use crate::process::Instance;
use crate::proxy::ENVIRONMENT_VARIABLES;
use crate::registry::{self, Backup, Mode, Snapshot, Value};
use std::io;
use std::iter;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
};
use winreg::enums::{REG_EXPAND_SZ, REG_SZ};
use winreg::types::{FromRegValue, ToRegValue};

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

// WSLENV is shared. We own at most one entry, never the entire list.
fn wslenv_change(before: Value, backup: Option<Backup>, forward: bool) -> Option<Row> {
    const ENTRY: &str = "NO_PROXY/u";
    let managed = backup.is_some();
    if forward == managed {
        // Also respect a manual removal of our entry.
        return None;
    }
    let mut list = match &before {
        None => String::new(),
        Some(raw) if matches!(raw.vtype, REG_SZ | REG_EXPAND_SZ) => {
            let text = String::from_reg_value(raw).ok()?;
            if text.contains('\0') || text.to_reg_value().bytes != raw.bytes {
                return None;
            }
            text
        }
        _ => return None,
    };
    let encode = |text: &str| {
        let mut raw = text.to_reg_value();
        if let Some(previous) = &before {
            raw.vtype = previous.vtype.clone();
        }
        Some(raw)
    };
    let (action, after) = if let Some(backup) = backup {
        let restored = if before == backup.last {
            backup.original
        } else {
            // Other programs may have added or reordered entries since our write.
            let mut entries: Vec<_> = list.split(':').collect();
            if let Some(index) = entries.iter().rposition(|entry| *entry == ENTRY) {
                entries.remove(index);
            }
            if entries.is_empty() || before.is_none() {
                None
            } else {
                encode(&entries.join(":"))
            }
        };
        (Action::Restore, restored)
    } else {
        if list
            .split(':')
            .any(|item| item.split('/').next() == Some("NO_PROXY"))
        {
            return None;
        }
        if !list.is_empty() && !list.ends_with(':') {
            list.push(':');
        }
        list.push_str(ENTRY);
        let action = if before.is_some() {
            Action::Update
        } else {
            Action::Create
        };
        (action, encode(&list))
    };
    Some(Row {
        name: "WSLENV",
        action,
        managed,
        before,
        after,
    })
}

pub struct Plan {
    pub source: &'static str,
    pub(crate) automatic: bool,
    pub mode: Mode,
    pub rows: Vec<Row>,
    wslenv: Option<Row>,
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
        let snapshot = Snapshot::read(values.is_some())?;
        let mut rows = Vec::new();
        let mut forward = false;
        for name in ENVIRONMENT_VARIABLES {
            let before = snapshot.current(name)?;
            let backup = snapshot.backup(name)?;
            let target = values
                .as_ref()
                .map(|v| v[name].as_ref().map(ToRegValue::to_reg_value));
            let action =
                if mode == Mode::Follow && before.is_none() && snapshot.machine_has(name)? {
                    Action::Machine
                } else {
                    decide(mode, &before, backup.as_ref(), target.as_ref())
                };
            let managed = backup.is_some();
            if name == "NO_PROXY" {
                forward = matches!(target, Some(Some(_)))
                    && matches!(action, Action::Create | Action::Update | Action::Keep);
            }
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
        let current = snapshot.current("WSLENV")?;
        let wslenv = if forward && current.is_none() && snapshot.machine_has("WSLENV")? {
            None
        } else {
            wslenv_change(current, snapshot.backup("WSLENV")?, forward)
        };
        Ok(Self {
            source,
            automatic: !uninstall && values.is_none(),
            mode,
            rows,
            wslenv,
        })
    }

    fn apply(&self) -> io::Result<bool> {
        let mut changed = false;
        for row in self.rows.iter().chain(&self.wslenv) {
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
        .chain(&plan.wslenv)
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
    fn wslenv_adds_one_way_forwarding_and_restores_the_original() {
        for (original, expected) in [
            (None, "NO_PROXY/u"),
            (Some(""), "NO_PROXY/u"),
            (Some("FOO/pu:BAR"), "FOO/pu:BAR:NO_PROXY/u"),
            (Some("no_proxy/u:"), "no_proxy/u:NO_PROXY/u"),
        ] {
            let row = wslenv_change(original.and_then(value), None, true).unwrap();
            assert!(!row.managed);
            assert_eq!(row.after, value(expected));
            let backup = Backup {
                original: row.before,
                last: row.after,
            };
            let undo = wslenv_change(value(expected), Some(backup), false).unwrap();
            assert_eq!(undo.action, Action::Restore);
            assert_eq!(undo.after, original.and_then(value));
        }
    }

    #[test]
    fn wslenv_respects_existing_rules_and_manual_removal() {
        for entry in ["NO_PROXY", "NO_PROXY/u", "NO_PROXY/w", "NO_PROXY/pu"] {
            let list = format!("FOO:{entry}:BAR");
            for forward in [true, false] {
                assert!(wslenv_change(value(&list), None, forward).is_none());
            }
        }
        for current in [value("FOO:NO_PROXY/u"), value("FOO"), None] {
            let backup = Backup {
                original: value("FOO"),
                last: value("FOO:NO_PROXY/u"),
            };
            assert!(wslenv_change(current, Some(backup), true).is_none());
        }
    }

    #[test]
    fn wslenv_preserves_type_and_unrelated_edits_on_cleanup() {
        let expanded = |text: &str| {
            let mut raw = text.to_reg_value();
            raw.vtype = REG_EXPAND_SZ;
            Some(raw)
        };
        let row = wslenv_change(expanded("FOO"), None, true).unwrap();
        assert_eq!(row.after, expanded("FOO:NO_PROXY/u"));
        for (current, expected) in [
            ("FOO:NO_PROXY/u:BAR/w", "FOO:BAR/w"),
            ("NO_PROXY/u:BAR", "BAR"),
            ("BAR:NO_PROXY/w", "BAR:NO_PROXY/w"),
            ("BAR", "BAR"),
        ] {
            let backup = Backup {
                original: expanded("FOO"),
                last: expanded("FOO:NO_PROXY/u"),
            };
            let undo = wslenv_change(expanded(current), Some(backup), false).unwrap();
            assert_eq!(undo.after, expanded(expected));
        }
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
