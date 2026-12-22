; VRC Waypoint installer (NSIS). Per-user install: no admin prompt, and the app can update
; itself because its folder is writable by the user.
; Add -DCHANNEL=dev for the second, separate "dev launcher" (own folder, data and shortcuts).
; Build: makensis -DVERSION=2026.1.0 -DBUILD=abc1234 -DEXE=path\to\vrc-waypoint.exe -DOUT=Setup.exe installer/vrc-waypoint.nsi

Unicode true
!include "MUI2.nsh"
!include "LogicLib.nsh"

!ifndef VERSION
  !define VERSION "0.0.0"
!endif
!ifndef BUILD
  !define BUILD "local"
!endif
!ifndef EXE
  !error "pass -DEXE=<path to vrc-waypoint.exe>"
!endif
; WebView2Loader.dll, needed next to exes built with the GNU toolchain (CI cross-builds)
!ifndef DLL
  !error "pass -DDLL=<path to WebView2Loader.dll>"
!endif
!ifndef OUT
  !define OUT "VRC-Waypoint-Setup.exe"
!endif

!ifdef CHANNEL
  !define APP "VRC Waypoint (Dev)"
  !define KEYNAME "VRCWaypointDev"
  !define FOLDER "VRC Waypoint Dev"
  !define ICONFILE "..\desktop\icons\icon-dev.ico"
  !define SHORTICON "$INSTDIR\dev.ico"
  !define WELCOME_BUILD "Development build ${BUILD}.$\r$\n$\r$\n"
!else
  !define APP "VRC Waypoint"
  !define KEYNAME "VRCWaypoint"
  !define FOLDER "VRC Waypoint"
  !define ICONFILE "..\desktop\icons\icon.ico"
  !define SHORTICON "$INSTDIR\${APPEXE}"
  !define WELCOME_BUILD ""
!endif
!define APPEXE "vrc-waypoint.exe"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${KEYNAME}"
!define WEBVIEW2_GUID "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"

Name "${APP}"
OutFile "${OUT}"
InstallDir "$LOCALAPPDATA\Programs\${FOLDER}"
InstallDirRegKey HKCU "${UNINST_KEY}" "InstallLocation"
RequestExecutionLevel user
SetCompressor /SOLID lzma
BrandingText "${APP} ${VERSION} (${BUILD})"

VIProductVersion "1.0.0.0"
VIAddVersionKey "ProductName" "${APP}"
VIAddVersionKey "FileDescription" "${APP} installer"
VIAddVersionKey "ProductVersion" "${VERSION} (${BUILD})"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "VRC Waypoint developers"

!define MUI_ICON "${ICONFILE}"
!define MUI_UNICON "${ICONFILE}"
!define MUI_ABORTWARNING
!define MUI_WELCOMEPAGE_TITLE "Install ${APP}"
!define MUI_WELCOMEPAGE_TEXT "${WELCOME_BUILD}VRC Waypoint brings you and your friends into the same VRChat instance. It installs for your Windows user only and updates itself, so you only need this installer once."
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APPEXE}"
!define MUI_FINISHPAGE_RUN_TEXT "Start ${APP}"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; Ask before closing a running copy (never closes anything else).
!macro CLOSE_RUNNING ID
  retry_${ID}:
  ; exit code 0 = a process with that name was found
  nsExec::ExecToStack '"$SYSDIR\cmd.exe" /c ""$SYSDIR\tasklist.exe" /FI "IMAGENAME eq ${APPEXE}" /NH | "$SYSDIR\find.exe" /I "${APPEXE}""'
  Pop $0
  Pop $1
  ${If} $0 == 0
    MessageBox MB_OKCANCEL|MB_ICONINFORMATION "${APP} is running. Click OK to close it and continue." IDOK close_${ID}
    Abort
    close_${ID}:
    nsExec::Exec '"$SYSDIR\taskkill.exe" /IM ${APPEXE}'
    Sleep 1500
    nsExec::Exec '"$SYSDIR\taskkill.exe" /F /IM ${APPEXE}'
    Sleep 500
    Goto retry_${ID}
  ${EndIf}
!macroend

Function .onInit
  ; WebView2 runtime (built into Windows 11 and current Windows 10)
  ReadRegStr $0 HKLM "SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\${WEBVIEW2_GUID}" "pv"
  ${If} $0 == ""
    ReadRegStr $0 HKCU "Software\Microsoft\EdgeUpdate\Clients\${WEBVIEW2_GUID}" "pv"
  ${EndIf}
  ${If} $0 == ""
  ${OrIf} $0 == "0.0.0.0"
    MessageBox MB_YESNO|MB_ICONEXCLAMATION "${APP} needs the Microsoft Edge WebView2 Runtime, which is missing.$\r$\n$\r$\nOpen Microsoft's download page now? (Install it, then run this installer again.)" IDNO +2
    ExecShell "open" "https://developer.microsoft.com/microsoft-edge/webview2/#download"
    Abort
  ${EndIf}
