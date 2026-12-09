# Guards against windows-rs #[implement(...)] COM callbacks that receive
# caller-owned [in] VARIANT or PROPVARIANT values (which windows-rs drops).
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$files = @()
foreach ($dir in @('apps', 'crates')) {
    $path = Join-Path $root $dir
    if (Test-Path $path) {
        $files += Get-ChildItem -Path $path -Filter '*.rs' -Recurse -File
    }
}

$implementCount = 0
$failures = New-Object System.Collections.Generic.List[string]

foreach ($file in $files) {
    $content = Get-Content -Path $file.FullName -Raw
    if (-not $content) { continue }

    $implementMatches = [regex]::Matches($content, '#\[implement\(([^)]+)\)\]')
    if ($implementMatches.Count -eq 0) { continue }

    $rel = $file.FullName.Substring($root.Length + 1).Replace('\', '/')

    foreach ($m in $implementMatches) {
        $implementCount++
        $ifaces = $m.Groups[1].Value
        if ($ifaces -match '\bIUIAutomationPropertyChangedEventHandler\b') {
            $failures.Add("$rel`: #[implement($ifaces)] is banned; use a manual COM vtable with ManuallyDrop<VARIANT>.")
        }
    }

    $implBlocks = [regex]::Matches($content, 'impl\s+[A-Za-z0-9_]+_Impl\s+for\s+[A-Za-z0-9_]+\s*\{([\s\S]*?)^\}', [System.Text.RegularExpressions.RegexOptions]::Multiline)
    foreach ($block in $implBlocks) {
        $body = $block.Groups[1].Value
        $fns = [regex]::Matches($body, 'fn\s+([A-Za-z0-9_]+)\s*\(([\s\S]*?)\)\s*->')
        foreach ($fn in $fns) {
            $fnName = $fn.Groups[1].Value
            $params = $fn.Groups[2].Value
            if ($params -match '\b(VARIANT|PROPVARIANT)\b') {
                $failures.Add("$rel`: $fnName inside *_Impl receives VARIANT/PROPVARIANT under #[implement]; use a manual COM vtable with ManuallyDrop.")
            }
        }
    }
}

if ($failures.Count -gt 0) {
    foreach ($f in $failures) {
        Write-Error $f
    }
    exit 1
}

Write-Output "OK: audited $implementCount #[implement] COM handler(s); no unsafe VARIANT/PROPVARIANT callbacks found."
