# Native pwsh, packaged CLI only. Keep the fixture out of the release checkout.
param([switch]$Consumer, [switch]$CargoOwned)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$repo = (Resolve-Path "$PSScriptRoot/..").Path
$bin = $env:KIRI_TOOL_BIN
if ($Consumer) {
    Write-Host 'Standard-user probe started.'
    $bin = "$PSScriptRoot\toolchain\bin"
    $env:USERPROFILE = [Environment]::GetFolderPath('UserProfile')
    $env:LOCALAPPDATA = [Environment]::GetFolderPath('LocalApplicationData')
    $env:APPDATA = [Environment]::GetFolderPath('ApplicationData')
    $env:TEMP = $env:TMP = "$env:LOCALAPPDATA\Temp"
    [IO.Directory]::CreateDirectory($env:TEMP) | Out-Null
}
$cargo = Join-Path $bin cargo.exe
if ((& "$bin/rustc.exe" -Vv) -notcontains 'host: x86_64-pc-windows-msvc') { throw 'not native x64 MSVC' }
$env:PATH = "$bin;$env:PATH"
$env:CARGO_NET_OFFLINE = 'true'
$base = Join-Path $env:USERPROFILE ("Kiri acceptance " + [guid]::NewGuid())
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User
$acl = [Security.AccessControl.DirectorySecurity]::new()
$acl.SetOwner($sid)
$acl.SetAccessRuleProtection($true, $false)
$acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($sid, 'FullControl', 'ContainerInherit,ObjectInherit', 'None', 'Allow'))
[IO.FileSystemAclExtensions]::Create([IO.DirectoryInfo]::new($base), $acl)
$cache = "$base\private cache"
$project = "$base\workspace edit"
function Put($name, $value) { [IO.File]::WriteAllText($name, $value) }
function Probe([string]$store, [string[]]$options, [int]$code, [string[]]$required, [switch]$Refusal, [switch]$PassThru) {
    $PSNativeCommandUseErrorActionPreference = $false
    $mode = @()
    if ($CargoOwned) { $mode = @('--cargo-owned') }
    $lines = @(& $cargo kiri local @mode $store @options 2>&1 | ForEach-Object { "$_" })
    $actual = $LASTEXITCODE
    $log = $lines -join "`n"
    Write-Host $log
    if ($Refusal) {
        if (!$actual -or $log -match '(?m)^KIRI local .*target=') { throw 'expected refusal before target selection' }
    } elseif ($actual -ne $code) { throw "expected exit $code; got $actual" }
    foreach ($pattern in $required) { if ($log -notmatch $pattern) { throw "missing $pattern" } }
    if ($PassThru) { return $log }
}
try {
    if (!$Consumer) {
        Set-Location $repo
        & $cargo package --locked --offline --no-verify --target-dir "$base\pkg"
        $archive = @(Get-ChildItem "$base\pkg\package\*.crate")
        if ($archive.Count -ne 1) { throw 'expected one .crate' }
        $extract = New-Item -ItemType Directory "$base\archive"
        tar.exe -xf $archive[0].FullName -C $extract.FullName
        $source = Join-Path $extract.FullName $archive[0].BaseName
        Set-Location $base
        & $cargo install --locked --offline --path $source --root "$base\install" --target-dir "$base\install target"
        # Hosted jobs are administrators. Do not waive the product's elevation gate:
        # stage read-only tools for a disposable standard account and load its profile.
        $stage = Join-Path $env:SystemDrive ("\KiriTools" + [guid]::NewGuid().ToString('N'))
        $name = 'kiriprobe'
        $secret = ConvertTo-SecureString ("1aA!" + [guid]::NewGuid()) -AsPlainText -Force
        $user = New-LocalUser -Name $name -Password $secret
        try {
            New-Item -ItemType Directory $stage | Out-Null
            icacls.exe $stage /inheritance:r /grant:r '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' "*$($user.SID):(OI)(CI)RX"
            Copy-Item (Split-Path $bin) "$stage\toolchain" -Recurse
            Copy-Item "$base\install\bin" "$stage\installed" -Recurse
            Copy-Item $PSCommandPath "$stage\probe.ps1"
            $cred = [pscredential]::new("$env:COMPUTERNAME\$name", $secret)
            $pwsh = (Get-Process -Id $PID).Path
            # Capture from process startup, not from inside the child's profile.
            # Parent owns the logs. Don't pass job environment or log credentials.
            $stdout = "$base\child.stdout"
            $stderr = "$base\child.stderr"
            $childArgs = @('-NoProfile','-NonInteractive','-File',"$stage\probe.ps1",'-Consumer')
            if ($CargoOwned) {
                Copy-Item "$PSScriptRoot\check-windows-member-edit.ps1" $stage
                $childArgs += '-CargoOwned'
            }
            $p = Start-Process $pwsh -WorkingDirectory $stage -ArgumentList $childArgs -Credential $cred -LoadUserProfile -UseNewEnvironment -RedirectStandardOutput $stdout -RedirectStandardError $stderr -Wait -PassThru
            Write-Host "Standard-user pwsh exited $($p.ExitCode)"
            Get-Content -LiteralPath $stdout,$stderr
            if ($p.ExitCode -ne 0) { throw "standard user acceptance failed ($($p.ExitCode))" }
            if (!(Select-String -LiteralPath $stdout -SimpleMatch 'Native Windows packaged install, real tests, edit and custody controls passed.' -Quiet)) { throw 'standard user did not complete acceptance' }
        } finally {
            Remove-LocalUser -Name $user.Name
            if (Test-Path $stage) { Remove-Item -LiteralPath $stage -Force -Recurse }
        }
        return
    }
    $installed = "$PSScriptRoot\installed\cargo-kiri.exe"
    $env:PATH = "$bin;$PSScriptRoot\installed;$env:SystemRoot\System32;$env:SystemRoot"
    if ((Get-Command cargo-kiri.exe).Source -ne $installed) { throw 'wrong CLI' }
    $env:CARGO_HOME = (New-Item -ItemType Directory "$base\consumer home").FullName
    $env:HOME = $env:USERPROFILE
    New-Item -ItemType Directory $cache, "$project\src" | Out-Null
    Set-Location $project
    if ($CargoOwned) {
        $opts = @('test','-p','app','--test','contract','--verbose')
        & "$PSScriptRoot\check-windows-member-edit.ps1"
    } else {
        Put "$project\Cargo.toml" "[package]`nname='winprobe'`nversion='0.1.0'`nedition='2021'`n"
        $test = '#[test] fn runtime_input() { assert_eq!(std::fs::read_to_string("input").unwrap(), "pass"); }'
        $test += ' #[test] fn no_inherited_linker_search() { assert_ne!(std::env::var("LIB").as_deref(), Ok("KIRI_CALLER_LIB")); }'
        Put "$project\src\lib.rs" $test
        $opts = @('test','--lib','--verbose')
        Put "$project\input" 'pass'

        # The admin install does not prove that the standard account can discover
        # the MSVC linker and SDK. Use the same staged Cargo, PATH and fixture,
        # but a sibling checkout so Cargo.lock and target never prime Kiri's probe.
        $control = "$base\plain Cargo control"
        Copy-Item -LiteralPath $project -Destination $control -Recurse
        Push-Location -LiteralPath $control
        try {
            Write-Host 'Standard-user plain Cargo link-and-run control started.'
            $PSNativeCommandUseErrorActionPreference = $false
            $output = @(& $cargo @opts --offline 2>&1 | ForEach-Object { "$_" })
            $status = $LASTEXITCODE
            $output | ForEach-Object { Write-Host $_ }
            if ($status -ne 0 -or $output -notcontains 'test runtime_input ... ok') {
                throw "Standard-user plain Cargo did not link and run runtime_input (exit $status); Kiri not tested."
            }
            Write-Host 'Standard-user plain Cargo linked and ran runtime_input; testing Kiri next.'
        } finally {
            $PSNativeCommandUseErrorActionPreference = $true
            Pop-Location
        }

        $env:LIB = 'KIRI_CALLER_LIB'
        try {
            Probe $cache $opts 0 @('(?m)^KIRI local cold target=', 'test runtime_input \.\.\. ok', 'test no_inherited_linker_search \.\.\. ok')
        } finally { Remove-Item Env:LIB }
        Put "$project\input" 'fail'
        Probe $cache $opts 101 @('(?m)^KIRI local retained target=', '(?m)^\s*Fresh winprobe v', 'test runtime_input \.\.\. FAILED')
        Put "$project\input" 'pass'
        Probe $cache $opts 0 @('(?m)^KIRI local retained target=', '(?m)^\s*Fresh winprobe v', 'test runtime_input \.\.\. ok')
        Put "$project\src\lib.rs" ($test + "`n#[test] fn workspace_edit() {}")
        Probe $cache $opts 0 @('(?m)^KIRI local cold target=', 'test workspace_edit \.\.\. ok')
    }

    $other = (New-Item -ItemType Directory "$base\other").FullName
    $everyone = [Security.Principal.SecurityIdentifier]::new('S-1-1-0')
    $weak = Get-Acl $other
    $weak.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($everyone, 'ReadAndExecute', 'Allow'))
    Set-Acl $other $weak
    Probe $other $opts 0 @('ACL') -Refusal
    $junction = (New-Item -ItemType Junction -Path "$base\alias" -Target $cache).FullName
    Probe $junction $opts 0 @('reparse') -Refusal
    [IO.Directory]::Delete($junction)
    $target = @(Get-ChildItem $cache -Directory)[0].FullName
    $junction = (New-Item -ItemType Junction -Path "$target\alias" -Target $other).FullName
    try { Probe $cache $opts 0 @('reparse') -Refusal } finally { [IO.Directory]::Delete($junction) }
    Put "$base\outside" 'sentinel'
    $link = New-Item -ItemType HardLink -Path "$target\outside-link" -Target "$base\outside"
    try { Probe $cache $opts 0 @('hard link') -Refusal } finally { Remove-Item -LiteralPath $link.FullName }
    Probe ($project.ToUpperInvariant()) $opts 0 @('outside checkout') -Refusal
    $savedPath = $env:PATH
    $fakeBin = (New-Item -ItemType Directory "$base\fake tools").FullName
    Put "$fakeBin\rustc.cmd" 'exit /b 99'
    $env:PATH = "$fakeBin;$savedPath"
    try { Probe $cache $opts 0 @('direct native toolchain') -Refusal } finally { $env:PATH = $savedPath }
    $env:RUSTC_WRAPPER = 'forbidden.exe'
    try { Probe $cache $opts 0 @('override') -Refusal } finally { Remove-Item Env:RUSTC_WRAPPER }
    Write-Host 'Native Windows packaged install, real tests, edit and custody controls passed.'
} finally {
    Set-Location $repo
    Remove-Item -LiteralPath $base -Recurse -Force
}
