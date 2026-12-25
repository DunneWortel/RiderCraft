; The Windows installer. build.ps1 makes it.
;
; Silent: RiderCraft-setup.exe /S [/DESKTOP] [/PATH] [/OPENWITH] [/D=C:\some\folder]
; /D= has to be last and takes no quotes. An upgrade keeps the choices of the version before it.
; The exit code is 0 if all went well, 1 if cancelled, 2 if it could not be done. The uninstaller also takes
; /S, but goes on in a copy of itself, so its exit code says nothing.

Unicode true
SetCompressor /SOLID lzma
ManifestDPIAware true
RequestExecutionLevel user

!include LogicLib.nsh
!include FileFunc.nsh
!include MUI2.nsh
!include Sections.nsh
!include WinVer.nsh
!include x64.nsh

; The version is the one Cargo gave the program.
!getdllversion /productversion "..\target\release\ridercraft.exe" V
!define VERSION "${V1}.${V2}.${V3}"

!define UNINSTALLER "Uninstall RiderCraft.exe"
; What Windows lists as an installed app. It also holds which choices were made.
!define KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\RiderCraft"
!define FILE_TYPE "RiderCraft.Project"

Name "RiderCraft"
OutFile "..\target\RiderCraft-${VERSION}-setup.exe"
InstallDir "$LOCALAPPDATA\Programs\RiderCraft"
InstallDirRegKey HKCU "${KEY}" "InstallLocation"
BrandingText "RiderCraft ${VERSION}"
VIProductVersion "${V1}.${V2}.${V3}.${V4}"
VIAddVersionKey "ProductName" "RiderCraft"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "FileDescription" "RiderCraft installer"
VIAddVersionKey "LegalCopyright" "DunneWortel and the RiderCraft contributors"

!define MUI_ICON "..\assets\app-icon\ridercraft.ico"
!define MUI_UNICON "..\assets\app-icon\ridercraft.ico"
!define MUI_ABORTWARNING
!define MUI_COMPONENTSPAGE_SMALLDESC
!define MUI_FINISHPAGE_RUN "$INSTDIR\ridercraft.exe"

!insertmacro MUI_PAGE_COMPONENTS
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE CheckFolder
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; Used by both the installer and the uninstaller

; Stops unless RiderCraft in this folder is closed: Windows locks a program while it runs.
!macro AskToClose FOLDER
  ${DoWhile} ${FileExists} "${FOLDER}\ridercraft.exe"
    ClearErrors
    FileOpen $0 "${FOLDER}\ridercraft.exe" a
    ${IfNot} ${Errors}
      FileClose $0
      ${ExitDo}
    ${EndIf}
    ${If} ${Cmd} `MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "RiderCraft is running, or its files in ${FOLDER} can't be changed.$\n$\nClose RiderCraft and try again." /SD IDCANCEL IDCANCEL`
      SetErrorLevel 2
      Abort
    ${EndIf}
  ${Loop}
!macroend

; Adds a folder to the user's PATH or removes it. $0 is path.ps1's exit code.
; NSIS itself would cut a PATH of more than 1023 characters.
!macro ChangePath WHAT FOLDER
  InitPluginsDir
  File "/oname=$PLUGINSDIR\path.ps1" "path.ps1"
  nsExec::ExecToLog '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$PLUGINSDIR\path.ps1" ${WHAT} "${FOLDER}"'
  Pop $0
  ${If} $0 == 0
    SendMessage ${HWND_BROADCAST} ${WM_SETTINGCHANGE} 0 "STR:Environment" /TIMEOUT=1000
  ${EndIf}
!macroend

; Takes back what was chosen when RiderCraft was installed in this folder.
!macro UndoChoices FOLDER
  ReadRegDWORD $1 HKCU "${KEY}" "DesktopShortcut"
  ${If} $1 == 1
    Delete "$DESKTOP\RiderCraft.lnk"
    DeleteRegValue HKCU "${KEY}" "DesktopShortcut"
  ${EndIf}
  ReadRegDWORD $1 HKCU "${KEY}" "InPath"
  ${If} $1 == 1
    !insertmacro ChangePath remove "${FOLDER}"
    ${If} $0 == 0
      DeleteRegValue HKCU "${KEY}" "InPath"
    ${Else}
      MessageBox MB_OK|MB_ICONEXCLAMATION "${FOLDER} could not be removed from your PATH." /SD IDOK
    ${EndIf}
  ${EndIf}
  ReadRegDWORD $1 HKCU "${KEY}" "OpenWith"
  ${If} $1 == 1
    !insertmacro RemoveFileType ".sln"
    !insertmacro RemoveFileType ".slnx"
    !insertmacro RemoveFileType ".csproj"
    !insertmacro RemoveFileType ".uproject"
    DeleteRegKey HKCU "Software\Classes\${FILE_TYPE}"
    DeleteRegValue HKCU "${KEY}" "OpenWith"
    ${RefreshShellIcons}
  ${EndIf}
