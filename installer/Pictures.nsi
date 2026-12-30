; Pictures 安装包脚本（NSIS 3）
; 由项目根目录 build_installer.ps1 调用，通过 /D 传入：
;   VERSION / VERSION4 / SRC_EXE / OUTFILE / ICON
Unicode true
SetCompressor /SOLID lzma

!include "MUI2.nsh"

Name "Pictures"
OutFile "${OUTFILE}"
; 按用户安装，无需管理员权限（与程序 HKCU 文件关联设计一致）
InstallDir "$LOCALAPPDATA\Programs\Pictures"
InstallDirRegKey HKCU "Software\Pictures" "InstallDir"
RequestExecutionLevel user

VIProductVersion "${VERSION4}"
VIAddVersionKey "ProductName" "Pictures"
VIAddVersionKey "CompanyName" "Pictures"
VIAddVersionKey "LegalCopyright" "Pictures"
VIAddVersionKey "FileDescription" "Pictures 安装程序"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"

!define MUI_ABORTWARNING
!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\Pictures.exe"
!define MUI_FINISHPAGE_RUN_TEXT "运行 Pictures"
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "SimpChinese"

Section "Pictures 图片阅读器（必需）" SecMain
    SectionIn RO
    SetOutPath "$INSTDIR"
    File "${SRC_EXE}"
    WriteUninstaller "$INSTDIR\Uninstall.exe"
    CreateShortCut "$SMPROGRAMS\Pictures.lnk" "$INSTDIR\Pictures.exe"
    WriteRegStr HKCU "Software\Pictures" "InstallDir" "$INSTDIR"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Pictures" "DisplayName" "Pictures 图片阅读器"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Pictures" "DisplayVersion" "${VERSION}"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Pictures" "Publisher" "Pictures"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Pictures" "DisplayIcon" "$INSTDIR\Pictures.exe,0"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Pictures" "InstallLocation" "$INSTDIR"
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Pictures" "UninstallString" '"$INSTDIR\Uninstall.exe"'
    WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Pictures" "NoModify" 1
    WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Pictures" "NoRepair" 1
SectionEnd

Section "设为默认图片查看器（当前用户）" SecAssoc
    ExecWait '"$INSTDIR\Pictures.exe" --register-defaults all'
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
    !insertmacro MUI_DESCRIPTION_TEXT ${SecMain} "安装 Pictures 图片阅读器主程序、开始菜单快捷方式与卸载程序。"
    !insertmacro MUI_DESCRIPTION_TEXT ${SecAssoc} "将常见图片格式的打开方式注册为 Pictures（仅修改当前用户注册表，无需管理员权限）。"
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Section "Uninstall"
    ; 先清理 Pictures 写入的文件关联，再删除程序文件
    ExecWait '"$INSTDIR\Pictures.exe" --unregister-defaults all'
    Delete "$INSTDIR\Pictures.exe"
    Delete "$INSTDIR\Uninstall.exe"
    RMDir "$INSTDIR"
    Delete "$SMPROGRAMS\Pictures.lnk"
    DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Pictures"
    DeleteRegKey HKCU "Software\Pictures"
SectionEnd
