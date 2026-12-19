# <img src="assets/sync-proxyenv.svg" width="36" alt=""> sync-proxyenv

Keep Windows user proxy environment variables in sync with the current user's manual Windows proxy. No tray, administrator rights, .NET runtime or Windows service required.

## Quick start

1. Download `SyncProxyEnv-Setup.exe` from GitHub Releases and run it. Setup installs to `%LOCALAPPDATA%\Programs\SyncProxyEnv` for the current user and starts the background app.
2. Reopen existing terminals and their parent applications to pick up changes.
3. To upgrade, run the new installer. Setup stops the old daemon and preserves your mode and original backups.

To remove the app, open **Settings > Apps > Installed apps > SyncProxyEnv > Uninstall**. The uninstaller automatically runs `sync-proxyenv.exe uninstall` before deleting program files. It stops the daemon, removes logon startup, restores unchanged managed variables and resets the mode. If this command fails, the uninstaller keeps the files and uninstall entry for retry. If a program file is missing, reinstall first.

Setup also works when migrating from the portable release. It points logon startup to the installed copy. After confirming the new copy works, remove the old portable files manually. Do not run the old uninstall command because all copies share the same per-user state.

## Distribution

Each GitHub Release includes the Windows x64 installer and `SyncProxyEnv-windows-x64.zip`. The ZIP contains the CLI and daemon for users who prefer manual setup. Extract both executables into the same directory and keep them together.

Both downloads are unsigned. Compare the SHA-256 hash with the matching `.sha256` file published for that release. A matching hash verifies the contents against that reference. It does not identify the publisher.

```powershell
Get-FileHash .\SyncProxyEnv-Setup.exe -Algorithm SHA256
```

Run `package.cmd` on x64 Windows with Rust and NSIS 3 to build `target\SyncProxyEnv-Setup.exe`. Put `makensis.exe` on PATH or set the `MAKENSIS` environment variable to its full path. To build only the CLI and daemon, run `cargo build --release --locked`.

### Publishing a release

Commit the release version in `Cargo.toml` and the updated `Cargo.lock` together with the source, `assets`, installer and workflow. Push a tag matching the package version, for example:

```sh
git tag v0.1.0
git push origin v0.1.0
```

The Windows release workflow checks that the tag matches the package version, runs formatting checks, Clippy and tests, then runs `package.cmd`. A separate PowerShell 7 step creates the binary ZIP and SHA-256 files for both downloads. GitHub Actions publishes all four files to the release and needs permission to write repository contents. Ordinary branch pushes do not publish a release.

## Background sync

The daemon syncs on startup, then uses Windows registry notifications for proxy settings, user and machine environment variables, and mode changes. It groups changes over 200 ms and rechecks every 60 seconds as a fallback. If notification setup or synchronization fails, it retries within 5 seconds.

## Commands

| Command | Effect |
| --- | --- |
| `install` | Enable logon startup and start from the current executable directory |
| `uninstall` | Stop, disable startup, restore unmodified managed values and reset mode. Use Windows Settings to remove files too. |
| `start` / `stop` | Start or stop the daemon without changing startup or restoring values |
| `run` | Run in the foreground until Ctrl+C |
| `sync` | Apply once using the saved mode |
| `status` | Check daemon, startup, proxy and environment status |
| `mode` | Show the saved mode |
| `mode follow` | Protect existing settings (default) |
| `mode enforce` | Allow replacement and removal of existing user proxy variables |

The mode is stored under `HKCU\Software\SyncProxyEnv` and applies at the next sync, including a running daemon's next check. Stop the daemon before switching modes if you want to check the environment first.

## Ownership and recovery

**Follow** considers each variable separately. It leaves existing user values alone even if they already match. If the user value is absent, it also avoids shadowing a machine-level value. After writing a variable, the tool only updates it while its current type and bytes still match its last write. A manual edit or deletion is protected while it differs from that write.

**Enforce** can overwrite or delete user variables, including when the manual proxy is off and Windows is configured for direct connections. It never edits machine settings. Switching back to follow keeps tracking values the tool already manages.

The first write saves the original registry data and type under `HKCU\Software\SyncProxyEnv\Backup`. Uninstall checks each value against the last write even in enforce mode. Values changed by the user are skipped. Backups created by older versions may have already lost the original registry type.

## Proxy mapping

- A single `host:port` supplies `HTTP_PROXY`, `HTTPS_PROXY`, `FTP_PROXY` and `ALL_PROXY`.
- In `http=a:80;https=b:80;ftp=c:80;socks=d:1080`, each protocol sets only its corresponding variable. SOCKS supplies `ALL_PROXY` and defaults to `socks4://`. Clients decide which variables they support. Proxy URLs with embedded credentials are rejected.
- `NO_PROXY` comes from Windows `ProxyOverride`. The tool converts the semicolon-separated list to comma-separated entries and removes duplicates.
- Manual settings take priority when enabled. With only automatic configuration (PAC or WPAD), the tool restores still-owned values and pauses. It does not execute PAC scripts. Invalid manual settings leave the environment unchanged.

### Proxy exceptions

| Windows exception | Generated `NO_PROXY` entry |
| --- | --- |
| `10.*`, `192.168.*`, `192.168.1.*` (independent examples) | `10.0.0.0/8`, `192.168.0.0/16`, `192.168.1.0/24` |
| All 16 entries from `172.16.*` through `172.31.*` | `172.16.0.0/12` |
| `*.example.com` | `.example.com` |
| `*example.com` | `example.com` (curl matches the domain and its subdomains, but skips `otherexample.com`) |
| `<local>` | `localhost,127.0.0.1,::1` (other single-label hosts need explicit entries) |

The tool combines IPv4 wildcard ranges only when the merged network covers exactly the same addresses. Explicit IPs and CIDRs pass through. Client support varies. [curl 7.86.0 and later](https://everything.curl.dev/usingcurl/proxies/env.html) support CIDR matching for IP literals in URLs.

### WSL

While managing a nonempty `NO_PROXY`, SyncProxyEnv appends `NO_PROXY/u` to the Windows user [`WSLENV`](https://learn.microsoft.com/en-us/windows/wsl/filesystems#share-environment-variables-between-windows-and-wsl-with-wslenv) so new WSL sessions inherit the converted list. It respects existing `NO_PROXY` entries and leaves a machine-only `WSLENV` untouched. When forwarding ends or you uninstall, it removes only its own entry. It leaves WSL settings and Linux files unchanged.

Reopen the Windows terminal app before starting a new WSL session. WSL's `autoProxy` may still set lowercase `no_proxy`, which curl reads first. Check `printenv NO_PROXY` for the converted list, then run `unset no_proxy` in that shell to let curl use the uppercase value.

## Diagnostics

`status` starts with `Daemon`, `Auto Start` and `Mode`. Under `Proxy`, `System` shows the Windows proxy setting. `User` shows the proxy variables saved for your account. `Current` shows the variables inherited from your current shell.

Both `User` and `Current` are compared directly with `System`. `unset` means a required value is absent. `mismatch` means a value differs from the target or is set when it should be absent. Only exceptions are named. PAC/WPAD has no fixed target, so each line reports its own count of set variables.

If the shell lacks saved variables, fully exit the terminal app and reopen it from Start. A shell override, variable expansion or a machine setting can also explain a difference.

Status and normal daemon logs omit proxy addresses and bypass lists. The Windows uninstaller removes the executables and `daemon.log` while leaving unrelated files in place.

## Checks

```powershell
cargo fmt --check
cargo test
cargo test live_profile_subscriptions -- --ignored
cargo clippy --all-targets -- -D warnings
```
