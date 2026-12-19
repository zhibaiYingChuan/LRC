# LRC SessionStart Hook（Trae / Windows PowerShell）
#
# 触发时机：Trae 创建 Session 后、发起第一个对话前。
# 职责：把 LRC 里最近的记忆摘要注入当前会话，让模型开局就知道有哪些历史结论。
#
# 输出约定：stdout 会被 Trae 拼进上下文，因此只输出索引文本，不输出日志。
# 注入预算：LRC_INJECT_MAX_CHARS（默认 1200，下限 300）限制整个索引块字符数；重复条目先去重。
# 端口纪律：默认 3099（本地正式）；开发联调用 $env:LRC_BASE = 'http://127.0.0.1:3111'。
#
# 依赖：PowerShell 5.1+（无需 jq）

$ErrorActionPreference = 'Stop'

$LrcBase    = if ($env:LRC_BASE)    { $env:LRC_BASE }    else { 'http://127.0.0.1:3099' }
$LrcProject = if ($env:LRC_PROJECT) { $env:LRC_PROJECT } else { Split-Path -Leaf (Get-Location).Path }
$LrcToken   = $env:LRC_TOKEN
$Limit      = if ($env:LRC_INDEX_LIMIT) { $env:LRC_INDEX_LIMIT } else { '8' }
$MaxChars   = 1200
if ($env:LRC_INJECT_MAX_CHARS) {
    $Parsed = 0
    if ([int]::TryParse($env:LRC_INJECT_MAX_CHARS, [ref]$Parsed) -and $Parsed -ge 300) { $MaxChars = [Math]::Min($Parsed, 8000) }
}

function ConvertTo-LrcOneLine([string]$Text) {
    if (-not $Text) { return '' }
    return (($Text -replace '\s+', ' ').Trim())
}

# 按字符预算选择能容纳的最大正文行：头部含实际条数，截断时放得下才追加截断说明，绝不突破 MaxChars。
function New-LrcBudgetBlock {
    param(
        [string]$HeaderTemplate,
        [object[]]$BodyLines,
        [int]$MaxChars,
        [string]$Footer = '',
        [string]$TruncatedNote = ''
    )
    $all = @($BodyLines | Where-Object { $_ })
    if ($all.Count -eq 0) { return @{ Text = ''; Count = 0; Truncated = $false } }
    $selected = @()
    for ($i = 0; $i -lt $all.Count; $i++) {
        $trial = @($selected + $all[$i])
        $isTruncated = ($trial.Count -lt $all.Count)
        $header = $HeaderTemplate.Replace('{0}', [string]$trial.Count)
        $parts = @($header) + $trial
        if ($Footer) { $parts += $Footer }
        if ($isTruncated -and $TruncatedNote) { $parts += $TruncatedNote }
        $candidate = ($parts -join "`n")
        if ($candidate.Length -le $MaxChars) {
            $selected = $trial
        } else {
            break
        }
    }
    if ($selected.Count -eq 0) { return @{ Text = ''; Count = 0; Truncated = ($all.Count -gt 0) } }
    $truncated = ($selected.Count -lt $all.Count)
    $parts = @($HeaderTemplate.Replace('{0}', [string]$selected.Count)) + $selected
    if ($Footer) { $parts += $Footer }
    if ($truncated -and $TruncatedNote) { $parts += $TruncatedNote }
    $text = ($parts -join "`n")
    if ($text.Length -gt $MaxChars) {
        $parts = @($HeaderTemplate.Replace('{0}', [string]$selected.Count)) + $selected
        $text = ($parts -join "`n")
    }
    return @{ Text = $text; Count = $selected.Count; Truncated = $truncated }
}

# 显式 HttpWebRequest：Timeout 与 ReadWriteTimeout 同时约束响应头/响应体读取
# （PS 5.1 Invoke-WebRequest 的 -TimeoutSec 不约束响应体，慢响应体可能击穿钩子超时）。
function Invoke-LrcHttpJson {
    param(
        [string]$Uri,
        [string]$Method = 'Get',
        [hashtable]$Headers,
        [int]$TimeoutMs = 8000
    )
    $request = [System.Net.HttpWebRequest][System.Net.WebRequest]::Create($Uri)
    $request.Method = $Method
    $request.Timeout = $TimeoutMs
    $request.ReadWriteTimeout = $TimeoutMs
    if ($Headers) {
        foreach ($key in $Headers.Keys) {
            try { $request.Headers[[string]$key] = [string]$Headers[$key] } catch { }
        }
    }
    $response = $request.GetResponse()
    $stream = $null
    try {
        $stream = $response.GetResponseStream()
        $ms = New-Object System.IO.MemoryStream
        $buffer = New-Object System.Byte[] 8192
        while ($true) {
            $n = $stream.Read($buffer, 0, $buffer.Length)
            if ($n -le 0) { break }
            $ms.Write($buffer, 0, $n)
        }
        return [System.Text.Encoding]::UTF8.GetString($ms.ToArray())
    } finally {
        if ($stream) { $stream.Dispose() }
        $response.Close()
    }
}

try {
    $Headers = @{}
    if ($LrcToken) { $Headers['Authorization'] = "Bearer $LrcToken" }

    # 显式 UTF-8 解码（PS 5.1 的 Invoke-RestMethod 会把无 charset JSON 按 ISO-8859-1 解成乱码）。
    $JsonText = Invoke-LrcHttpJson -Uri "$LrcBase/v1/memories/recent?limit=$Limit" -Method Get `
        -Headers $Headers -TimeoutMs 8000
    $Resp = $JsonText | ConvertFrom-Json

    if ($Resp.memories -and $Resp.memories.Count -gt 0) {
        $seen = @{}
        $lines = @()
        foreach ($m in $Resp.memories) {
            $preview = ''
            if ($null -ne $m.content_preview) { $preview = [string]$m.content_preview }
            $preview = ConvertTo-LrcOneLine $preview
            if (-not $preview) { continue }
            $key = $preview.ToLowerInvariant()
            if ($seen.ContainsKey($key)) { continue }
            $seen[$key] = $true
            $type = ''
            if ($null -ne $m.memory_type) { $type = [string]$m.memory_type }
            $lines += ("{0}. [{1}] {2}" -f ($lines.Count + 1), $type, $preview)
        }
        if ($lines.Count -gt 0) {
            $tpl = "【LRC 记忆索引 · 项目 $LrcProject · 最近 {0} 条】"
            $block = New-LrcBudgetBlock -HeaderTemplate $tpl -BodyLines $lines -MaxChars $MaxChars `
                -Footer '—— 以上为索引摘要。涉及项目历史 / 用户偏好 / 既有决策时，先调用 recall 取全文，不要直接 Read/Grep。' `
                -TruncatedNote '（已按注入预算截断；完整内容用 recall 取回）'
            if ($block.Text) {
                Write-Output $block.Text
                if ($env:LRC_HOOK_LOG) {
                    try {
                        $stat = "session-start-inject project={0} items={1} chars={2} truncated={3}" -f $LrcProject, $block.Count, $block.Text.Length, $block.Truncated
                        Add-Content -LiteralPath $env:LRC_HOOK_LOG -Value ("{0} {1}" -f (Get-Date -Format o), $stat) -Encoding UTF8 -ErrorAction SilentlyContinue
                    } catch { }
                }
            }
        }
    }
} catch {
    # 服务未启动 / 端口不符：静默降级，不污染上下文
    exit 0
}
