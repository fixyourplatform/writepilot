; WritePilot installer: per user, no administrator rights, the same folder, Start menu entry,
; uninstall entry and data folders as the installer of the earlier releases. Built by the release build:
;   makensis /DVERSION=<x.y.z> /DSRC=<folder with the program> /DOUTFILE=<setup.exe> writepilot.nsi
; SRC holds what the portable folder holds without portable.txt and README.txt: writepilot.exe, writepilot-engine.exe,
; libs\, fonts\, ui\.
; /S /STAGE: the self-update of an installed copy. The installer, downloaded and checked by the running
; program into <install folder>\.update\, only unpacks the program into .update\new\WritePilot\ next to itself: it ends
; no process and writes no registry key or shortcut. The program then replaces its files by the journal and rolls
; back on failure, as a portable folder does.
Unicode true
ManifestDPIAware true
SetCompressor /SOLID lzma
RequestExecutionLevel user

!ifndef VERSION | SRC | OUTFILE
  !error "VERSION, SRC and OUTFILE are defined by the release build"
!endif

!define PRODUCT "WritePilot"
!define EXE "writepilot.exe"
; The key that remembers the installation folder and the uninstall entry, as before (manufacturer "writepilot").
!define PRODUCTKEY "Software\writepilot\${PRODUCT}"
!define UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT}"
; The data folders of the program (host::data_dirs): removed only when the user asks for it.
!define DATADIR "app.writepilot"

!include MUI2.nsh
!include LogicLib.nsh
!include FileFunc.nsh

Name "${PRODUCT}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\${PRODUCT}"
InstallDirRegKey HKCU "${PRODUCTKEY}" ""
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${PRODUCT}"
VIAddVersionKey "FileDescription" "${PRODUCT} installer"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" ""

!define MUI_ICON "..\icons\icon.ico"
!define MUI_UNICON "..\icons\icon.ico"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\${EXE}"
!define MUI_FINISHPAGE_SHOWREADME
!define MUI_FINISHPAGE_SHOWREADME_TEXT "Create a desktop shortcut"
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION DesktopShortcut
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; The program's processes (main, window process, engine) hold their files: ask, then end them. Silent: end them.
!macro CloseProgram un
Function ${un}CloseProgram
  nsExec::ExecToStack 'tasklist /FI "IMAGENAME eq ${EXE}" /FO CSV /NH'
  Pop $0
  Pop $1
  ${If} $0 == 0
  ${AndIf} $1 != ""
    StrCpy $2 $1 1
    ${If} $2 == '"'
      ${IfNot} ${Silent}
        MessageBox MB_OKCANCEL|MB_ICONINFORMATION "${PRODUCT} is running. Click OK to close it and continue." IDOK +2
        Abort
      ${EndIf}
      nsExec::Exec 'taskkill /F /T /IM ${EXE}'
      Pop $0
    ${EndIf}
  ${EndIf}
  nsExec::Exec 'taskkill /F /IM WritePilot.UI.exe'
  Pop $0
  nsExec::Exec 'taskkill /F /IM writepilot-engine.exe'
  Pop $0
  Sleep 500
FunctionEnd
!macroend
!insertmacro CloseProgram ""
!insertmacro CloseProgram "un."

Function DesktopShortcut
  CreateShortCut "$DESKTOP\${PRODUCT}.lnk" "$INSTDIR\${EXE}"
FunctionEnd

Var Stage

Function .onInit
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/STAGE" $1
  ${IfNot} ${Errors}
    StrCpy $Stage 1
  ${EndIf}
FunctionEnd

Section "Install"
  ${If} $Stage == 1
    RMDir /r "$EXEDIR\new"
    SetOutPath "$EXEDIR\new\${PRODUCT}"
    File /r "${SRC}\*.*"
    WriteUninstaller "$EXEDIR\new\${PRODUCT}\uninstall.exe"
    ; the version of the uninstall entry: the program writes it after the new version confirmed its start
    Return
  ${EndIf}
  Call CloseProgram
  SetOutPath "$INSTDIR"
  ; A new version must not keep window-process files of the old one.
  RMDir /r "$INSTDIR\ui"
  File /r "${SRC}\*.*"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateShortCut "$SMPROGRAMS\${PRODUCT}.lnk" "$INSTDIR\${EXE}"

  WriteRegStr HKCU "${PRODUCTKEY}" "" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayName" "${PRODUCT}"
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayIcon" "$\"$INSTDIR\${EXE}$\""
  WriteRegStr HKCU "${UNINSTKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTKEY}" "Publisher" "writepilot"
  WriteRegStr HKCU "${UNINSTKEY}" "InstallLocation" "$\"$INSTDIR$\""
  WriteRegStr HKCU "${UNINSTKEY}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
  WriteRegStr HKCU "${UNINSTKEY}" "QuietUninstallString" "$\"$INSTDIR\uninstall.exe$\" /S"
  WriteRegDWORD HKCU "${UNINSTKEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTKEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  WriteRegDWORD HKCU "${UNINSTKEY}" "EstimatedSize" $0
SectionEnd

Var DeleteData

Function un.onInit
  StrCpy $DeleteData 0
  ${IfNot} ${Silent}
    MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 "Also delete the settings, statistics and downloaded models of ${PRODUCT}?" IDNO +2
    StrCpy $DeleteData 1
  ${EndIf}
FunctionEnd

Section "Uninstall"
  Call un.CloseProgram
  Delete "$INSTDIR\${EXE}"
  Delete "$INSTDIR\writepilot-engine.exe"
  ; libs\ whole: the CUDA libraries the first run downloads there are not among the installed files.
  RMDir /r "$INSTDIR\libs"
  RMDir /r "$INSTDIR\fonts"
  RMDir /r "$INSTDIR\ui"
  Delete "$INSTDIR\uninstall.exe"
  ; skills.json (the user's Rewrite instructions) stays, and with it the folder; otherwise the empty folder goes.
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\${PRODUCT}.lnk"
  Delete "$DESKTOP\${PRODUCT}.lnk"
  ${If} $DeleteData == 1
    RMDir /r "$APPDATA\${DATADIR}"
    RMDir /r "$LOCALAPPDATA\${DATADIR}"
  ${EndIf}
  DeleteRegKey HKCU "${UNINSTKEY}"
  DeleteRegKey HKCU "${PRODUCTKEY}"
  DeleteRegKey /ifempty HKCU "Software\writepilot"
SectionEnd
