# Invoked inside check-native-windows.ps1's isolated standard-user environment.
New-Item -ItemType Directory 'app/tests','member/src' | Out-Null
Put "$project/Cargo.toml" "[workspace]`nmembers=['app','member']`nresolver='2'`n"
foreach ($name in 'app','member') {
    $manifest = "[package]`nname='$name'`nversion='0.1.0'`nedition='2021'`n"
    if ($name -eq 'app') { $manifest += "[dependencies]`nmember={path='../member'}`n" }
    Put "$project/$name/Cargo.toml" $manifest
}
Put "$project/member/src/lib.rs" 'pub const VALUE: &str = include_str!("../value");'
Put "$project/app/tests/contract.rs" '#[test] fn matches_runtime() { assert_eq!(member::VALUE, std::fs::read_to_string("expected").unwrap()); }'
Put "$project/member/value" 'first'
Put "$project/app/expected" 'first'
& $cargo generate-lockfile --offline

function Phase($phase, $mode, $code, $verdict, [bool]$compile) {
    Write-Host "Checking $phase against an empty Cargo target."
    $oracle = "$base/control-$phase"
    if (Test-Path -LiteralPath $oracle) { throw 'control target already exists' }
    $PSNativeCommandUseErrorActionPreference = $false
    $lines = @(& $cargo @opts --locked --offline --target-dir $oracle 2>&1 | ForEach-Object { "$_" })
    $status = $LASTEXITCODE
    $lines | ForEach-Object { Write-Host $_ }
    $testLine = "test matches_runtime ... $verdict"
    if ($status -ne $code -or $lines -cnotcontains $testLine) { throw "$phase Cargo verdict mismatch (exit $status)" }

    $log = Probe $cache $opts $code @("(?m)^$([regex]::Escape($testLine))$") -PassThru
    $selection = [regex]::Matches($log, "(?m)^KIRI local cargo-owned $mode target=(.+)$")
    if ($selection.Count -ne 1) { throw "$phase expected one $mode Cargo-owned target" }
    foreach ($crate in 'member','app') {
        $activity = if ($compile) { 'Compiling' } else { 'Fresh' }
        if ($log -notmatch "(?m)^\s*$activity $crate v") { throw "$phase missing $activity $crate" }
    }
    if (!$compile -and $log -match '(?m)^\s*Compiling ') { throw "$phase unexpectedly compiled" }
    return $selection[0].Groups[1].Value
}

$initial = Phase 'baseline' 'cold' 0 'ok' $true
Put "$project/member/value" 'second'
$red = Phase 'dependency' 'retained' 101 'FAILED' $true
Put "$project/app/expected" 'second'
$green = Phase 'runtime' 'retained' 0 'ok' $false
if ($initial -cne $red -or $initial -cne $green) { throw 'Cargo-owned target identity changed' }
