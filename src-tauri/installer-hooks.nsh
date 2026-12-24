; Mora installer hooks (bundle.windows.nsis.installerHooks).

!macro NSIS_HOOK_POSTINSTALL
  ; Shipped up to 3.1.0. An update leaves files it no longer carries, and so would the uninstaller.
  Delete "$INSTDIR\setup-guide.pt-BR.html"
  ; An update replaces mora.exe in place and keeps the existing Start menu, desktop and
  ; pinned taskbar shortcuts, so Windows keeps showing the icon it cached for them.
  ; SHCNE_ASSOCCHANGED (0x08000000) with SHCNF_IDLIST (0) makes the shell reload icons.
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; Settings → General → Start with Windows writes a per-user Run entry. Remove it when Mora
  ; is uninstalled, but not when an update runs the old uninstaller (/UPDATE).
  ${If} $UpdateMode <> 1
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${PRODUCTNAME}"
  ${EndIf}
!macroend