!macroend

; Only "Open with" gets a line. The program that opens such files by default stays.
!macro AddFileType EXTENSION
  WriteRegStr HKCU "Software\Classes\${EXTENSION}\OpenWithProgids" "${FILE_TYPE}" ""
!macroend

!macro RemoveFileType EXTENSION
  DeleteRegValue HKCU "Software\Classes\${EXTENSION}\OpenWithProgids" "${FILE_TYPE}"
  DeleteRegKey /ifempty HKCU "Software\Classes\${EXTENSION}\OpenWithProgids"
  DeleteRegKey /ifempty HKCU "Software\Classes\${EXTENSION}"
!macroend

; By name, and the folder only if nothing else is in it. Keep the names of files that a later version
; no longer has.
!macro DeleteFiles FOLDER
  Delete "${FOLDER}\ridercraft.exe"
  Delete "${FOLDER}\vcruntime140.dll"
  Delete "${FOLDER}\LICENSE-MIT.txt"
  Delete "${FOLDER}\LICENSE-APACHE.txt"
  Delete "${FOLDER}\THIRD-PARTY.txt"
  Delete "${FOLDER}\${UNINSTALLER}"
  RMDir "${FOLDER}"
!macroend

; The installer

Section "RiderCraft" Program
  SectionIn RO
  SetErrorLevel 0
  ClearErrors
  SetOutPath "$INSTDIR"
  GetTempFileName $0 "$INSTDIR"
  ${If} ${Errors}
    SetErrorLevel 2
    Abort "The files could not be written to $INSTDIR."
  ${EndIf}
  Delete $0

  ; Before the new files are there: the old folder can be this one, written differently.
  ReadRegStr $2 HKCU "${KEY}" "InstallLocation"
  ${If} $2 != ""
    !insertmacro UndoChoices $2
    ${If} $2 != $INSTDIR
      !insertmacro DeleteFiles $2
    ${EndIf}
  ${EndIf}

  ClearErrors
  File "..\target\release\ridercraft.exe"
  File "${VCRUNTIME}"
  File "/oname=LICENSE-MIT.txt" "..\LICENSE-MIT"
  File "/oname=LICENSE-APACHE.txt" "..\LICENSE-APACHE"
  File "..\target\THIRD-PARTY.txt"
  WriteUninstaller "$INSTDIR\${UNINSTALLER}"
  ${If} ${Errors}
    SetErrorLevel 2
    Abort "The files could not be written to $INSTDIR."
  ${EndIf}

  WriteRegStr HKCU "${KEY}" "DisplayName" "RiderCraft"
  WriteRegStr HKCU "${KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${KEY}" "DisplayIcon" "$INSTDIR\ridercraft.exe"
  WriteRegStr HKCU "${KEY}" "Publisher" "DunneWortel and the RiderCraft contributors"
  WriteRegStr HKCU "${KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${KEY}" "UninstallString" '"$INSTDIR\${UNINSTALLER}"'
  WriteRegStr HKCU "${KEY}" "QuietUninstallString" '"$INSTDIR\${UNINSTALLER}" /S'
  WriteRegDWORD HKCU "${KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${KEY}" "NoRepair" 1
  SectionGetSize ${Program} $0
  WriteRegDWORD HKCU "${KEY}" "EstimatedSize" $0

  CreateShortcut "$SMPROGRAMS\RiderCraft.lnk" "$INSTDIR\ridercraft.exe"
SectionEnd

Section /o "Desktop shortcut" DesktopShortcut
  CreateShortcut "$DESKTOP\RiderCraft.lnk" "$INSTDIR\ridercraft.exe"
  WriteRegDWORD HKCU "${KEY}" "DesktopShortcut" 1
SectionEnd

