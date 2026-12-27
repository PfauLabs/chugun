# The steps of .github/workflows/defender.yml.
param(
    [Parameter(Mandatory)] [ValidateSet('on', 'build', 'ask')] [string] $Step,
    [string] $Archive
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$scanner = "$env:ProgramFiles\Windows Defender\MpCmdRun.exe"
$work = "$env:RUNNER_TEMP\defender"

# The runner has Defender, but its service is off and both disks are on the list of exceptions.
function Enable-Defender {
    $policies = 'HKLM\SOFTWARE\Policies\Microsoft'
    reg delete "$policies\Windows Advanced Threat Protection" /v ForceDefenderPassiveMode /f 2>&1 | Out-Null
    reg delete "$policies\Windows Defender" /f 2>&1 | Out-Null
    sc.exe config WinDefend start= auto | Out-Null
    sc.exe start WinDefend | Out-Null
    & $scanner -wdenable | Out-Null
    foreach ($try in 1..24) {
        if ((Get-Service WinDefend).Status -eq 'Running') { break }
        Start-Sleep 5
    }
    foreach ($try in 1..3) {
        & $scanner -SignatureUpdate
        if (-not $LASTEXITCODE) { break }
        Start-Sleep 10
    }
    # New signatures can stop the service, and it can drop the settings while it starts.
    foreach ($try in 1..20) {
        if ((Get-Service WinDefend).Status -ne 'Running') { sc.exe start WinDefend | Out-Null }
        foreach ($path in (Get-MpPreference -ErrorAction SilentlyContinue).ExclusionPath) {
            Remove-MpPreference -ExclusionPath $path -ErrorAction SilentlyContinue
        }
        Set-MpPreference -DisableRealtimeMonitoring $false -DisableBehaviorMonitoring $false `
            -DisableIOAVProtection $false -DisableScriptScanning $false -DisableBlockAtFirstSeen $false `
            -MAPSReporting 2 -SubmitSamplesConsent 1 -PUAProtection 1 -ErrorAction SilentlyContinue
        Start-Sleep 5
        $status = Get-MpComputerStatus -ErrorAction SilentlyContinue
        $is_on = $status.RealTimeProtectionEnabled -and $status.BehaviorMonitorEnabled
        if ($is_on -and -not (Get-MpPreference).ExclusionPath) { break }
        Start-Sleep 5
    }
    $status | Format-List AMRunningMode, RealTimeProtectionEnabled, BehaviorMonitorEnabled, AntivirusSignatureVersion
    if (-not $is_on) { throw 'Defender is not on' }

    # Each scanner takes this harmless file. The text is in two parts, so that no scanner takes this script.
    $text = 'X5O!P%@AP[4\PZX54(P^)7CC)7}$EICAR' + '-STANDARD-ANTIVIRUS-TEST-FILE!$H+H*'
    $file = "$env:RUNNER_TEMP\eicar.com"
    Set-Content -Path $file -Value $text -NoNewline -ErrorAction SilentlyContinue
    foreach ($try in 1..12) {
        Get-Content $file -ErrorAction SilentlyContinue | Out-Null
        if (Get-MpThreatDetection) { return }
        Start-Sleep 5
    }
    throw 'Defender did not take the test file, so this job would prove nothing'
}

function Build-Project {
    New-Item -ItemType Directory $work -Force | Out-Null
    Expand-Archive $Archive "$work\bin" -Force
    $chugun = (Get-ChildItem "$work\bin" -Recurse -Filter chugun.exe).FullName
    $env:RUSTC_WRAPPER = $chugun
    $env:CHUGUN_STORE = "$work\store"
    & $chugun --version

    cargo new --lib --name app "$work\one"
    Set-Location "$work\one"
    # Macros that read files, variables and the answer of a program.
    cargo add serde --features derive
    cargo add borsh --features derive
    cargo add clap --features derive
    cargo add include_dir paste
    Set-Content src\lib.rs @'
#[derive(serde::Serialize, borsh::BorshSerialize)]
pub struct Data(pub u8);
#[derive(clap::Parser)]
pub struct Args { #[arg(long)] pub a: u8 }
paste::paste! { pub const [<ONE TWO>]: u8 = 1; }
pub static SOURCES: include_dir::Dir<'_> = include_dir::include_dir!("$CARGO_MANIFEST_DIR/src");
'@
    cargo check
    if ($LASTEXITCODE) { throw 'the build failed' }
    New-Item -ItemType Directory "$work\two" | Out-Null
    Copy-Item -Recurse "$work\one\src", "$work\one\Cargo.*" "$work\two"
    Set-Location "$work\two"
    cargo check
    if ($LASTEXITCODE) { throw 'the second build failed' }

    $log = Get-Content "$work\store\chugun.log"
    $log | ForEach-Object { ($_ -split ' ')[2] } | Group-Object | Format-Table Count, Name
    if (($log | Select-String ' hit label=').Count -lt 30) { throw 'the second build did not use the cache' }
    $refused = $log | Select-String 'miss-unpublished'
    if ($refused) { $refused | ForEach-Object { Write-Host $_.Line }; throw 'chugun did not cache a crate, so the watch did not run' }
}

function Get-Answer {
    $program = (Get-ChildItem "$work\bin" -Recurse -Filter chugun.exe).FullName
    if (-not $program) { throw 'chugun.exe is gone' }
    & $scanner -Scan -ScanType 3 -File $program -DisableRemediation
    if ($LASTEXITCODE) { throw "the scan of chugun.exe ended with $LASTEXITCODE" }
    if (-not (Get-MpComputerStatus).RealTimeProtectionEnabled) { throw 'Defender went off' }
    $found = Get-MpThreatDetection | Where-Object { "$($_.Resources)" -notmatch 'eicar\.com' }
    if ($found) { $found | Format-List; throw 'Defender took chugun for a threat' }
    'Defender found nothing.'
}

switch ($Step) {
    'on' { Enable-Defender }
    'build' { Build-Project }
    'ask' { Get-Answer }
}
# The code of the last program is not the answer of the step.
exit 0
