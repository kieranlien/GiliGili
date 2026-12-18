#define AppId "GiliGili"
#define AppExe "giligili.exe"

[Setup]
AppId={#AppId}
AppName={#APP_NAME}
AppVersion={#APP_VERSION}
DefaultDirName={code:DefaultInstallDirectory}
PrivilegesRequired=lowest
ArchitecturesAllowed={#APP_ARCH}
ArchitecturesInstallIn64BitMode={#APP_ARCH}
WizardStyle=modern windows11
DisableDirPage=no
DisableProgramGroupPage=yes
DisableReadyPage=yes
DisableStartupPrompt=yes
DirExistsWarning=no
SetupIconFile={#APP_ICON}
WizardSmallImageFile={#APP_WIZARD_ICON}
UninstallDisplayIcon={app}\{#AppExe}
VersionInfoVersion={#WINDOWS_VERSION}
VersionInfoTextVersion={#APP_VERSION}
VersionInfoProductName={#APP_NAME}
VersionInfoProductTextVersion={#APP_VERSION}
VersionInfoDescription={#APP_NAME} Installer
Compression=lzma2/ultra64
SolidCompression=yes
SetupMutex={#AppId}Setup
RestartApplications=no

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "zh_cn"; MessagesFile: "languages\zh-CN\ChineseSimplified.isl"

[Messages]
en.SelectTasksLabel2=Choose any additional tasks, then click Install.
zh_cn.SelectTasksLabel2=请选择要执行的附加任务，然后点击“安装”。

[CustomMessages]
en.UpdateDirectoryMissing=The existing {#APP_NAME} installation was not found.
zh_cn.UpdateDirectoryMissing=找不到已安装的 {#APP_NAME}。
en.UpdateWaitFailed=Could not wait for {#APP_NAME} to exit.
zh_cn.UpdateWaitFailed=无法等待 {#APP_NAME} 退出。
en.UpdateWaitTimedOut=Close {#APP_NAME} and try the update again.
zh_cn.UpdateWaitTimedOut=请关闭 {#APP_NAME}，然后重试更新。
en.UpdateLaunchFailed=Could not start the {#APP_NAME} update.
zh_cn.UpdateLaunchFailed=无法启动 {#APP_NAME} 的更新程序。
en.UninstallWaitFailed=Close {#APP_NAME} and try uninstalling again.
zh_cn.UninstallWaitFailed=请关闭 {#APP_NAME}，然后重试卸载。

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#APP_DIR}\*"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\{#APP_NAME}"; Filename: "{app}\{#AppExe}"; WorkingDir: "{app}"
Name: "{userdesktop}\{#APP_NAME}"; Filename: "{app}\{#AppExe}"; WorkingDir: "{app}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExe}"; WorkingDir: "{app}"; Description: "{cm:LaunchProgram,{#APP_NAME}}"; Flags: nowait postinstall skipifsilent

[Code]
const
  UninstallRoot = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\';
  LegacyUninstallKey = UninstallRoot + '{#AppId}';
  InnoUninstallKey = UninstallRoot + '{#AppId}_is1';
  LegacyUninstaller = 'Uninstall.exe';
  AppExecutable = '{#AppExe}';
  UpdatePidSwitch = '/UPDATEPID=';
  UninstallPidSwitch = '/UNINSTALLPID=';
  LegacyDirSwitch = '/D=';
  DirSwitch = '/DIR=';
  ClassesKey = 'Software\Classes';
  VideoProgId = '{#AppId}.Video';
  VideoClassKey = ClassesKey + '\' + VideoProgId;
  ProtocolKey = ClassesKey + '\bilibili';
  OpenCommandSuffix = '\shell\open\command';
  SynchronizeAccess = $00100000;
  UpdateWaitTimeout = 45000;
  WaitObjectSignaled = 0;
  ErrorInvalidParameter = 87;
  AssociationChanged = $08000000;
  NotifyIdList = 0;
  ShellExecuteErrorLimit = 32;

var
  LegacyDirectory: String;
  UpdateDirectory: String;

function OpenProcess(Access: Cardinal; InheritHandle: BOOL; ProcessId: Cardinal): THandle;
  external 'OpenProcess@kernel32.dll stdcall';
function WaitForSingleObject(Handle: THandle; Milliseconds: Cardinal): Cardinal;
  external 'WaitForSingleObject@kernel32.dll stdcall';
function CloseHandle(Handle: THandle): BOOL;
  external 'CloseHandle@kernel32.dll stdcall';
procedure SHChangeNotify(EventId: LongInt; Flags: Cardinal; Item1, Item2: THandle);
  external 'SHChangeNotify@shell32.dll stdcall';
function ShellExecute(Window: THandle; Operation, Filename, Parameters, Directory: String; Show: Integer): THandle;
  external 'ShellExecuteW@shell32.dll stdcall';

function Quoted(const Value: String): String;
begin
  Result := '"' + Value + '"';
end;

function NormalizeInstallDirectory(const Value: String): String;
var
  Drive: String;
  Directory: String;
begin
  Result := '';
  Directory := RemoveBackslashUnlessRoot(Value);
  Drive := ExtractFileDrive(Directory);
  if (Drive = '') or (Length(Directory) <= Length(Drive) + 1) or
    (Directory[Length(Drive) + 1] <> '\') or (Pos('"', Directory) <> 0) or
    (Pos('/', Directory) <> 0) or IsWildcard(Directory) or
    (Copy(Directory, 1, 4) = '\\.\') or
    (Pos(':', Copy(Directory, Length(Drive) + 1, MaxInt)) <> 0) then
    Exit;
  if CompareText(Directory, ExpandFileName(Directory)) = 0 then
    Result := Directory;
end;

function RegisteredDirectory(const Key: String): String;
var
  Value: String;
begin
  Result := '';
  if RegQueryStringValue(HKCU, Key, 'InstallLocation', Value) then
  begin
    Value := NormalizeInstallDirectory(Value);
    if (Value <> '') and FileExists(AddBackslash(Value) + AppExecutable) then
      Result := Value;
  end;
end;

function RegisteredLegacyDirectory: String;
var
  Command: String;
  Directory: String;
begin
  Result := '';
  Directory := RegisteredDirectory(LegacyUninstallKey);
  if (Directory <> '') and
    RegQueryStringValue(HKCU, LegacyUninstallKey, 'UninstallString', Command) and
    (CompareText(Command, Quoted(AddBackslash(Directory) + LegacyUninstaller)) = 0) then
    Result := Directory;
end;

function DefaultInstallDirectory(Param: String): String;
begin
  Result := LegacyDirectory;
  if Result = '' then
    Result := ExpandConstant('{localappdata}\Programs\{#APP_NAME}');
end;

function FindArgument(const Prefix: String; var Value: String): Boolean;
var
  Index: Integer;
  Argument: String;
begin
  for Index := 1 to ParamCount do
  begin
    Argument := ParamStr(Index);
    if CompareText(Copy(Argument, 1, Length(Prefix)), Prefix) = 0 then
    begin
      Value := Copy(Argument, Length(Prefix) + 1, MaxInt);
      Result := True;
      Exit;
    end;
  end;
  Result := False;
end;

function ReadLegacyDirectoryArgument: String;
var
  Tail: String;
  Split: Integer;
begin
  Result := '';
  Tail := GetCmdTail;
  Split := Pos(' ' + LegacyDirSwitch, Uppercase(Tail));
  if Split > 0 then
    Result := NormalizeInstallDirectory(TrimRight(Copy(Tail, Split + 1 + Length(LegacyDirSwitch), MaxInt)));
end;

function WaitForApplicationExit(Pid: Cardinal; FailedMessage, TimeoutMessage: String): String;
var
  Process: THandle;
  WaitResult: Cardinal;
begin
  Result := '';
  Process := OpenProcess(SynchronizeAccess, False, Pid);
  if Process = 0 then
  begin
    if DLLGetLastError <> ErrorInvalidParameter then
      Result := FailedMessage;
    Exit;
  end;
  try
    WaitResult := WaitForSingleObject(Process, UpdateWaitTimeout);
  finally
    CloseHandle(Process);
  end;
  if WaitResult <> WaitObjectSignaled then
    Result := TimeoutMessage;
end;

function InitializeSetup: Boolean;
var
  PidArgument: String;
  DirectoryArgument: String;
  Pid: Int64;
  Failure: String;
begin
  LegacyDirectory := RegisteredLegacyDirectory;
  Result := not FindArgument(UpdatePidSwitch, PidArgument);
  if Result then
    Exit;

  Failure := CustomMessage('UpdateDirectoryMissing');
  Pid := StrToInt64Def(PidArgument, 0);
  if (Pid > 0) and (Pid <= $FFFFFFFF) then
  begin
    if FindArgument(LegacyDirSwitch, DirectoryArgument) then
    begin
      if (LegacyDirectory <> '') and
        (CompareText(ReadLegacyDirectoryArgument, LegacyDirectory) = 0) then
      begin
        if ShellExecute(0, 'open', ExpandConstant('{srcexe}'), '/VERYSILENT /NORESTART ' +
          UpdatePidSwitch + IntToStr(Pid) + ' ' + DirSwitch + Quoted(LegacyDirectory),
          '', SW_HIDE) <= ShellExecuteErrorLimit then
          SuppressibleMsgBox(CustomMessage('UpdateLaunchFailed'), mbError, MB_OK, IDOK);
        Exit;
      end;
    end
    else if WizardSilent and FindArgument(DirSwitch, DirectoryArgument) then
    begin
      UpdateDirectory := NormalizeInstallDirectory(DirectoryArgument);
      if (UpdateDirectory <> '') and
        ((CompareText(UpdateDirectory, LegacyDirectory) = 0) or
         (CompareText(UpdateDirectory, RegisteredDirectory(InnoUninstallKey)) = 0)) then
        Failure := WaitForApplicationExit(Cardinal(Pid),
          CustomMessage('UpdateWaitFailed'), CustomMessage('UpdateWaitTimedOut'));
    end;
  end;

  Result := Failure = '';
  if not Result then
    SuppressibleMsgBox(Failure, mbError, MB_OK, IDOK);
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  if CurPageID = wpSelectTasks then
    WizardForm.NextButton.Caption := SetupMessage(msgButtonInstall);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  if (UpdateDirectory <> '') and
    (CompareText(NormalizeInstallDirectory(WizardDirValue), UpdateDirectory) <> 0) then
    Result := CustomMessage('UpdateDirectoryMissing');
end;

procedure RetireLegacyUninstaller(const Directory: String);
var
  LegacyExecutable: String;
begin
  if (LegacyDirectory = '') or
    (CompareText(NormalizeInstallDirectory(Directory), LegacyDirectory) <> 0) or
    (CompareText(RegisteredLegacyDirectory, LegacyDirectory) <> 0) then
    Exit;

  LegacyExecutable := AddBackslash(LegacyDirectory) + LegacyUninstaller;
  if FileExists(LegacyExecutable) and not DeleteFile(LegacyExecutable) then
    Log('Could not delete the previous {#APP_NAME} uninstaller.')
  else if not RegDeleteKeyIncludingSubkeys(HKCU, LegacyUninstallKey) then
    Log('Could not remove the previous {#APP_NAME} uninstall registration.');
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  ErrorCode: Integer;
  Directory: String;
begin
  if CurStep <> ssPostInstall then
    Exit;

  Directory := ExpandConstant('{app}');
  RetireLegacyUninstaller(Directory);
  if (UpdateDirectory <> '') and
    not Exec(AddBackslash(Directory) + AppExecutable, '', Directory, SW_SHOWNORMAL, ewNoWait, ErrorCode) then
    Log('Could not relaunch {#APP_NAME}: ' + SysErrorMessage(ErrorCode));
end;

function OwnsOpenCommand(const Key, Command: String): Boolean;
var
  RegisteredCommand: String;
begin
  Result := RegQueryStringValue(HKCU, Key + OpenCommandSuffix, '', RegisteredCommand) and
    (CompareText(RegisteredCommand, Command) = 0);
end;

procedure RemoveOpenCommand(const Key: String);
begin
  RegDeleteValue(HKCU, Key + OpenCommandSuffix, '');
  RegDeleteKeyIfEmpty(HKCU, Key + OpenCommandSuffix);
  RegDeleteKeyIfEmpty(HKCU, Key + '\shell\open');
  RegDeleteKeyIfEmpty(HKCU, Key + '\shell');
  RegDeleteValue(HKCU, Key, '');
end;

procedure RemoveAssociations;
var
  AppCommand: String;
  Classes: TArrayOfString;
  Index: Integer;
  Changed: Boolean;
begin
  AppCommand := Quoted(ExpandConstant('{app}\{#AppExe}'));
  Changed := False;
  if OwnsOpenCommand(VideoClassKey, AppCommand + ' --open-file "%1"') then
  begin
    if RegGetSubkeyNames(HKCU, ClassesKey, Classes) then
      for Index := 0 to GetArrayLength(Classes) - 1 do
        if Copy(Classes[Index], 1, 1) = '.' then
          RegDeleteValue(HKCU, ClassesKey + '\' + Classes[Index] + '\OpenWithProgids', VideoProgId);
    RemoveOpenCommand(VideoClassKey);
    RegDeleteValue(HKCU, VideoClassKey, 'FriendlyTypeName');
    RegDeleteKeyIfEmpty(HKCU, VideoClassKey);
    Changed := True;
  end;
  if OwnsOpenCommand(ProtocolKey, AppCommand + ' "%1"') then
  begin
    RemoveOpenCommand(ProtocolKey);
    RegDeleteValue(HKCU, ProtocolKey, 'URL Protocol');
    RegDeleteKeyIfEmpty(HKCU, ProtocolKey);
    Changed := True;
  end;
  if Changed then
    SHChangeNotify(AssociationChanged, NotifyIdList, 0, 0);
end;

function InitializeUninstall: Boolean;
var
  PidArgument: String;
  Pid: Int64;
  Failure: String;
begin
  Result := True;
  if not FindArgument(UninstallPidSwitch, PidArgument) then
    Exit;

  Failure := CustomMessage('UninstallWaitFailed');
  Pid := StrToInt64Def(PidArgument, 0);
  if (Pid > 0) and (Pid <= $FFFFFFFF) then
    Failure := WaitForApplicationExit(Cardinal(Pid), Failure, Failure);
  Result := Failure = '';
  if not Result then
    SuppressibleMsgBox(Failure, mbError, MB_OK, IDOK);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    RemoveAssociations;
end;
