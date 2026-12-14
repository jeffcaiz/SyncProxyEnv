Unicode true
RequestExecutionLevel user
ManifestDPIAware true
!include "MUI2.nsh"
!include "x64.nsh"
!searchparse /file Cargo.toml 'version = "' VERSION '"'
!define ARP "Software\Microsoft\Windows\CurrentVersion\Uninstall\SyncProxyEnv"

Name "SyncProxyEnv"
OutFile "target\SyncProxyEnv-Setup.exe"
InstallDir "$LOCALAPPDATA\Programs\SyncProxyEnv"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "SyncProxyEnv"
VIAddVersionKey "FileDescription" "SyncProxyEnv Setup"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "SyncProxyEnv contributors"

!define MUI_ICON "assets\sync-proxyenv.ico"
!define MUI_UNICON "assets\sync-proxyenv.ico"
!define MUI_WELCOMEPAGE_TEXT "$(Intro)"
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "SimpChinese"

LangString Intro ${LANG_ENGLISH} "SyncProxyEnv keeps your proxy environment variables in sync with Windows.$\r$\n$\r$\nSetup will install for your account, start the background app and enable startup at sign-in. You can remove it from Settings > Apps > Installed apps."
LangString Intro ${LANG_SIMPCHINESE} "SyncProxyEnv 将根据 Windows 代理设置同步你的代理环境变量。$\r$\n$\r$\n程序只安装到当前用户目录，安装后立即在后台运行，并在登录时自动启动。可从 Windows 设置中的「已安装的应用」卸载。"
LangString Failed ${LANG_ENGLISH} "Operation failed. Check the details, then retry. If program files are missing, run Setup again."
LangString Failed ${LANG_SIMPCHINESE} "操作失败。请查看详细信息后重试。如果程序文件缺失，请重新运行安装程序。"

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_OK|MB_ICONSTOP "SyncProxyEnv requires 64-bit Windows." /SD IDOK
    Abort
  ${EndIf}
FunctionEnd

; Wait for the CLI and propagate failures before the next installation step.
!macro RunCLI command
  DetailPrint "sync-proxyenv ${command}"
  nsExec::ExecToLog '"$INSTDIR\sync-proxyenv.exe" ${command}'
  Pop $0
  ${If} $0 != "0"
    SetErrorLevel 1
    Abort "$(Failed)"
  ${EndIf}
!macroend

Section "SyncProxyEnv"
  SetOutPath "$INSTDIR"
  ; Upgrades keep the original environment backup and the selected mode.
  ${If} ${FileExists} "$INSTDIR\sync-proxyenv.exe"
    !insertmacro RunCLI stop
  ${EndIf}
  File "target\release\sync-proxyenv.exe"
  File "target\release\sync-proxyenvd.exe"

  ClearErrors
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  WriteRegStr HKCU "${ARP}" "DisplayName" "SyncProxyEnv"
  WriteRegStr HKCU "${ARP}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${ARP}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${ARP}" "DisplayIcon" '"$INSTDIR\Uninstall.exe",0'
  WriteRegStr HKCU "${ARP}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegDWORD HKCU "${ARP}" "NoModify" 1
  WriteRegDWORD HKCU "${ARP}" "NoRepair" 1
  ${If} ${Errors}
    SetErrorLevel 1
    Abort "$(Failed)"
  ${EndIf}
  !insertmacro RunCLI install
SectionEnd

Section "Uninstall"
  ; Leave files and the uninstall entry intact if restoring user state fails.
  !insertmacro RunCLI uninstall
  ClearErrors
  Delete "$INSTDIR\sync-proxyenvd.exe"
  Delete "$INSTDIR\sync-proxyenv.exe"
  ${If} ${Errors}
    SetErrorLevel 1
    Abort "$(Failed)"
  ${EndIf}
  Delete "$INSTDIR\daemon.log"
  DeleteRegKey HKCU "${ARP}"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
SectionEnd
