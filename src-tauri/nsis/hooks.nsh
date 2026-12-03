!macro NSIS_HOOK_PREINSTALL
  ; Kill lingering Prompt-Pad.exe before overwriting/removing files during update
  nsExec::ExecToStack 'taskkill /F /IM "Prompt-Pad.exe" /T'
  Pop $0
  Pop $1

  ; Remove stale Electron v3 files left behind when upgrading from v3.x
  Delete "$INSTDIR\resources\app.asar"
  Delete "$INSTDIR\resources\elevate.exe"
  Delete "$INSTDIR\resources\app-update.yml"
  RMDir "$INSTDIR\resources"
  Delete "$INSTDIR\*.pak"
  Delete "$INSTDIR\*.dll"
  RMDir /r "$INSTDIR\locales"
  Delete "$INSTDIR\icudtl.dat"
  Delete "$INSTDIR\v8_context_snapshot.bin"
  Delete "$INSTDIR\snapshot_blob.bin"
  Delete "$INSTDIR\Uninstall Prompt-Pad.exe"
!macroend

!macro NSIS_HOOK_POSTINSTALL
  Push $R0
  Push $R1
  ${GetParameters} $R0
  ClearErrors
  ${GetOptions} $R0 "--updated" $R1
  IfErrors pp_check_forcerun pp_relaunch
pp_check_forcerun:
  ClearErrors
  ${GetOptions} $R0 "--force-run" $R1
  IfErrors pp_done pp_relaunch
pp_relaunch:
  Exec '"$INSTDIR\Prompt-Pad.exe"'
pp_done:
  Pop $R1
  Pop $R0
!macroend