FunctionEnd

Section "${APP}" SecApp
  SectionIn RO
  !insertmacro CLOSE_RUNNING i
  SetOutPath "$INSTDIR"
  Delete "$INSTDIR\${APPEXE}.old"
  Delete "$INSTDIR\${APPEXE}.new"
  Delete "$INSTDIR\${APPEXE}.part"
  File "/oname=${APPEXE}" "${EXE}"
  File "/oname=WebView2Loader.dll" "${DLL}"
!ifdef CHANNEL
  ; tells the app to use its own VRCWaypoint-Dev data (see sys::data_name)
  File "/oname=dev.ico" "${ICONFILE}"
  FileOpen $0 "$INSTDIR\dev.channel" w
  FileClose $0
!endif
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateShortcut "$SMPROGRAMS\${APP}.lnk" "$INSTDIR\${APPEXE}" "" "${SHORTICON}" 0

  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${APP}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${VERSION} (${BUILD})"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "VRC Waypoint"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "${SHORTICON}"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
SectionEnd

Section "Desktop shortcut" SecDesktop
  CreateShortcut "$DESKTOP\${APP}.lnk" "$INSTDIR\${APPEXE}" "" "${SHORTICON}" 0
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecApp} "The app (required)."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} "A shortcut on your desktop."
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Section "Uninstall"
  !insertmacro CLOSE_RUNNING u

  ; 1. Put the player's own Steam launch options back (the app does it; it never closes Steam).
  ;    Exit code 10 = Steam is open and cannot take the change: the player closes Steam, or skips.
  StrCpy $R1 ""
  IfSilent +3
  MessageBox MB_YESNO|MB_ICONQUESTION "Also delete your ${APP} settings and hubs from this PC?$\r$\n$\r$\nChoose No to keep them for a later reinstall. Saved logins are removed either way." IDNO +2
  StrCpy $R1 " --delete-data"
  restore_again:
  IfFileExists "$INSTDIR\${APPEXE}" 0 restore_done
  nsExec::Exec '"$INSTDIR\${APPEXE}" --uninstall-cleanup$R1'
  Pop $0
  ${If} $0 == 0
    Goto restore_done
  ${EndIf}
  IfSilent restore_done
  ${If} $0 == 10
    MessageBox MB_ABORTRETRYIGNORE|MB_ICONEXCLAMATION "Steam is open, and ${APP} never closes Steam for you.$\r$\n$\r$\nClose Steam, then click Retry to put your original VRChat launch options back.$\r$\nIgnore keeps ${APP}'s launch options in Steam (you can remove them in Steam: VRChat > Properties > Launch Options).$\r$\nAbort stops the uninstall." IDRETRY restore_again IDIGNORE restore_done
    Abort
  ${Else}
    MessageBox MB_OKCANCEL|MB_ICONEXCLAMATION "${APP} could not clean up its settings (code $0). Your Steam launch options and settings were left as they are.$\r$\n$\r$\nClick OK to uninstall anyway, or Cancel to stop." IDOK restore_done
    Abort
  ${EndIf}
  restore_done:

  ; 2. The app and its shortcuts.
  Delete "$INSTDIR\${APPEXE}"
  Delete "$INSTDIR\WebView2Loader.dll"
  Delete "$INSTDIR\${APPEXE}.old"
  Delete "$INSTDIR\${APPEXE}.new"
  Delete "$INSTDIR\${APPEXE}.part"
  Delete "$INSTDIR\Uninstall.exe"
  Delete "$INSTDIR\dev.channel"
  Delete "$INSTDIR\dev.ico"
  ; browser data of the app's window (cache, local storage)
  RMDir /r "$INSTDIR\${APPEXE}.WebView2"
  IfFileExists "$LOCALAPPDATA\${APPEXE}\EBWebView\*.*" 0 +2
  RMDir /r "$LOCALAPPDATA\${APPEXE}"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\${APP}.lnk"
  Delete "$DESKTOP\${APP}.lnk"
  DeleteRegKey HKCU "${UNINST_KEY}"
  ; Start-with-Windows entry (also removed by the cleanup step; this covers a missing exe)
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${KEYNAME}"
  ; vrcwaypoint:// invite links, only if they open this copy (the app registers them itself)
  ReadRegStr $0 HKCU "Software\Classes\vrcwaypoint\shell\open\command" ""
  ${If} $0 == '"$INSTDIR\${APPEXE}" "%1"'
    DeleteRegKey HKCU "Software\Classes\vrcwaypoint"
  ${EndIf}
SectionEnd
