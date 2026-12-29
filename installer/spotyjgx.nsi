; Instalador por usuario: no pide permisos de administrador.
; Se compila con installer\release.ps1, que pasa VERSION, EXE y OUT.
Unicode true
!include "MUI2.nsh"
!include "FileFunc.nsh"

!define UNINST "Software\Microsoft\Windows\CurrentVersion\Uninstall\SpotyJGX"

Name "SpotyJGX"
OutFile "${OUT}"
; Carpeta fija: la app guarda ahí el motor y la sesión, y el desinstalador borra solo lo suyo.
InstallDir "$LOCALAPPDATA\Programs\SpotyJGX"
RequestExecutionLevel user
SetCompressor /SOLID lzma
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "SpotyJGX"
VIAddVersionKey "FileDescription" "Instalador de SpotyJGX"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "SpotyJGX"

!define MUI_ICON "icon.ico"
!define MUI_UNICON "icon.ico"
!define MUI_WELCOMEPAGE_TEXT "Se va a instalar SpotyJGX ${VERSION}, un reproductor propio para tu cuenta de Spotify Premium.$\r$\n$\r$\nEl motor de audio no viene incluido: la app lo descarga de Spotify la primera vez que la abras.$\r$\n$\r$\nNo es un producto oficial de Spotify."
!define MUI_FINISHPAGE_RUN "$INSTDIR\SpotyJGX.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Abrir SpotyJGX"
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "Spanish"

Var Update

Function .onInit
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/UPDATE" $1
  StrCpy $Update 1
  IfErrors 0 +2
    StrCpy $Update 0
FunctionEnd

; Windows no deja abrir para escritura un programa en uso: si se puede, está cerrado.
!macro WaitForClose un
Function ${un}WaitForClose
  retry:
  StrCpy $0 0
  loop:
    IfFileExists "$INSTDIR\SpotyJGX.exe" 0 done
    ClearErrors
    FileOpen $1 "$INSTDIR\SpotyJGX.exe" a
    IfErrors 0 closed
    IntOp $0 $0 + 1
    IntCmp $0 60 busy
    Sleep 250
    Goto loop
  busy:
    IfSilent 0 +3
      SetErrorLevel 2
      Abort
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "SpotyJGX está abierta. Cerrala con clic derecho en su ícono junto al reloj, Salir, y tocá Reintentar." IDRETRY retry
    Abort
  closed:
    FileClose $1
  done:
FunctionEnd
!macroend
!insertmacro WaitForClose ""
!insertmacro WaitForClose "un."

Section "SpotyJGX"
  Call WaitForClose
  SetOutPath "$INSTDIR"
  File "/oname=SpotyJGX.exe" "${EXE}"
  WriteUninstaller "$INSTDIR\Desinstalar.exe"
  CreateShortcut "$SMPROGRAMS\SpotyJGX.lnk" "$INSTDIR\SpotyJGX.exe"
  ; Al actualizar no se vuelve a crear, por si lo borraste.
  StrCmp $Update 1 +2
    CreateShortcut "$DESKTOP\SpotyJGX.lnk" "$INSTDIR\SpotyJGX.exe"
  WriteRegStr HKCU "${UNINST}" "DisplayName" "SpotyJGX"
  WriteRegStr HKCU "${UNINST}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST}" "DisplayIcon" "$INSTDIR\SpotyJGX.exe"
  WriteRegStr HKCU "${UNINST}" "Publisher" "jtapiaa22"
  WriteRegStr HKCU "${UNINST}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST}" "UninstallString" '"$INSTDIR\Desinstalar.exe"'
  WriteRegStr HKCU "${UNINST}" "QuietUninstallString" '"$INSTDIR\Desinstalar.exe" /S'
  WriteRegDWORD HKCU "${UNINST}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/M=SpotyJGX.exe /S=0K /G=0" $0 $1 $2
  WriteRegDWORD HKCU "${UNINST}" "EstimatedSize" $0
SectionEnd

Function .onInstSuccess
  StrCmp $Update 1 0 +2
    Exec '"$INSTDIR\SpotyJGX.exe"'
FunctionEnd

Section "Uninstall"
  Call un.WaitForClose
  Delete "$INSTDIR\SpotyJGX.exe"
  Delete "$SMPROGRAMS\SpotyJGX.lnk"
  Delete "$DESKTOP\SpotyJGX.lnk"
  RMDir /r "$INSTDIR\engine"
  RMDir /r "$INSTDIR\data\cache"
  RMDir /r "$INSTDIR\data\covers"
  RMDir /r "$INSTDIR\data\update"
  ; En silencio se conservan: perderlos obliga a configurar todo de nuevo.
  MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 "¿Borrar también tu sesión, la key y los ajustes?" /SD IDNO IDNO keep
    RMDir /r "$INSTDIR\data"
  keep:
  Delete "$INSTDIR\Desinstalar.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "${UNINST}"
SectionEnd