Section /o "Add to PATH" InPath
  !insertmacro ChangePath add "$INSTDIR"
  ${If} $0 == 0
    WriteRegDWORD HKCU "${KEY}" "InPath" 1
  ${ElseIf} $0 != 3 ; 3: it was there already, so it is not ours to remove
    MessageBox MB_OK|MB_ICONEXCLAMATION "$INSTDIR could not be added to your PATH, which was left as it is." /SD IDOK
  ${EndIf}
SectionEnd

Section /o "$\"Open with$\" for projects" OpenWith
  WriteRegStr HKCU "Software\Classes\${FILE_TYPE}" "" "Solution or project"
  WriteRegStr HKCU "Software\Classes\${FILE_TYPE}\DefaultIcon" "" "$INSTDIR\ridercraft.exe,0"
  WriteRegStr HKCU "Software\Classes\${FILE_TYPE}\shell\open\command" "" '"$INSTDIR\ridercraft.exe" "%1"'
  !insertmacro AddFileType ".sln"
  !insertmacro AddFileType ".slnx"
  !insertmacro AddFileType ".csproj"
  !insertmacro AddFileType ".uproject"
  WriteRegDWORD HKCU "${KEY}" "OpenWith" 1
  ${RefreshShellIcons}
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${Program} "The IDE with its debugger, and a shortcut in the Start menu."
  !insertmacro MUI_DESCRIPTION_TEXT ${DesktopShortcut} "Put a shortcut on the desktop."
  !insertmacro MUI_DESCRIPTION_TEXT ${InPath} "Lets you type ridercraft in a new terminal."
  !insertmacro MUI_DESCRIPTION_TEXT ${OpenWith} "List RiderCraft under Open with for .sln, .slnx, .csproj and .uproject files. What opens them now stays the default."
!insertmacro MUI_FUNCTION_DESCRIPTION_END

; Ticks a choice that the version before had, or that the command line asks for.
!macro Tick SECTION SWITCH
  ReadRegDWORD $1 HKCU "${KEY}" "${SECTION}"
  ClearErrors
  ${GetOptions} $0 "${SWITCH}" $2
  ${IfNot} ${Errors}
  ${OrIf} $1 == 1
    !insertmacro SelectSection ${${SECTION}}
  ${EndIf}
!macroend

Function .onInit
  ${IfNot} ${RunningX64}
  ${OrIfNot} ${AtLeastWin10}
    MessageBox MB_OK|MB_ICONSTOP "RiderCraft needs a 64-bit Windows 10 or newer." /SD IDOK
    SetErrorLevel 2
    Abort
  ${EndIf}
  ${GetParameters} $0
  !insertmacro Tick DesktopShortcut "/DESKTOP"
  !insertmacro Tick InPath "/PATH"
  !insertmacro Tick OpenWith "/OPENWITH"
  ${If} ${Silent}
    Call CheckFolder
  ${EndIf}
FunctionEnd

; Only an empty folder or one with RiderCraft in it is used, so that no file of somebody else is overwritten.
Function CheckFolder
  ${DirState} "$INSTDIR" $0
  ${If} $0 == 1
  ${AndIfNot} ${FileExists} "$INSTDIR\ridercraft.exe"
    MessageBox MB_OK|MB_ICONEXCLAMATION "$INSTDIR has other files in it. Choose an empty folder." /SD IDOK
    SetErrorLevel 2
    Abort
  ${EndIf}
  !insertmacro AskToClose $INSTDIR
  ReadRegStr $2 HKCU "${KEY}" "InstallLocation"
  !insertmacro AskToClose $2
FunctionEnd

; The uninstaller

Function un.onInit
  !insertmacro AskToClose $INSTDIR
FunctionEnd

Section "Uninstall"
  !insertmacro UndoChoices $INSTDIR
  Delete "$SMPROGRAMS\RiderCraft.lnk"
  !insertmacro DeleteFiles $INSTDIR
  DeleteRegKey HKCU "${KEY}"

  ${If} ${FileExists} "$LOCALAPPDATA\RiderCraft\*.*"
  ${AndIf} ${Cmd} `MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 "Also delete your settings, plugins and all else that RiderCraft kept in $LOCALAPPDATA\RiderCraft?" /SD IDNO IDYES`
    RMDir /r "$LOCALAPPDATA\RiderCraft"
  ${EndIf}
SectionEnd
