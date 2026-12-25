; Instalador de Aediles para Windows (Inno Setup 6). Empaqueta _build/windows/Aediles; lo llama
; build-aux/build-windows.sh, que le pasa la versión.
;
; Instala para la persona que lo ejecuta, sin permisos de administrador, o para todas las del equipo
; si se elige al empezar. Una versión nueva se instala encima de la anterior.

#ifndef AppVersion
  #error Falta la versión: usa build-aux/build-windows.sh
#endif

[Setup]
; Fijo: es lo que hace que las versiones nuevas sustituyan a las anteriores
AppId={{4BDA408E-1A57-4500-A831-B3DAF29294DE}
AppName=Aediles
AppVersion={#AppVersion}
AppVerName=Aediles {#AppVersion}
AppPublisher=Jaime Torres
AppCopyright=GPL-3.0-or-later
VersionInfoVersion={#AppVersion}
DefaultDirName={autopf}\Aediles
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir=..\dist
OutputBaseFilename=aediles-{#AppVersion}-setup
SetupIconFile=..\data\windows\aediles.ico
UninstallDisplayIcon={app}\bin\aediles.exe
UninstallDisplayName=Aediles
WizardStyle=modern
; El idioma del sistema, sin preguntar; solo pregunta si no es ninguno de los dos
ShowLanguageDialog=auto
Compression=lzma2/max
SolidCompression=yes
; La cierra CloseAediles (abajo); esto es por si algún otro programa usa sus ficheros
CloseApplications=force
RestartApplications=no

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"

[CustomMessages]
en.AppComment=Organize your tasks in boards, lists and cards
es.AppComment=Organiza tus tareas en tableros, listas y tarjetas

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[InstallDelete]
; Al actualizar, fuera las bibliotecas de la versión anterior
Type: filesandordirs; Name: "{app}\bin"
Type: filesandordirs; Name: "{app}\lib"
Type: filesandordirs; Name: "{app}\share"

[Files]
Source: "..\_build\windows\Aediles\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\Aediles"; Filename: "{app}\bin\aediles.exe"; Comment: "{cm:AppComment}"
Name: "{autodesktop}\Aediles"; Filename: "{app}\bin\aediles.exe"; Comment: "{cm:AppComment}"; Tasks: desktopicon

[Registry]
; «Iniciar al iniciar sesión» lo apunta la aplicación (src/background.rs); al desinstalar se quita
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: none; ValueName: "Aediles"; Flags: dontcreatekey uninsdeletevalue

[Run]
Filename: "{app}\bin\aediles.exe"; Description: "{cm:LaunchProgram,Aediles}"; Flags: nowait postinstall skipifsilent

[Code]
// Los procesos abiertos desde la carpeta de instalación: la aplicación y el bus de GLib (gdbus.exe)
function InstalledProcesses: Variant;
var
  Folder: String;
  Locator, Service: Variant;
begin
  Folder := ExpandConstant('{app}\bin\');
  StringChangeEx(Folder, '\', '\\', True);
  StringChangeEx(Folder, '''', '\''', True);
  Locator := CreateOleObject('WbemScripting.SWbemLocator');
  Service := Locator.ConnectServer('.', 'root\CIMV2');
  Result := Service.ExecQuery(
    'SELECT * FROM Win32_Process WHERE ExecutablePath LIKE ''' + Folder + '%''');
end;

// Cierra Aediles antes de cambiar o quitar sus ficheros. Primero por las buenas, para que acabe de
// guardar; si sigue en segundo plano (cerrar la ventana solo la oculta), a los 3 segundos se termina.
procedure CloseAediles;
var
  Processes, Process: Variant;
  Code, I: Integer;
begin
  try
    Processes := InstalledProcesses;
    if Processes.Count = 0 then
      Exit;
    Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM aediles.exe', '', SW_HIDE, ewWaitUntilTerminated, Code);
    Sleep(3000);
    Processes := InstalledProcesses;
    for I := 0 to Processes.Count - 1 do begin
      Process := Processes.ItemIndex(I);
      Process.Terminate(0);
    end;
    Sleep(500);
  except
    Log('Could not close Aediles: ' + GetExceptionMessage);
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  CloseAediles;
  Result := '';
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
    CloseAediles;
end;
