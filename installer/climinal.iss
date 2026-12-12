; climinal's installer (Inno Setup 6.6 or newer). Build it with scripts\package.ps1, which stages
; the files, draws the wizard images and passes the version from Cargo.toml:
;   ISCC /DAppVersion=1.2.3 /DNumericVersion=1.2.3.0 /DStage=... /DImages=... /DOutDir=... climinal.iss
; Optional: /DLicense=<file> (package.ps1 passes LICENSE unwrapped), /DSignTool="name params" signs setup.exe and the uninstaller (see package.ps1),
; /DTestDataDir=<folder> points "remove my data" at a test folder instead of %APPDATA%\climinal.

#ifndef AppVersion
  #error AppVersion is not set: build with scripts\package.ps1
#endif
#ifndef NumericVersion
  #error NumericVersion is not set: build with scripts\package.ps1
#endif
#ifndef Stage
  #error Stage (the staged program folder) is not set: build with scripts\package.ps1
#endif
#ifndef Images
  #error Images (the wizard images folder) is not set: build with scripts\package.ps1
#endif
#ifndef OutDir
  #define OutDir "."
#endif
#define Root AddBackslash(SourcePath) + ".."
; LICENSE with its paragraphs unwrapped, so the license page wraps them to its own width.
#ifndef License
  #define License Root + "\LICENSE"
#endif
; Never change: Windows finds the installed copy (upgrades, Apps & features) by it.
#define AppGuid "244E5724-C0F8-487B-B061-4A08636A8141"

