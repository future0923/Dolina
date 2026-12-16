# Windows PowerShell 5.1 and PowerShell 7. Only the installer process uses UTF-8.
$ErrorActionPreference = 'Stop'
$previousEncoding = [Console]::OutputEncoding
try {
    [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
    $profileDir = $env:USERPROFILE
    if (-not $profileDir -or -not [IO.Path]::IsPathRooted($profileDir)) {
        throw '请使用当前 Windows 用户运行安装程序。'
    }
    $dest = [IO.Path]::GetFullPath((Join-Path $profileDir '.dolina/magpie-agent-dolina'))
    $files = 'package.json', 'agent.js', 'README.md', 'README.zh-CN.md'
    foreach ($file in $files) {
        if (-not (Test-Path -LiteralPath (Join-Path $PSScriptRoot $file) -PathType Leaf)) {
            throw '请先完整解压 Dolina 插件，再运行安装程序。'
        }
    }

    function Find-Magpie {
        if ($env:MAGPIE_BIN) { return $env:MAGPIE_BIN }
        $app = Get-Command -Name magpie.com, magpie.exe, magpie.cmd -CommandType Application -ErrorAction SilentlyContinue |
            Select-Object -First 1
        if ($app) { return $app.Source }
        $key = Get-Item -LiteralPath 'HKCU:\Software\Microsoft\Windows\CurrentVersion\App Paths\magpie.exe' -ErrorAction SilentlyContinue
        if ($key) {
            $path = $key.GetValue('')
            if ($path -and (Test-Path -LiteralPath $path -PathType Leaf)) { return $path }
        }
        foreach ($base in "$env:LOCALAPPDATA\Programs", $env:LOCALAPPDATA, $env:ProgramFiles, ${env:ProgramFiles(x86)}, $profileDir) {
            if (-not $base) { continue }
            foreach ($exe in 'magpie\magpie.com', 'magpie\magpie.exe', '.local\bin\magpie.exe') {
                $path = Join-Path $base $exe
                if (Test-Path -LiteralPath $path -PathType Leaf) { return $path }
            }
        }
    }
    $magpie = Find-Magpie
    if (-not $magpie -or -not (Test-Path -LiteralPath $magpie -PathType Leaf)) {
        throw '未找到 Magpie。请安装 Magpie，或用 MAGPIE_BIN 指定可执行文件的完整路径。'
    }

    function Get-PluginHash([string]$filePath) {
        $hasher = [Security.Cryptography.SHA256]::Create()
        try { return [Convert]::ToBase64String($hasher.ComputeHash([IO.File]::ReadAllBytes($filePath))) }
        finally { $hasher.Dispose() }
    }

    function Get-Registration {
        $json = & $magpie plugin list --json
        if ($LASTEXITCODE -ne 0 -or -not $json) { throw '无法读取 Magpie 插件列表。' }
        # Magpie returns [] when the list is empty, otherwise {plugins:[...]}.
        $list = ($json -join [Environment]::NewLine) | ConvertFrom-Json
        $state = $null
        foreach ($entry in $list.plugins) {
            $path = $entry.spec
            if ($path -eq $dest) {
                $state = $entry
            } elseif ([IO.Path]::IsPathRooted($path) -and
                ($path -eq $PSScriptRoot -or [IO.Path]::GetFileName($path) -in 'magpie-agent-dolina','magpie-dolina')) {
                throw "Magpie 仍引用旧目录 $path。请先在 Magpie 断开 Dolina 并移除旧插件，然后重新安装。暂时保留旧目录。"
            }
        }
        return $state
    }
    $registration = Get-Registration
    $folder = [IO.Directory]::CreateDirectory($dest)
    if ($folder.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw "插件目录是链接，请检查 $dest"
    }
    $stage = [IO.Directory]::CreateDirectory((Join-Path $dest ([IO.Path]::GetRandomFileName())))
    try {
        foreach ($file in $files) {
            $target = Join-Path $dest $file
            if (Test-Path -LiteralPath $target) {
                $item = Get-Item -LiteralPath $target -Force
                if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                    throw "目标文件异常 $target"
                }
            }
            [IO.File]::Copy((Join-Path $PSScriptRoot $file), (Join-Path $stage.FullName $file))
        }
        foreach ($file in $files) {
            $target = Join-Path $dest $file
            $source = Join-Path $stage.FullName $file
            if ([IO.File]::Exists($target)) {
                if ((Get-PluginHash $source) -ne (Get-PluginHash $target)) {
                    [IO.File]::Replace($source, $target, (Join-Path $stage.FullName "$file.old"))
                }
            } else {
                [IO.File]::Move($source, $target)
            }
        }
    } finally {
        Remove-Item -LiteralPath $stage.FullName -Recurse -Force
    }
    if (-not $registration) {
        & $magpie plugin add $dest | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'Magpie 添加插件失败，请检查上方错误。' }
    }
    $registration = Get-Registration
    if (-not $registration) { throw '未能确认 Magpie 的注册路径，请保留下载目录。' }
    Write-Host "已安装到 $dest"
    if ($PSScriptRoot -eq $dest) {
        Write-Host '请保留此固定目录，只删除 ZIP。'
    } else {
        Write-Host '可以删除插件 ZIP 和解压目录。'
    }
    if ($registration.off) { Write-Host '插件处于停用状态，请先在 Magpie 中启用。' }
    Write-Host '打开 Magpie 的「Agent → Dolina」选择模型。'
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 1
} finally {
    [Console]::OutputEncoding = $previousEncoding
}
