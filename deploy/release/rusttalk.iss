[Setup]
AppId=RustTalkExperimental
AppName=RustTalk Experimental
AppVersion={#Version}
DefaultDirName={localappdata}\Programs\RustTalk Experimental
DefaultGroupName=RustTalk Experimental
DisableProgramGroupPage=yes
OutputBaseFilename=rusttalk-{#Version}-windows-{#Arch}
#if Arch == "aarch64"
ArchitecturesAllowed=arm64
ArchitecturesInstallIn64BitMode=arm64
#else
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
#endif
PrivilegesRequired=lowest
CloseApplications=force
RestartApplications=no
SetupMutex=RustTalkExperimentalSetup
SetupIconFile=..\..\crates\client\assets\rusttalk.ico
UninstallDisplayIcon={app}\rusttalk-client.exe

[Files]
Source: "{#Client}"; DestDir: "{app}"; Flags: ignoreversion
; Apache-2.0 requires the license and NOTICE in every copy.
Source: "..\..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\..\NOTICE"; DestDir: "{app}"; DestName: "NOTICE.txt"; Flags: ignoreversion

[Icons]
Name: "{group}\RustTalk Experimental"; Filename: "{app}\rusttalk-client.exe"

[Registry]
Root: HKCU; Subkey: "Software\RustTalkExperimental\Installer"; ValueType: string; ValueName: "Version"; ValueData: "{#Version}.0"; Flags: uninsdeletekey

[Run]
Filename: "{app}\rusttalk-client.exe"; Flags: nowait; Check: IsUpdate

[Code]
function IsUpdate: Boolean;
begin
  Result := ExpandConstant('{param:RUSTTALKUPDATE|0}') = '1';
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Installed: String;
  OldVersion, NewVersion: Int64;
begin
  Result := '';
  if RegQueryStringValue(HKCU, 'Software\RustTalkExperimental\Installer', 'Version', Installed) then
    if StrToVersion(Installed, OldVersion) and StrToVersion('{#Version}.0', NewVersion) then
      if ComparePackedVersion(NewVersion, OldVersion) < 0 then
        Result := 'A newer version of RustTalk Experimental is already installed.';
end;
