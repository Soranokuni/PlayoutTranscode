; PlayoutTranscode-Setup.exe: installs and upgrades on an x64 broadcast PC. Made by scripts\build-installer.ps1.
;
; This file only carries the files and asks the questions. What happens to the service, the old files
; and the data is in install.ps1, which is tested without installing anything (scripts\test-installer.ps1).
;
; Silent: /S, and /D=<folder> as the last one. If an encode runs, or the channel may be on air, a silent
; one changes nothing and ends with 10, unless /YES is there too. The other exit codes are in install.ps1.
; uninstall.exe /S keeps the settings and the database; with /PURGE they go too. The media never do.

Unicode true
!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"
!include "x64.nsh"

!define PRODUCT_NAME "PlayoutTranscode"
!define PRODUCT_VERSION "4.0.0-alpha.0"
!define PRODUCT_PUBLISHER "PlayoutTranscode"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT_NAME}"
!define SERVICE_KEY "SYSTEM\CurrentControlSet\Services\${PRODUCT_NAME}"

Name "${PRODUCT_NAME} ${PRODUCT_VERSION}"
OutFile "..\dist\PlayoutTranscode-Setup-${PRODUCT_VERSION}-x64.exe"
RequestExecutionLevel admin
SetCompressor /SOLID lzma
SetCompressorDictSize 64
ShowInstDetails show
ShowUninstDetails show
BrandingText " "

Var Said
Var Code
Var Lang
Var Yes
Var Purge

!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_TEXT "$Said"
!define MUI_FINISHPAGE_TEXT_LARGE
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
; The language of Windows, if it is one of these, and else the first.
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Greek"

LangString CODE ${LANG_ENGLISH} "en"
LangString CODE ${LANG_GREEK} "el"
LangString GO_ON ${LANG_ENGLISH} "The service has to stop for a moment. Interrupt now?"
LangString GO_ON ${LANG_GREEK} "Η υπηρεσία πρέπει να σταματήσει για λίγο. Να γίνει τώρα η διακοπή;"
LangString NOT_NOW ${LANG_ENGLISH} "Nothing was changed. Run this again when it can be interrupted."
LangString NOT_NOW ${LANG_GREEK} "Δεν άλλαξε τίποτα. Τρέξε το ξανά όταν μπορεί να γίνει διακοπή."
LangString NO_ROOM ${LANG_ENGLISH} "The new files could not be written. Is the disk full? Nothing was changed."
LangString NO_ROOM ${LANG_GREEK} "Τα νέα αρχεία δεν γράφτηκαν. Μήπως γέμισε ο δίσκος; Δεν άλλαξε τίποτα."
LangString NO_SCRIPT ${LANG_ENGLISH} "PowerShell did not run the installation script. Does a policy of this PC forbid it?"
LangString NO_SCRIPT ${LANG_GREEK} "Το PowerShell δεν έτρεξε το script της εγκατάστασης. Μήπως το απαγορεύει μια πολιτική αυτού του PC;"
LangString NOT_X64 ${LANG_ENGLISH} "This is for 64-bit Windows."
LangString NOT_X64 ${LANG_GREEK} "Αυτό είναι για Windows 64-bit."
LangString PURGE ${LANG_ENGLISH} "Delete the settings, the database (names, trims, ratings) and its backups too?$\r$\n$\r$\nIf you may install it again, answer No. The media and their sidecars are not touched in any case."
LangString PURGE ${LANG_GREEK} "Να σβηστούν και οι ρυθμίσεις, η βάση (ονόματα, trims, αξιολογήσεις) και τα αντίγραφά της;$\r$\n$\r$\nΑν μπορεί να το ξαναβάλεις, απάντησε Όχι. Τα media και τα sidecars τους δεν πειράζονται σε καμία περίπτωση."
LangString REMOVE ${LANG_ENGLISH} "Remove ${PRODUCT_NAME}"
LangString REMOVE ${LANG_GREEK} "Αφαίρεση του ${PRODUCT_NAME}"

