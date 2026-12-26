; Taken in by the installer cargo-packager makes, through preinstall-section in
; Cargo.toml: lightcheck among the apps Windows offers for pictures, under Open
; with and in Settings, Apps, Default apps. Which app opens them stays as it
; is until lightcheck is asked to change that (src/default_app.rs), and is as
; before again once it is uninstalled. cargo-packager's own file associations
; would take each format over, and leave it with no app then.

!define PICTURE "lightcheck.picture"
!define CLASSES "Software\Classes"
!define OWN "Software\lightcheck"

; Does something for each ending of a picture's name. A test in
; src/read/mod.rs holds them to those lightcheck reads.
!macro EachEnding Do
  !insertmacro ${Do} "3fr"
  !insertmacro ${Do} "ani"
  !insertmacro ${Do} "apng"
  !insertmacro ${Do} "ari"
  !insertmacro ${Do} "arq"
  !insertmacro ${Do} "arw"
  !insertmacro ${Do} "avif"
  !insertmacro ${Do} "avifs"
  !insertmacro ${Do} "bay"
  !insertmacro ${Do} "bmp"
  !insertmacro ${Do} "bw"
  !insertmacro ${Do} "cap"
  !insertmacro ${Do} "cbz"
  !insertmacro ${Do} "cin"
  !insertmacro ${Do} "cr2"
  !insertmacro ${Do} "cr3"
  !insertmacro ${Do} "crw"
  !insertmacro ${Do} "cur"
  !insertmacro ${Do} "dcm"
  !insertmacro ${Do} "dcr"
  !insertmacro ${Do} "dcs"
  !insertmacro ${Do} "dcx"
  !insertmacro ${Do} "dds"
  !insertmacro ${Do} "dib"
  !insertmacro ${Do} "dic"
  !insertmacro ${Do} "dicom"
  !insertmacro ${Do} "dng"
  !insertmacro ${Do} "dpx"
  !insertmacro ${Do} "drf"
  !insertmacro ${Do} "eip"
  !insertmacro ${Do} "erf"
  !insertmacro ${Do} "exr"
  !insertmacro ${Do} "farbfeld"
  !insertmacro ${Do} "ff"
  !insertmacro ${Do} "fff"
  !insertmacro ${Do} "fit"
  !insertmacro ${Do} "fits"
  !insertmacro ${Do} "fts"
  !insertmacro ${Do} "gif"
  !insertmacro ${Do} "gpr"
  !insertmacro ${Do} "hdp"
  !insertmacro ${Do} "hdr"
  !insertmacro ${Do} "heic"
  !insertmacro ${Do} "heics"
  !insertmacro ${Do} "heif"
  !insertmacro ${Do} "heifs"
  !insertmacro ${Do} "hif"
  !insertmacro ${Do} "icb"
  !insertmacro ${Do} "icns"
  !insertmacro ${Do} "ico"
  !insertmacro ${Do} "iff"
  !insertmacro ${Do} "iiq"
  !insertmacro ${Do} "ilbm"
  !insertmacro ${Do} "j2c"
  !insertmacro ${Do} "j2k"
  !insertmacro ${Do} "jfi"
  !insertmacro ${Do} "jfif"
  !insertmacro ${Do} "jhc"
  !insertmacro ${Do} "jif"
  !insertmacro ${Do} "jls"
  !insertmacro ${Do} "jp2"
  !insertmacro ${Do} "jpc"
  !insertmacro ${Do} "jpe"
  !insertmacro ${Do} "jpeg"
  !insertmacro ${Do} "jpf"
  !insertmacro ${Do} "jpg"
  !insertmacro ${Do} "jph"
  !insertmacro ${Do} "jps"
  !insertmacro ${Do} "jpx"
  !insertmacro ${Do} "jxl"
  !insertmacro ${Do} "jxr"
  !insertmacro ${Do} "k25"
  !insertmacro ${Do} "kdc"
  !insertmacro ${Do} "kra"
  !insertmacro ${Do} "lbm"
  !insertmacro ${Do} "mdc"
  !insertmacro ${Do} "mef"
  !insertmacro ${Do} "mos"
  !insertmacro ${Do} "mpo"
  !insertmacro ${Do} "mrw"
  !insertmacro ${Do} "nef"
  !insertmacro ${Do} "nrw"
  !insertmacro ${Do} "ora"
  !insertmacro ${Do} "orf"
  !insertmacro ${Do} "ori"
  !insertmacro ${Do} "pam"
  !insertmacro ${Do} "pbm"
  !insertmacro ${Do} "pcx"
  !insertmacro ${Do} "pdd"
  !insertmacro ${Do} "pef"
  !insertmacro ${Do} "pfm"
  !insertmacro ${Do} "pgm"
  !insertmacro ${Do} "phm"
  !insertmacro ${Do} "pic"
  !insertmacro ${Do} "png"
  !insertmacro ${Do} "pnm"
  !insertmacro ${Do} "ppm"
  !insertmacro ${Do} "psb"
  !insertmacro ${Do} "psd"
  !insertmacro ${Do} "ptx"
  !insertmacro ${Do} "pxn"
  !insertmacro ${Do} "qoi"
  !insertmacro ${Do} "raf"
  !insertmacro ${Do} "ras"
  !insertmacro ${Do} "raw"
  !insertmacro ${Do} "rgb"
  !insertmacro ${Do} "rgba"
  !insertmacro ${Do} "rgbe"
  !insertmacro ${Do} "rle"
  !insertmacro ${Do} "rw2"
  !insertmacro ${Do} "rwl"
  !insertmacro ${Do} "rwz"
  !insertmacro ${Do} "sgi"
  !insertmacro ${Do} "sr2"
  !insertmacro ${Do} "srf"
  !insertmacro ${Do} "srw"
  !insertmacro ${Do} "sti"
  !insertmacro ${Do} "sun"
  !insertmacro ${Do} "svg"
  !insertmacro ${Do} "svgz"
  !insertmacro ${Do} "tga"
  !insertmacro ${Do} "tif"
  !insertmacro ${Do} "tiff"
  !insertmacro ${Do} "vda"
  !insertmacro ${Do} "vst"
  !insertmacro ${Do} "wbmp"
  !insertmacro ${Do} "wdp"
  !insertmacro ${Do} "webp"
  !insertmacro ${Do} "x3f"
  !insertmacro ${Do} "xbm"
  !insertmacro ${Do} "xcf"
  !insertmacro ${Do} "xpm"
  !insertmacro ${Do} "xyze"
