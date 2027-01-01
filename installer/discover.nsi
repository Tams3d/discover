; Discover installer (NSIS 3, MUI2 wizard)
;
; Build:
;   cargo build --release
;   mkdir dist
;   makensis /DVERSION=0.1.0 installer\discover.nsi
;
; Pre-releases also need a numeric BASEVERSION:
;   makensis /DVERSION=0.2.0-rc.1 /DBASEVERSION=0.2.0 installer\discover.nsi
;
; NSIS is zlib-licensed (OSI approved).

Unicode true
ManifestDPIAware true
CRCCheck on
SetCompressor /SOLID lzma

!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"
!include "nsDialogs.nsh"
!include "Sections.nsh"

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
!define APP_ICON "..\assets\discover.ico"
!define APP_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Discover"
!define RUN_KEY "Software\Microsoft\Windows\CurrentVersion\Run"
!define APP_REPOSITORY "https://github.com/Tams3d/discover"

Var RemoveData
Var RemoveDataCheckbox

Name "${APP_NAME}"
!system 'if not exist "..\dist" mkdir "..\dist"'
OutFile "..\dist\Discover-${VERSION}-Setup.exe"
InstallDir "$LOCALAPPDATA\Programs\Discover"
InstallDirRegKey HKCU "${APP_KEY}" "InstallLocation"
RequestExecutionLevel user
ShowInstDetails show
ShowUninstDetails show
BrandingText "${APP_NAME} ${VERSION} | ${APP_PUBLISHER}"

; Wizard look
!define MUI_ICON "${APP_ICON}"
!define MUI_UNICON "${APP_ICON}"
!define MUI_ABORTWARNING
!define MUI_UNABORTWARNING
!define MUI_HEADERIMAGE
!define MUI_HEADERIMAGE_BITMAP "..\assets\header.bmp"
!define MUI_WELCOMEFINISHPAGE_BITMAP "..\assets\welcome.bmp"

!define MUI_WELCOMEPAGE_TITLE "Welcome to ${APP_NAME} ${VERSION}"
!define MUI_WELCOMEPAGE_TEXT "A fast launcher for your apps and files.$\r$\n$\r$\nSetup installs ${APP_NAME} for your user only, so no administrator rights are needed.$\r$\n$\r$\n${APP_NAME} runs on your device with no network features or telemetry."

!define MUI_FINISHPAGE_TITLE "${APP_NAME} is ready"
!define MUI_FINISHPAGE_TEXT "${APP_NAME} runs in the background once started. Press Ctrl+Space to show it."
!define MUI_FINISHPAGE_LINK "Star Discover on GitHub"
!define MUI_FINISHPAGE_LINK_LOCATION "${APP_REPOSITORY}"
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP_EXE}"
!define MUI_FINISHPAGE_RUN_TEXT "Start ${APP_NAME}"
!define MUI_FINISHPAGE_NOREBOOTSUPPORT

!insertmacro MUI_PAGE_WELCOME
!define MUI_LICENSEPAGE_CHECKBOX
!define MUI_LICENSEPAGE_CHECKBOX_TEXT "I accept the license terms"
!define MUI_PAGE_CUSTOMFUNCTION_SHOW LicensePageShow
!insertmacro MUI_PAGE_LICENSE "..\LICENSE"
!define MUI_PAGE_CUSTOMFUNCTION_SHOW ComponentsPageShow
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
UninstPage custom un.RemoveDataPageCreate un.RemoveDataPageLeave
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

; Version resource (must follow MUI_LANGUAGE)
VIProductVersion "${BASEVERSION}.0"
VIFileVersion "${BASEVERSION}.0"
VIAddVersionKey /LANG=${LANG_ENGLISH} "ProductName" "${APP_NAME}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "CompanyName" "${APP_PUBLISHER}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileDescription" "${APP_NAME} installer"
VIAddVersionKey /LANG=${LANG_ENGLISH} "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=${LANG_ENGLISH} "LegalCopyright" "Apache-2.0"

; Close a running copy so its exe can be replaced or deleted
!macro DEFINE_CLOSE_APP un
Function ${un}CloseApp
  IfFileExists "$INSTDIR\${APP_EXE}" 0 done
  ClearErrors
  FileOpen $0 "$INSTDIR\${APP_EXE}" a
  IfErrors 0 unlocked
  MessageBox MB_OKCANCEL|MB_ICONEXCLAMATION "${APP_NAME} is running. Select OK to close it and continue." /SD IDOK IDOK close
  Abort
  close:
  nsExec::Exec '"$SYSDIR\taskkill.exe" /F /IM ${APP_EXE}'
  Pop $0
  Sleep 1000
  ClearErrors
  FileOpen $0 "$INSTDIR\${APP_EXE}" a
  IfErrors 0 unlocked
  MessageBox MB_OK|MB_ICONSTOP "Could not close ${APP_NAME}. Exit it from the tray and run this again." /SD IDOK
  Abort
  unlocked:
  FileClose $0
  done:
FunctionEnd
!macroend
!insertmacro DEFINE_CLOSE_APP ""
!insertmacro DEFINE_CLOSE_APP "un."