[Setup]
AppId={{{#AppGuid}}
AppName=climinal
AppVersion={#AppVersion}
AppVerName=climinal {#AppVersion}
AppPublisher=climinal contributors
AppCopyright=Copyright (c) 2026 climinal contributors
VersionInfoVersion={#NumericVersion}
VersionInfoProductVersion={#NumericVersion}
VersionInfoProductTextVersion={#AppVersion}
VersionInfoDescription=climinal setup
; Per user in %LOCALAPPDATA%\Programs\climinal without admin rights. /ALLUSERS installs in Program
; Files (needs admin). Interactive setups ask first (InitializeSetup): Inno Setup's own "dialog"
; override would also stop a plain /VERYSILENT install with that question.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=commandline
DefaultDirName={autopf}\climinal
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Windows 10 1809: the first with ConPTY.
MinVersion=10.0.17763
LicenseFile={#License}
SetupIconFile={#Root}\assets\icon\climinal.ico
UninstallDisplayIcon={app}\climinal.exe
UninstallDisplayName=climinal
WizardStyle=modern dynamic
; The same images in Windows' dark mode (without these, "dynamic" shows Inno's own there).
WizardImageFile={#Images}\wizard-202.png,{#Images}\wizard-336.png,{#Images}\wizard-430.png
WizardImageFileDynamicDark={#Images}\wizard-202.png,{#Images}\wizard-336.png,{#Images}\wizard-430.png
WizardSmallImageFile={#Images}\small-58.png,{#Images}\small-97.png,{#Images}\small-124.png
WizardSmallImageFileDynamicDark={#Images}\small-58.png,{#Images}\small-97.png,{#Images}\small-124.png
OutputDir={#OutDir}
OutputBaseFilename=climinal-{#AppVersion}-setup
Compression=lzma2/ultra64
SolidCompression=yes
; Restart Manager closes a running climinal before its files are replaced (asked first unless
; silent); open sessions end, as when the window is closed.
CloseApplications=force
RestartApplications=no
SetupLogging=yes
#ifdef SignTool
SignTool={#SignTool}
SignedUninstaller=yes
#endif

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
ContextMenuTask=Add "Open climinal here" to the right-click menu of folders
ContextMenuGroup=Explorer:
ContextMenuEntry=Open climinal here
NoAdmin=Setup could not start with administrator rights, which an install for all users needs.%n%nRun it again and choose "Install for me only", or allow the administrator prompt.
RunningUninstall=climinal is running. Uninstall closes it, which ends its open sessions.%n%nContinue?
RemoveDataTitle=Uninstall climinal
RemoveDataText=climinal will be removed from this PC.%n%nYour settings, bookmarks, known hosts and the password vault stay in %1, so a later install picks them up again.
RemoveDataCheck=Also remove my settings, bookmarks and saved passwords (vault)
RemoveDataButton=Uninstall
DowngradeText=climinal %1 is installed, which is newer than this setup (%2).%n%nInstall the older version anyway? Your settings and bookmarks are kept, but a newer version may have saved them in a way the older one does not read.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "contextmenu"; Description: "{cm:ContextMenuTask}"; GroupDescription: "{cm:ContextMenuGroup}"; Flags: unchecked

[Files]
; The portable zip's folder minus the portable marker (installed copies keep their data in
; %APPDATA%\climinal) and its README, which is about the portable layout.
Source: "{#Stage}\*"; Excludes: "climinal.portable,README.txt"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\climinal"; Filename: "{app}\climinal.exe"; Comment: "Terminal, SSH and Telnet client"
Name: "{autodesktop}\climinal"; Filename: "{app}\climinal.exe"; Comment: "Terminal, SSH and Telnet client"; Tasks: desktopicon

[Registry]
; "Open climinal here" on folders, on a folder's background and on drives. Removed again when
; the task is unticked on an upgrade, and always on uninstall.
Root: HKA; Subkey: "Software\Classes\Directory\shell\climinal"; ValueType: none; Flags: deletekey; Check: not WizardIsTaskSelected('contextmenu')
Root: HKA; Subkey: "Software\Classes\Directory\Background\shell\climinal"; ValueType: none; Flags: deletekey; Check: not WizardIsTaskSelected('contextmenu')
Root: HKA; Subkey: "Software\Classes\Drive\shell\climinal"; ValueType: none; Flags: deletekey; Check: not WizardIsTaskSelected('contextmenu')
Root: HKA; Subkey: "Software\Classes\Directory\shell\climinal"; ValueType: string; ValueName: ""; ValueData: "{cm:ContextMenuEntry}"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\climinal"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\climinal.exe"",0"; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\climinal\command"; ValueType: string; ValueName: ""; ValueData: """{app}\climinal.exe"" --dir ""%V"""; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\Background\shell\climinal"; ValueType: string; ValueName: ""; ValueData: "{cm:ContextMenuEntry}"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\Background\shell\climinal"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\climinal.exe"",0"; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\Background\shell\climinal\command"; ValueType: string; ValueName: ""; ValueData: """{app}\climinal.exe"" --dir ""%V"""; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Drive\shell\climinal"; ValueType: string; ValueName: ""; ValueData: "{cm:ContextMenuEntry}"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Drive\shell\climinal"; ValueType: string; ValueName: "Icon"; ValueData: """{app}\climinal.exe"",0"; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Drive\shell\climinal\command"; ValueType: string; ValueName: ""; ValueData: """{app}\climinal.exe"" --dir ""%V"""; Tasks: contextmenu

[Run]
Filename: "{app}\climinal.exe"; Description: "{cm:LaunchProgram,climinal}"; Flags: nowait postinstall skipifsilent

[Code]
var
  RemoveData: Boolean;

{ Where Setup registers the install for Apps & features: the AppId in braces, then _is1. }
function UninstallKey(): String;
begin
  Result := 'Software\Microsoft\Windows\CurrentVersion\Uninstall\' + Chr(123) + '{#AppGuid}' + Chr(125) + '_is1';
end;

{ The numbers of a SemVer version ('1.2.3-pre+meta' gives 1, 2, 3) and its pre-release part. }
procedure SplitVersion(V: String; var N0, N1, N2: Integer; var Pre: String);
var
  I, P: Integer;
  Part: String;
begin
  P := Pos('+', V);
  if P > 0 then V := Copy(V, 1, P - 1);
  P := Pos('-', V);
  if P > 0 then begin
    Pre := Copy(V, P + 1, Length(V));
    V := Copy(V, 1, P - 1);
  end else
    Pre := '';
  for I := 0 to 2 do begin
    P := Pos('.', V);
    if P > 0 then begin
      Part := Copy(V, 1, P - 1);
      V := Copy(V, P + 1, Length(V));
    end else begin
      Part := V;
      V := '';
    end;
    case I of
      0: N0 := StrToIntDef(Part, 0);
      1: N1 := StrToIntDef(Part, 0);
      2: N2 := StrToIntDef(Part, 0);
    end;
  end;
end;

{ <0, 0 or >0 like A compared with B, by SemVer rules (a pre-release comes before its release). }
function CompareSemVer(A, B: String): Integer;
var
  A0, A1, A2, B0, B1, B2: Integer;
  PA, PB: String;
begin
  SplitVersion(A, A0, A1, A2, PA);
  SplitVersion(B, B0, B1, B2, PB);
  if A0 <> B0 then Result := A0 - B0
  else if A1 <> B1 then Result := A1 - B1
  else if A2 <> B2 then Result := A2 - B2
  else if PA = PB then Result := 0
  else if PA = '' then Result := 1
  else if PB = '' then Result := -1
  else Result := CompareText(PA, PB);
end;

function InstalledVersion(): String;
begin
  Result := '';
  if not RegQueryStringValue(HKCU, UninstallKey(), 'DisplayVersion', Result) then
    if not RegQueryStringValue(HKLM, UninstallKey(), 'DisplayVersion', Result) then
      Result := '';
end;

function HasParam(Name: String): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to ParamCount do
    if CompareText(ParamStr(I), Name) = 0 then Result := True;
end;

{ This setup's command line, without what the setup loader adds itself (/SL5=, /DEBUGWND=). }
function SetupParams(): String;
var
  I: Integer;
  P: String;
begin
  Result := '';
  for I := 1 to ParamCount do begin
    P := ParamStr(I);
    if (Pos('/SL5=', Uppercase(P)) <> 1) and (Pos('/DEBUGWND=', Uppercase(P)) <> 1) then
      Result := Result + ' ' + AddQuotes(P);
  end;
end;

{ For all users or for me only. Asked when nothing decides it already: /ALLUSERS or
  /CURRENTUSER, a silent install (per user), or an installed copy (upgraded where it is).
  Returns False to end this setup, after starting it again elevated for all users. }
function ChooseInstallMode(): Boolean;
var
  AllUsers: Boolean;
  Code: Integer;
begin
  Result := True;
  Log('Setup parameters:' + SetupParams());
  if IsAdminInstallMode() or HasParam('/CURRENTUSER') or RegKeyExists(HKCU, UninstallKey()) then exit;
  if RegKeyExists(HKLM, UninstallKey()) then
    AllUsers := True
  else if WizardSilent() then
    AllUsers := False
  else
    case TaskDialogMsgBox(SetupMessage(msgPrivilegesRequiredOverrideInstruction),
        FmtMessage(SetupMessage(msgPrivilegesRequiredOverrideText2), ['climinal']), mbConfirmation,
        MB_YESNOCANCEL, [SetupMessage(msgPrivilegesRequiredOverrideCurrentUserRecommended),
        SetupMessage(msgPrivilegesRequiredOverrideAllUsers)], IDNO) of
      IDYES: AllUsers := False;
      IDNO: AllUsers := True;
    else
      begin
        Result := False;
        exit;
      end;
    end;
  if AllUsers then begin
    Result := False;
    Log('Starting again elevated: /ALLUSERS' + SetupParams());
    if not ShellExec('runas', ExpandConstant('{srcexe}'), '/ALLUSERS' + SetupParams(), '',
        SW_SHOWNORMAL, ewNoWait, Code) then begin
      Log('Could not start elevated: ' + SysErrorMessage(Code));
      SuppressibleMsgBox(CustomMessage('NoAdmin'), mbError, MB_OK, IDOK);
    end;
  end;
end;

function InitializeSetup(): Boolean;
var
  Old: String;
begin
  Result := ChooseInstallMode();
  if not Result then exit;
  Old := InstalledVersion();
  if (Old <> '') and (CompareSemVer(Old, '{#AppVersion}') > 0) then
    { Silent installs go ahead: whoever runs one asked for this version. }
    Result := SuppressibleMsgBox(FmtMessage(CustomMessage('DowngradeText'), [Old, '{#AppVersion}']),
      mbConfirmation, MB_YESNO or MB_DEFBUTTON2, IDYES) = IDYES;
end;

{ climinal's data folder, as the app finds it (FOLDERID_RoamingAppData\climinal). }
function DataDir(): String;
begin
#ifdef TestDataDir
  Result := '{#TestDataDir}';
#else
  Result := ExpandConstant('{userappdata}\climinal');
#endif
end;

{ Counts the programs running from the install folder (climinal, its console hosts and busybox
  shells, telnet),
  leaving copies elsewhere (a portable one) alone, and with Kill ends them. Asks WMI, in process
  and quickly; 0 when WMI cannot answer (the uninstall then goes on as Inno Setup would). }
function AppProcesses(Kill: Boolean): Integer;
var
  Locator, Wmi, Found, Proc: Variant;
  Dir, Path: String;
  I: Integer;
begin
  Result := 0;
  Dir := AddBackslash(ExpandConstant('{app}'));
  try
    Locator := CreateOleObject('WbemScripting.SWbemLocator');
    Wmi := Locator.ConnectServer('.', 'root\CIMV2');
    Found := Wmi.ExecQuery('SELECT ExecutablePath FROM Win32_Process WHERE Name = ''climinal.exe''' +
      ' OR Name = ''busybox.exe'' OR Name = ''telnet.exe'' OR Name = ''OpenConsole.exe''');
    for I := 0 to Found.Count - 1 do
      { One at a time: a shell may already have ended with climinal. }
      try
        Proc := Found.ItemIndex(I);
        if not VarIsNull(Proc.ExecutablePath) then begin
          Path := Proc.ExecutablePath;
          if CompareText(Copy(Path, 1, Length(Dir)), Dir) = 0 then begin
            Result := Result + 1;
            if Kill then Proc.Terminate(0);
          end;
        end;
      except
        Log('A running program could not be checked or ended: ' + GetExceptionMessage());
      end;
  except
    Log('Could not list running programs: ' + GetExceptionMessage());
  end;
end;

{ The choice to keep or remove the data, with a tick box as the task asks for. }
function AskRemoveData(var Remove: Boolean): Boolean;
var
  Form: TSetupForm;
  Text: TNewStaticText;
  Box: TNewCheckBox;
  Ok, Cancel: TNewButton;
begin
  Form := CreateCustomForm(ScaleX(440), ScaleY(170), False, True);
  try
    Form.Caption := CustomMessage('RemoveDataTitle');
    Text := TNewStaticText.Create(Form);
    Text.Parent := Form;
    Text.AutoSize := False;
    Text.WordWrap := True;
    Text.Left := ScaleX(16);
    Text.Top := ScaleY(16);
    Text.Width := Form.ClientWidth - ScaleX(32);
    Text.Height := ScaleY(64);
    Text.Caption := FmtMessage(CustomMessage('RemoveDataText'), [DataDir()]);
    Box := TNewCheckBox.Create(Form);
    Box.Parent := Form;
    Box.Left := ScaleX(16);
    Box.Top := Text.Top + Text.Height + ScaleY(8);
    Box.Width := Form.ClientWidth - ScaleX(32);
    Box.Height := ScaleY(20);
    Box.Caption := CustomMessage('RemoveDataCheck');
    Ok := TNewButton.Create(Form);
    Ok.Parent := Form;
    Ok.Width := ScaleX(90);
    Ok.Height := ScaleY(25);
    Ok.Left := Form.ClientWidth - ScaleX(16) - 2 * Ok.Width - ScaleX(8);
    Ok.Top := Form.ClientHeight - ScaleY(16) - Ok.Height;
    Ok.Caption := CustomMessage('RemoveDataButton');
    Ok.ModalResult := mrOk;
    Ok.Default := True;
    Cancel := TNewButton.Create(Form);
    Cancel.Parent := Form;
    Cancel.Width := Ok.Width;
    Cancel.Height := Ok.Height;
    Cancel.Left := Ok.Left + Ok.Width + ScaleX(8);
    Cancel.Top := Ok.Top;
    Cancel.Caption := SetupMessage(msgButtonCancel);
    Cancel.ModalResult := mrCancel;
    Cancel.Cancel := True;
    Form.ActiveControl := Ok;
    Result := Form.ShowModal() = mrOk;
    Remove := Box.Checked;
  finally
    Form.Free();
  end;
end;

function InitializeUninstall(): Boolean;
var
  I: Integer;
begin
  Result := True;
  { Silent uninstalls keep the data unless /REMOVEUSERDATA is given. }
  if UninstallSilent() then
    RemoveData := HasParam('/REMOVEUSERDATA')
  else if not AskRemoveData(RemoveData) then begin
    Result := False;
    exit;
  end;
  { A running climinal holds its files open, so they could not be removed. }
  if AppProcesses(False) > 0 then begin
    if not UninstallSilent() and
       (MsgBox(CustomMessage('RunningUninstall'), mbConfirmation, MB_YESNO) <> IDYES) then begin
      Result := False;
      exit;
    end;
    AppProcesses(True);
    { Until they are gone and their files can be deleted (at most 10 s). }
    I := 0;
    while (AppProcesses(False) > 0) and (I < 50) do begin
      Sleep(200);
      I := I + 1;
    end;
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep <> usPostUninstall then exit;
  if RemoveData then
    DelTree(DataDir(), True, True, True)
  else
    { Copies of busybox for other shells' PATH: program files, not data. }
    DelTree(AddBackslash(DataDir()) + 'applets', True, True, True);
end;
