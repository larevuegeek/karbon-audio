# Échantillons HE-AAC (SBR, PS) des tests `aac_sbr_tests` : suite FATE de FFmpeg et flux de
# conformité ISO/IEC 14496-26 (accès public ITTF). Téléchargés sous files/heaac, vérifiés par
# SHA-256, jamais exécutés. Hors du manifeste principal : les tests s'en passent s'ils manquent.
$ErrorActionPreference = 'Stop'
$fate = 'https://fate-suite.ffmpeg.org/aac/'
$iso = 'https://standards.iso.org/ittf/PubliclyAvailableStandards/ISO_IEC_14496-26_2010_Bitstreams/DVD1/mpeg4audio-conformance/compressedMp4/'
$files = @(
    @($fate, 'al_sbr_cm_48_2.mp4', '7e7c0390c950eda21775d1a193e05ee703257bed85602884e7d30a8b3c65be90'),
    @($fate, 'al_sbr_hq_cm_48_2.s16', '30e39d88a75e0193d1f3a2cf1c4f15e151f96a86d27dd975ac0508a9871af264'),
    @($fate, 'al_sbr_cm_48_5.1.mp4', 'c49bf6c206e015b26f34d109693ac11e2434edebc321462c75b254d27a49ccf5'),
    @($fate, 'al_sbr_hq_cm_48_5.1.s16', '1831f4cf3ef40434d2a332b7c9b4ec42f76cc8d2c6d388057b3502cd4cfb77b7'),
    @($fate, 'al_sbr_ps_04_new.mp4', 'f5b3271f340162096a153a87e8b67c7e1b69f5c3198a6c6e525daa86ca548bb9'),
    @($fate, 'al_sbr_ps_04_ur.s16', '3079ef561ce89d44b4288c8889ffc36e53eb46c25790e4fc2ac044bbf1d1743b'),
    @($fate, 'al_sbr_ps_06_new.mp4', '19d241d01cc3490a133ade50f3dec58d2872ada855cf0d0f954102e774cd9841'),
    @($fate, 'al_sbr_ps_06_ur.s16', '740ea4371031c220c6df7d86c7cf3a412d20e032da420f918c601a438c57bdb7'),
    @($fate, 'al_sbr_sr_48_2_fsaac48.mp4', 'd0b286c5f9bdb47ee1722ab64775cc507de27744c6a21143ce41fc7410cdbceb'),
    @($fate, 'al_sbr_hq_sr_48_2_fsaac48.s16', '701c77b384ec8261dea54ef65632e3db7405366f73c70d1bb7827e993240c8a0'),
    @($fate, 'sbr_edit_end.mp4', '971f51d5c7d07bba7e981ccc7d1cafc4093be3309dfa64d7892e3f9da8379d98'),
    @($iso, 'al_sbr_sig_48_2_sig0.mp4', 'f115fd344f97ea6bc63e5975556a6e54dc46f4e18ae0f83f408c1488049f74f5'),
    @($iso, 'al960_sbr_ps_00.mp4', 'aa928a889c8d79e73005a467720bae0509c7c0f0d8482b8aa509697f65e5f806'),
    @($iso, 'al_sbr_i_48_1.mp4', 'a9d3621b74e5ffe891308e9524c72b8aff848723d16bc0b4b9908c5ef12d5427')
)
$directory = Join-Path $PSScriptRoot 'files/heaac'
New-Item -ItemType Directory -Path $directory -Force | Out-Null
foreach ($file in $files) {
    $target = Join-Path $directory $file[1]
    if ((Test-Path -LiteralPath $target) -and (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash -eq $file[2]) { continue }
    $partial = $target + '.part'
    Invoke-WebRequest -Uri ($file[0] + $file[1]) -OutFile $partial -UserAgent 'karbon-audio-corpus/1.0'
    if ((Get-FileHash -LiteralPath $partial -Algorithm SHA256).Hash -ne $file[2]) {
        Remove-Item -LiteralPath $partial
        throw ('SHA-256 différent : ' + $file[1])
    }
    Move-Item -LiteralPath $partial -Destination $target -Force
}
Write-Output ('HE-AAC : {0} fichiers' -f $files.Count)