!macro FUNCTIONS un
; Runs install.ps1 with what is on the stack. $Code is its exit code and $Said its last message.
Function ${un}RunScript
  Exch $0
  Push $1
  Push $2
  Delete "$PLUGINSDIR\said.txt"
  ; This program is 32-bit. The PowerShell that sees the same folders and services as the rest is the other one.
  StrCpy $1 "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe"
  nsExec::ExecToLog '"$1" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$PLUGINSDIR\install.ps1" $0 -InstallDir "$INSTDIR" -Language $Lang -Report "$PLUGINSDIR\said.txt" -Asked "$PLUGINSDIR\asked.txt" $Yes'
  Pop $Code
  StrCpy $Said ""
  ClearErrors
  FileOpen $1 "$PLUGINSDIR\said.txt" r
  ${If} ${Errors}
    ; It never got to its end, whatever it returned.
    StrCpy $Code 20
    StrCpy $Said "$(NO_SCRIPT)"
  ${Else}
    ${Do}
      ClearErrors
      FileReadUTF16LE $1 $2
      ${If} ${Errors}
        ${ExitDo}
      ${EndIf}
      StrCpy $Said "$Said$2"
    ${Loop}
    FileClose $1
  ${EndIf}
  Pop $2
  Pop $1
  Pop $0
FunctionEnd

; Again until it is not a question any more. A yes is only for what the question showed (asked.txt).
Function ${un}RunAndAsk
  Exch $0
  again:
  Push $0
  Call ${un}RunScript
  ${If} $Code == 10
    MessageBox MB_YESNO|MB_ICONEXCLAMATION|MB_DEFBUTTON2 "$Said$\r$\n$\r$\n$(GO_ON)" /SD IDNO IDYES again
    StrCpy $Said "$Said$\r$\n$\r$\n$(NOT_NOW)"
  ${EndIf}
  Pop $0
FunctionEnd

Function ${un}Fail
  DetailPrint "$Said"
  SetErrorLevel $Code
  ${If} ${Silent}
    Quit
  ${EndIf}
  MessageBox MB_OK|MB_ICONSTOP "$Said"
  Abort
FunctionEnd

Function ${un}Start
  SetRegView 64
  SetShellVarContext all
  StrCpy $Lang "$(CODE)"
  StrCpy $Yes ""
  ${GetParameters} $R0
  ClearErrors
  ${GetOptions} "$R0" "/YES" $R1
  ${IfNot} ${Errors}
    StrCpy $Yes "-Yes"
  ${EndIf}
FunctionEnd
!macroend
!insertmacro FUNCTIONS ""
!insertmacro FUNCTIONS "un."

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_OK|MB_ICONSTOP "$(NOT_X64)" /SD IDOK
    SetErrorLevel 20
    Quit
  ${EndIf}
  Call Start
  ; Where it is already, if it is, whoever put it there: the folder of the program that the service starts.
  ${If} $INSTDIR == ""
    ReadRegStr $R0 HKLM "${SERVICE_KEY}" "ImagePath"
    StrCpy $R1 $R0 1
    ${If} $R1 == '"'
      StrCpy $R0 $R0 "" 1
    ${EndIf}
    StrLen $R2 $R0
    ${ForEach} $R3 0 $R2 + 1
      StrCpy $R1 $R0 4 $R3
      ${If} $R1 == ".exe"
        StrCpy $R0 $R0 $R3
        ${GetParent} "$R0" $INSTDIR
        ${ExitFor}
      ${EndIf}
    ${Next}
  ${EndIf}
  ${If} $INSTDIR == ""
    StrCpy $INSTDIR "$PROGRAMFILES64\${PRODUCT_NAME}"
  ${EndIf}
FunctionEnd

; Not the root of a disk.
Function .onVerifyInstDir
  StrLen $R0 $INSTDIR
  ${If} $R0 < 4
    Abort
  ${EndIf}