; Install
; Optional features run from most to least useful; the disabled core entry stays last

Section "Start with Windows" SEC_STARTUP
  WriteRegStr HKCU "${RUN_KEY}" "${APP_NAME}" '"$INSTDIR\${APP_EXE}"'
SectionEnd

Section "Start Menu shortcut" SEC_STARTMENU
  CreateDirectory "$SMPROGRAMS\${APP_NAME}"
  CreateShortcut "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}"
SectionEnd

Section "Desktop shortcut" SEC_DESKTOP
  CreateShortcut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}"
SectionEnd

Section "Discover (required)" SEC_CORE
  SectionIn RO
  Call CloseApp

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
  WriteRegStr HKCU "${APP_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${APP_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${APP_KEY}" "NoRepair" 1

  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "${APP_KEY}" "EstimatedSize" "$0"
SectionEnd

; Apply unticked options on reinstall
Section "-Apply choices"
  ${IfNot} ${SectionIsSelected} ${SEC_STARTMENU}
    Delete "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk"
    RMDir "$SMPROGRAMS\${APP_NAME}"
  ${EndIf}
  ${IfNot} ${SectionIsSelected} ${SEC_DESKTOP}
    Delete "$DESKTOP\${APP_NAME}.lnk"
  ${EndIf}
  ${IfNot} ${SectionIsSelected} ${SEC_STARTUP}
    DeleteRegValue HKCU "${RUN_KEY}" "${APP_NAME}"
  ${EndIf}
SectionEnd

; On upgrade, tick only what the user currently has
Function .onInit
  SetShellVarContext current
  ; Desktop shortcut is opt-in on a fresh install
  !insertmacro UnselectSection ${SEC_DESKTOP}
  ReadRegStr $0 HKCU "${APP_KEY}" "InstallLocation"
  ${If} $0 != ""
    ${IfNot} ${FileExists} "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk"
      !insertmacro UnselectSection ${SEC_STARTMENU}
    ${EndIf}
    ${If} ${FileExists} "$DESKTOP\${APP_NAME}.lnk"
      !insertmacro SelectSection ${SEC_DESKTOP}
    ${EndIf}
    ReadRegStr $0 HKCU "${RUN_KEY}" "${APP_NAME}"
    ${If} $0 == ""
      !insertmacro UnselectSection ${SEC_STARTUP}
    ${EndIf}
  ${EndIf}
FunctionEnd

; Move focus to the checkbox so the license box shows no blinking cursor
Function LicensePageShow
  FindWindow $0 "#32770" "" $HWNDPARENT
  GetDlgItem $1 $0 1034
  ; WM_NEXTDLGCTL (0x28) sets dialog focus
  SendMessage $HWNDPARENT 0x28 $1 1
FunctionEnd

; Clear the components tree's default selection so no row stays highlighted
Function ComponentsPageShow
  ; TVM_SELECTITEM (0x110B) with TVGN_CARET (9) and a null item
  SendMessage $mui.ComponentsPage.Components 0x110B 9 0
FunctionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_STARTUP} "Runs at sign in. You can change this later from the tray menu."
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_STARTMENU} "Lets you find the app from Start."
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_DESKTOP} "Opens the app with a double click."
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_CORE} "The app and its uninstaller."
!insertmacro MUI_FUNCTION_DESCRIPTION_END

; Uninstall

Function un.onInit
  SetShellVarContext current
  StrCpy $RemoveData 0
FunctionEnd

Function un.RemoveDataPageCreate
  !insertmacro MUI_HEADER_TEXT "Almost done" "Choose what to remove"
  nsDialogs::Create 1018
  Pop $0
  ${If} $0 == error
    Abort
  ${EndIf}
  ${NSD_CreateCheckbox} 0 0 100% 12u "Also remove the index cache, launch history and logs"
  Pop $RemoveDataCheckbox
  ; Destructive opt-in: data is kept unless the user ticks this box
  ${NSD_SetFocus} $RemoveDataCheckbox
  nsDialogs::Show
FunctionEnd

Function un.RemoveDataPageLeave
  ${NSD_GetState} $RemoveDataCheckbox $RemoveData
FunctionEnd

Section "Uninstall"
  Call un.CloseApp

  ; Only remove the startup entry when it points at this installation
  ReadRegStr $0 HKCU "${RUN_KEY}" "${APP_NAME}"
  ${If} $0 == '"$INSTDIR\${APP_EXE}"'
    DeleteRegValue HKCU "${RUN_KEY}" "${APP_NAME}"
  ${EndIf}

  Delete "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk"
  RMDir "$SMPROGRAMS\${APP_NAME}"
  Delete "$DESKTOP\${APP_NAME}.lnk"

  Delete "$INSTDIR\${APP_EXE}"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"

  ; The checkbox on the previous page decides; silent uninstall and an
  ; unchecked box keep data
  ${If} $RemoveData == 1
    RMDir /r "$LOCALAPPDATA\Discover"
  ${EndIf}

  DeleteRegKey HKCU "${APP_KEY}"
SectionEnd