!macroend

!macro Offer End
  WriteRegStr SHCTX "${CLASSES}\.${End}\OpenWithProgids" "${PICTURE}" ""
  WriteRegStr SHCTX "${CLASSES}\Applications\${MAINBINARYNAME}.exe\SupportedTypes" ".${End}" ""
  WriteRegStr SHCTX "${OWN}\Capabilities\FileAssociations" ".${End}" "${PICTURE}"
!macroend

!macro Withdraw End
  DeleteRegValue SHCTX "${CLASSES}\.${End}\OpenWithProgids" "${PICTURE}"
  ; The app it had before lightcheck was made the one for it, or none.
  ReadRegStr $0 HKCU "${CLASSES}\.${End}" ""
  StrCmp $0 "${PICTURE}" 0 +6
  ReadRegStr $0 HKCU "${OWN}\Before" ".${End}"
  StrCmp $0 "" +3
  WriteRegStr HKCU "${CLASSES}\.${End}" "" "$0"
  Goto +2
  DeleteRegValue HKCU "${CLASSES}\.${End}" ""
!macroend

; Has Explorer look again.
!macro TellExplorer
  System::Call "shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)"
!macroend

; Windows lets nobody write to a program's file until the program is wholly gone,
; which with large pictures in its memory can take longer than the half second
; cargo-packager's installer gives it. A silent one has nobody to ask, and would
; leave the old program there and end as if all had gone well. So that one waits
; here for the file, half a minute at most, and otherwise ends with an error.
Section "-Closed"
  IfSilent 0 done
  IfFileExists "$INSTDIR\${MAINBINARYNAME}.exe" 0 done
  nsis_tauri_utils::KillProcess "${MAINBINARYNAME}.exe"
  Pop $0
  StrCpy $1 0
  again:
    ClearErrors
    FileOpen $0 "$INSTDIR\${MAINBINARYNAME}.exe" a
    IfErrors 0 free
    IntOp $1 $1 + 1
    IntCmp $1 120 held 0 held
    Sleep 250
    Goto again
  held:
    Abort
  free:
    FileClose $0
  done:
SectionEnd

Section "-OpenWith"
  DeleteRegKey SHCTX "${CLASSES}\Applications\${MAINBINARYNAME}.exe"
  DeleteRegKey SHCTX "${OWN}\Capabilities"
  ; Without a name of its own, which would stand in Explorer for every picture:
  ; Windows then names each by its ending, as in "TIF File".
  DeleteRegKey SHCTX "${CLASSES}\${PICTURE}"
  WriteRegStr SHCTX "${CLASSES}\${PICTURE}\DefaultIcon" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0"
  ; Up to a hundred at once rather than 15. Explorer starts lightcheck for each,
  ; and src/together.rs has them share a window.
  WriteRegStr SHCTX "${CLASSES}\${PICTURE}\shell\open" "MultiSelectModel" "Player"
  WriteRegStr SHCTX "${CLASSES}\${PICTURE}\shell\open\command" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
  WriteRegStr SHCTX "${CLASSES}\Applications\${MAINBINARYNAME}.exe" "FriendlyAppName" "${PRODUCTNAME}"
  WriteRegStr SHCTX "${CLASSES}\Applications\${MAINBINARYNAME}.exe\shell\open" "MultiSelectModel" "Player"
  WriteRegStr SHCTX "${CLASSES}\Applications\${MAINBINARYNAME}.exe\shell\open\command" "" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\" $\"%1$\""
  WriteRegStr SHCTX "${OWN}\Capabilities" "ApplicationName" "${PRODUCTNAME}"
  WriteRegStr SHCTX "${OWN}\Capabilities" "ApplicationDescription" "Fast photo viewer and converter with true colours"
  WriteRegStr SHCTX "${OWN}\Capabilities" "ApplicationIcon" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0"
  WriteRegStr SHCTX "Software\RegisteredApplications" "${PRODUCTNAME}" "${OWN}\Capabilities"
  !insertmacro EachEnding Offer
  !insertmacro TellExplorer
SectionEnd

Section "un.OpenWith"
  !insertmacro EachEnding Withdraw
  DeleteRegValue SHCTX "Software\RegisteredApplications" "${PRODUCTNAME}"
  DeleteRegKey SHCTX "${CLASSES}\Applications\${MAINBINARYNAME}.exe"
  DeleteRegKey SHCTX "${CLASSES}\${PICTURE}"
  DeleteRegKey SHCTX "${OWN}"
  DeleteRegKey HKCU "${OWN}"
  !insertmacro TellExplorer
SectionEnd

; Where the program was, which cargo-packager's uninstaller leaves behind. Its
; own folder there only if no other program of the same maker keeps something.
Function un.onUninstSuccess
  DeleteRegKey SHCTX "${MANUPRODUCTKEY}"
  DeleteRegKey /ifempty SHCTX "Software\${MANUFACTURER}"
FunctionEnd