FunctionEnd

; The disk filled up while the files were written.
Function .onInstFailed
  SetOutPath "$PLUGINSDIR"
  RMDir /r "$INSTDIR\.new"
  RMDir "$INSTDIR"
  ; Also after Fail, which has set its own.
  ${If} $Code = 0
    SetErrorLevel 20
  ${EndIf}
FunctionEnd

Section "Install" SecInstall
  InitPluginsDir
  File "/oname=$PLUGINSDIR\install.ps1" "..\dist\installer\install.ps1"

  ; Before a single file is written: is there something to interrupt?
  SectionGetSize ${SecInstall} $0
  IntOp $0 $0 / 1024
  IntOp $0 $0 + 50
  Push "-Action Check -NeedMB $0"
  Call RunAndAsk
  ${If} $Code <> 0
    Call Fail
  ${EndIf}

  ; Beside the ones that are there, while the old version still works.
  RMDir /r "$INSTDIR\.new"
  SetOverwrite try
  ClearErrors
  SetOutPath "$INSTDIR\.new"
  File /r "..\dist\installer\*.*"
  WriteUninstaller "$INSTDIR\.new\uninstall.exe"
  ${If} ${Errors}
    StrCpy $Code 20
    StrCpy $Said "$(NO_ROOM)"
  ${Else}
    ; Out of the folder, or it could not be moved.
    SetOutPath "$PLUGINSDIR"
    Push '-Action Install -From "$INSTDIR\.new"'
    Call RunAndAsk
  ${EndIf}
  SetOutPath "$PLUGINSDIR"
  RMDir /r "$INSTDIR\.new"
  ${If} $Code <> 0
    RMDir "$INSTDIR"
    Call Fail
  ${EndIf}

  CreateDirectory "$SMPROGRAMS\${PRODUCT_NAME}"
  CreateShortcut "$SMPROGRAMS\${PRODUCT_NAME}\$(REMOVE).lnk" "$INSTDIR\uninstall.exe"

  ; 1.0.0 wrote these for 32-bit programs.
  SetRegView 32
  DeleteRegKey HKLM "${UNINSTALL_KEY}"
  SetRegView 64
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayName" "${PRODUCT_NAME}"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayVersion" "${PRODUCT_VERSION}"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\PlayoutTranscode.exe"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "Publisher" "${PRODUCT_PUBLISHER}"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKLM "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "EstimatedSize" $0
SectionEnd

Function un.onInit
  Call un.Start
  StrCpy $Purge ""
  ${GetParameters} $R0
  ClearErrors
  ${GetOptions} "$R0" "/PURGE" $R1
  ${IfNot} ${Errors}
    StrCpy $Purge "-Purge"
  ${EndIf}
FunctionEnd

Section "Uninstall"
  InitPluginsDir
  File "/oname=$PLUGINSDIR\install.ps1" "..\dist\installer\install.ps1"
  ; With /PURGE it has been said already.
  ${If} $Purge == ""
    MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 "$(PURGE)" /SD IDNO IDNO keep
    StrCpy $Purge "-Purge"
  keep:
  ${EndIf}
  Push "-Action Uninstall $Purge"
  Call un.RunAndAsk
  ${If} $Code <> 0
    Call un.Fail
  ${EndIf}
  DetailPrint "$Said"
  ; It can say that something stayed.
  ${If} $Purge != ""
    MessageBox MB_OK|MB_ICONINFORMATION "$Said" /SD IDOK
  ${EndIf}

  RMDir /r "$SMPROGRAMS\${PRODUCT_NAME}"
  Delete "$INSTDIR\uninstall.exe"
  ; Only if nothing else is in it.
  RMDir "$INSTDIR"
  DeleteRegKey HKLM "${UNINSTALL_KEY}"
  SetRegView 32
  DeleteRegKey HKLM "${UNINSTALL_KEY}"
SectionEnd
