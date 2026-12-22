; Discover installer (NSIS 3, MUI2 wizard)
;
; Build:
;   cargo build --release
;   makensis /DVERSION=0.1.0 installer\discover.nsi
;
; NSIS is zlib-licensed (OSI approved).

Unicode true
ManifestDPIAware true
CRCCheck on

!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"
!include "nsDialogs.nsh"

!ifndef VERSION
  !define VERSION "0.0.0"
!endif
; Numeric version for the resource block: pre-release suffixes are not numeric
!ifndef BASEVERSION
  !define BASEVERSION "${VERSION}"
!endif

!define APP_NAME "Discover"
!define APP_PUBLISHER "TAMILSELVAN (Tams3d)"
!define APP_EXE "discover.exe"
!define APP_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Discover"
!define RUN_KEY "Software\Microsoft\Windows\CurrentVersion\Run"
!define APP_REPOSITORY "https://github.com/Tams3d/discover"

Var RemoveData
Var RemoveDataCheckbox

VIProductVersion "${BASEVERSION}.0"
VIAddVersionKey "ProductName" "${APP_NAME}"
VIAddVersionKey "CompanyName" "${APP_PUBLISHER}"
VIAddVersionKey "FileDescription" "${APP_NAME} installer"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "Apache-2.0"

Name "${APP_NAME}"
OutFile "..\dist\Discover-${VERSION}-Setup.exe"
InstallDir "$LOCALAPPDATA\Programs\Discover"
InstallDirRegKey HKCU "${APP_KEY}" "InstallLocation"
RequestExecutionLevel user
SetCompressor /SOLID lzma
ShowInstDetails show
ShowUninstDetails show
BrandingText "${APP_NAME} ${VERSION} - ${APP_PUBLISHER}"

; Wizard look

!define MUI_ABORTWARNING
!define MUI_HEADERIMAGE
!define MUI_HEADERIMAGE_BITMAP "assets\header.bmp"
!define MUI_WELCOMEFINISHPAGE_BITMAP "assets\welcome.bmp"

!define MUI_WELCOMEPAGE_TITLE "Welcome to ${APP_NAME} ${VERSION}"
!define MUI_WELCOMEPAGE_TEXT "A fast launcher for your apps and files.$\r$\n$\r$\nSetup installs ${APP_NAME} for your user only, so no administrator rights are needed, and takes less than a minute."

!define MUI_LICENSEPAGE_CHECKBOX

; Best effort: tick the acceptance box so Next is ready immediately. If the
; control id ever changes, nothing happens and the box stays manual.
!define MUI_PAGE_CUSTOMFUNCTION_SHOW LicensePageShow

!define MUI_FINISHPAGE_TITLE "${APP_NAME} is ready"
!define MUI_FINISHPAGE_TEXT "${APP_NAME} keeps running in the background. Press Ctrl+Space to show it."
!define MUI_FINISHPAGE_LINK "Contribute on GitHub"
!define MUI_FINISHPAGE_LINK_LOCATION "${APP_REPOSITORY}"
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP_EXE}"
!define MUI_FINISHPAGE_RUN_TEXT "Start ${APP_NAME}"
!define MUI_FINISHPAGE_NOREBOOTSUPPORT

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "..\LICENSE"
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
UninstPage custom un.RemoveDataPageCreate un.RemoveDataPageLeave
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

Function LicensePageShow
  GetDlgItem $0 $HWNDPARENT 1030
  SendMessage $0 ${BM_CLICK} 0 0
FunctionEnd

; Install

Section "Discover (required)" SEC_CORE
  SectionIn RO
  SetShellVarContext current

  SetOutPath "$INSTDIR"
  File "..\target\release\${APP_EXE}"
  File "..\README.md"
  File "..\LICENSE"

  WriteUninstaller "$INSTDIR\uninstall.exe"

  WriteRegStr HKCU "${APP_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${APP_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${APP_KEY}" "Publisher" "${APP_PUBLISHER}"
  WriteRegStr HKCU "${APP_KEY}" "DisplayIcon" "$INSTDIR\${APP_EXE}"
  WriteRegStr HKCU "${APP_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${APP_KEY}" "URLInfoAbout" "${APP_REPOSITORY}"
  WriteRegStr HKCU "${APP_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKCU "${APP_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${APP_KEY}" "NoRepair" 1

  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  WriteRegDWORD HKCU "${APP_KEY}" "EstimatedSize" "$0"
SectionEnd

Section "Start Menu shortcut" SEC_STARTMENU
  CreateDirectory "$SMPROGRAMS\${APP_NAME}"
  CreateShortcut "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}"
SectionEnd

Section "Desktop shortcut" SEC_DESKTOP
  CreateShortcut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}"
SectionEnd

Section "Start with Windows" SEC_STARTUP
  WriteRegStr HKCU "${RUN_KEY}" "${APP_NAME}" '"$INSTDIR\${APP_EXE}"'
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_CORE} "The launcher itself."
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_STARTMENU} "Add ${APP_NAME} to the Start Menu."
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_DESKTOP} "Add a ${APP_NAME} shortcut to the desktop."
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_STARTUP} "Launch ${APP_NAME} when you sign in. You can change this later from the tray menu."
!insertmacro MUI_FUNCTION_DESCRIPTION_END

; Uninstall

Function un.RemoveDataPageCreate
  !insertmacro MUI_HEADER_TEXT "Almost done" "Choose what to remove"
  nsDialogs::Create 1018
  Pop $0
  ${If} $0 == error
    Abort
  ${EndIf}
  ${NSD_CreateCheckbox} 0 0 100% 12u "Also remove the index cache, launch history and logs"
  Pop $RemoveDataCheckbox
  ${NSD_Check} $RemoveDataCheckbox
  nsDialogs::Show
FunctionEnd

Function un.RemoveDataPageLeave
  ${NSD_GetState} $RemoveDataCheckbox $RemoveData
FunctionEnd

Section "Uninstall"
  SetShellVarContext current

  ; Only remove the startup entry when it points at this installation
  ReadRegStr $0 HKCU "${RUN_KEY}" "${APP_NAME}"
  StrCmp $0 '"$INSTDIR\${APP_EXE}"' 0 keep_run
  DeleteRegValue HKCU "${RUN_KEY}" "${APP_NAME}"
  keep_run:

  DeleteRegKey HKCU "${APP_KEY}"

  Delete "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk"
  RMDir "$SMPROGRAMS\${APP_NAME}"
  Delete "$DESKTOP\${APP_NAME}.lnk"

  Delete "$INSTDIR\${APP_EXE}"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"

  ; The checkbox on the previous page decides; a silent uninstall keeps data
  ${If} $RemoveData == 1
    RMDir /r "$LOCALAPPDATA\Discover"
  ${EndIf}
SectionEnd
