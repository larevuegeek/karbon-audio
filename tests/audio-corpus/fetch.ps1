param([switch]$RecordHashes)

$ErrorActionPreference = 'Stop'
$manifestPath = Join-Path $PSScriptRoot 'manifest.json'
$manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
$rootPrefix = [System.IO.Path]::GetFullPath($PSScriptRoot).TrimEnd('\', '/') + [System.IO.Path]::DirectorySeparatorChar
$client = [System.Net.Http.HttpClient]::new()
$client.Timeout = [TimeSpan]::FromSeconds(45)
$client.DefaultRequestHeaders.UserAgent.ParseAdd('karbon-audio-corpus/1.0')
$entries = @($manifest.files) + @($manifest.references)
$done = 0
$lastUpdate = [DateTime]::UtcNow
try {
    foreach ($entry in $entries) {
        if (-not $RecordHashes -and -not $entry.sha256) { throw ('Empreinte absente : ' + $entry.id) }
        $uri = [uri]$entry.url
        if ($uri.Scheme -ne 'https' -or $uri.Host -notin @('raw.githubusercontent.com', 'fate-suite.ffmpeg.org')) { throw ('Source non autorisée : ' + $entry.url) }
        $target = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot $entry.local_path))
        if (-not $target.StartsWith($rootPrefix, [StringComparison]::OrdinalIgnoreCase)) { throw 'Chemin hors du corpus' }
        $present = Test-Path -LiteralPath $target
        if (-not ($present -and $entry.sha256 -and (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash -eq $entry.sha256)) {
            New-Item -ItemType Directory -Path ([System.IO.Path]::GetDirectoryName($target)) -Force | Out-Null
            $partial = $target + '.part'
            $response = $null
            $inputStream = $null
            $outputStream = $null
            try {
                $response = $client.GetAsync($uri, [System.Net.Http.HttpCompletionOption]::ResponseHeadersRead).GetAwaiter().GetResult()
                $response.EnsureSuccessStatusCode() | Out-Null
                $inputStream = $response.Content.ReadAsStreamAsync().GetAwaiter().GetResult()
                $outputStream = [System.IO.File]::Open($partial, [System.IO.FileMode]::Create, [System.IO.FileAccess]::Write)
                $buffer = New-Object byte[] 65536
                $size = 0L
                while (($count = $inputStream.Read($buffer, 0, $buffer.Length)) -gt 0) {
                    $size += $count
                    if ($size -gt 20MB) { throw ('Limite de 20 Mio dépassée : ' + $entry.id) }
                    $outputStream.Write($buffer, 0, $count)
                }
                $outputStream.Dispose()
                $outputStream = $null
                if ($null -ne $entry.size -and $size -ne $entry.size) { throw ('Taille différente : ' + $entry.id) }
                $hash = (Get-FileHash -LiteralPath $partial -Algorithm SHA256).Hash.ToLowerInvariant()
                if ($entry.sha256 -and $hash -ne $entry.sha256) { throw ('SHA-256 différent : ' + $entry.id) }
                Move-Item -LiteralPath $partial -Destination $target -Force
                if ($RecordHashes) { $entry.sha256 = $hash; $entry.size = $size }
            } finally {
                if ($null -ne $outputStream) { $outputStream.Dispose() }
                if ($null -ne $inputStream) { $inputStream.Dispose() }
                if ($null -ne $response) { $response.Dispose() }
                if (Test-Path -LiteralPath $partial) { Remove-Item -LiteralPath $partial }
            }
        }
        $done++
        if (([DateTime]::UtcNow - $lastUpdate).TotalSeconds -ge 1 -or $done -eq $entries.Count) {
            Write-Output ('Corpus : {0}/{1} fichiers' -f $done, $entries.Count)
            $lastUpdate = [DateTime]::UtcNow
        }
    }
} finally {
    $client.Dispose()
    if ($RecordHashes) { $manifest | ConvertTo-Json -Depth 15 | Set-Content -LiteralPath $manifestPath -Encoding utf8 }
}
