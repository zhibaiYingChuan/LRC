# LRC UserPromptSubmit Hook（Trae / Windows PowerShell）
#
# 触发时机：用户每次提交 prompt 之前。
# 职责：
#   1) "稀释"：把 LRC 的强制规则重新推到模型注意力里，避免长会话中规则被稀释；
#      命中"历史/偏好/决策"类关键词时，额外注入记忆索引。
#   2) 长会话治理：按 session 记录轮次，周期性提醒"先沉淀结论，再提示用户点击 Trae 上下文使用率 → 压缩按钮"；
#      识别上下文压缩消息并记下待恢复标记；下一条正常 prompt 优先注入「结构化交接卡」——
#      统一调用服务端 /v1/context/handoff（v0.11.10 跨宿主核心：服务端按 event_id=="session:<sid>"
#      精确过滤本会话 model_declared 结论，并统一做类型标签、去重与字符预算）；同时每个正常轮次
#      附带小预算交接卡，兜底 Trae 自动压缩。
#      （实测 2026-12-19：点击「压缩」按钮后 Trae 发出的 UserPromptSubmit 载荷是纯文本 prompt="/compact "，
#       无 query 字段；内置 Agent 会话随后执行 CompactFake 完成压缩。结构化 slash_command compact
#       action query 仍保留兼容；所有压缩识别统一过内置 Agent 门禁，自定义 agent 不置 pending。
#       另实测：超窗/长任务中的自动压缩不产生 /compact UserPromptSubmit，无法置 pending，故需每轮小卡兜底。
#       LRC 不拦截、不替代宿主压缩）
#
# 输出约定：stdout 会被拼进本轮上下文，因此只输出提示文本，不输出日志（LRC_HOOK_LOG 设置时另行落盘）。
# 环境变量：LRC_GOVERNANCE_TURNS = 每多少轮提醒一次，默认 8；0 = 关闭长会话治理。
#           LRC_INJECT_MAX_CHARS = 记忆索引总字符预算，默认 1200（下限 300）。
#           LRC_HANDOFF_MAX_CHARS = 交接卡总字符预算，默认 800（下限 300）。
#           LRC_HANDOFF_FALLBACK = 1（默认）启用正常轮次小交接卡兜底；0 关闭。
#           索引/交接卡均做去重；LRC_HOOK_LOG 设置后把注入统计（kind/items/chars/truncated）追加到日志。
# 端口纪律：默认 3099；开发联调用 $env:LRC_BASE = 'http://127.0.0.1:3111'。
#
# 依赖：PowerShell 5.1+（无需 jq，用 ConvertFrom-Json）

param(
    # 宿主若支持直接传参，用 -PromptText "..."；否则走 stdin / 环境变量
    [string]$PromptText = ''
)

$ErrorActionPreference = 'Stop'
$HookStopwatch = [System.Diagnostics.Stopwatch]::StartNew()

$LrcBase    = if ($env:LRC_BASE)    { $env:LRC_BASE }    else { 'http://127.0.0.1:3099' }
$LrcProject = if ($env:LRC_PROJECT) { $env:LRC_PROJECT }
              elseif ($env:TRAE_PROJECT_DIR)   { Split-Path -Leaf $env:TRAE_PROJECT_DIR }
              elseif ($env:CLAUDE_PROJECT_DIR) { Split-Path -Leaf $env:CLAUDE_PROJECT_DIR }
              else { Split-Path -Leaf (Get-Location).Path }
$LrcToken   = $env:LRC_TOKEN
$AlwaysRemind = if ($env:LRC_ALWAYS_REMIND) { $env:LRC_ALWAYS_REMIND } else { '1' }

# ---- 长会话治理配置 ----
# LRC_GOVERNANCE_TURNS：每多少个用户轮次注入一次会话治理提醒；默认 8，0 = 关闭。
$GovernanceTurns = 8
$GovRaw = $env:LRC_GOVERNANCE_TURNS
if ($GovRaw) {
    $GovParsed = 0
    if ([int]::TryParse($GovRaw, [ref]$GovParsed) -and $GovParsed -ge 0) { $GovernanceTurns = $GovParsed }
}

# ---- 注入预算与交接卡配置 ----
$InjectMaxChars = 1200
if ($env:LRC_INJECT_MAX_CHARS) {
    $Parsed = 0
    if ([int]::TryParse($env:LRC_INJECT_MAX_CHARS, [ref]$Parsed) -and $Parsed -ge 300) { $InjectMaxChars = [Math]::Min($Parsed, 8000) }
}
$HandoffMaxChars = 800
if ($env:LRC_HANDOFF_MAX_CHARS) {
    $Parsed = 0
    if ([int]::TryParse($env:LRC_HANDOFF_MAX_CHARS, [ref]$Parsed) -and $Parsed -ge 300) { $HandoffMaxChars = [Math]::Min($Parsed, 4000) }
}
$HandoffFallback = ($env:LRC_HANDOFF_FALLBACK -ne '0')

# 状态文件只存轮次与标记，不存 prompt 正文；按 session_id 的 SHA256 前 16 位命名，
# 放在系统临时目录，7 天未更新的旧文件会顺带清理。
function Get-LrcGovernanceStatePath([string]$SessionKey) {
    $dir = Join-Path ([System.IO.Path]::GetTempPath()) 'lrc-hook-state'
    if (-not (Test-Path -LiteralPath $dir)) {
        New-Item -ItemType Directory -Path $dir -Force | Out-Null
    }
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $hash = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($SessionKey))
    } finally {
        $sha.Dispose()
    }
    $hex = ([System.BitConverter]::ToString($hash).Replace('-', '')).ToLowerInvariant()
    return (Join-Path $dir ("session-" + $hex.Substring(0, 16) + '.json'))
}

function Read-LrcGovernanceState([string]$StatePath) {
    $state = [pscustomobject]@{ turns = 0; pending_after_compact = 0 }
    if (Test-Path -LiteralPath $StatePath) {
        try {
            $loaded = Get-Content -LiteralPath $StatePath -Raw -Encoding UTF8 | ConvertFrom-Json
            if ($null -ne $loaded.turns) { $state.turns = [int]$loaded.turns }
            if ($null -ne $loaded.pending_after_compact) { $state.pending_after_compact = [int]$loaded.pending_after_compact }
        } catch { }
    }
    return $state
}

function Save-LrcGovernanceState([string]$StatePath, $State) {
    $tmp = ''
    try {
        $json = $State | ConvertTo-Json -Compress
        # 临时文件 + 替换：避免写到一半被读取或进程中断留下半截 JSON
        $tmp = "$StatePath.$PID.tmp"
        [System.IO.File]::WriteAllText($tmp, $json, [System.Text.Encoding]::UTF8)
        if ([System.IO.File]::Exists($StatePath)) {
            try {
                [System.IO.File]::Replace($tmp, $StatePath, [NullString]::Value)
            } catch {
                [System.IO.File]::Copy($tmp, $StatePath, $true)
                [System.IO.File]::Delete($tmp)
            }
        } else {
            try {
                [System.IO.File]::Move($tmp, $StatePath)
            } catch {
                # 首次落盘竞态（其他进程已创建）：回退原子替换
                if ([System.IO.File]::Exists($StatePath)) {
                    [System.IO.File]::Replace($tmp, $StatePath, [NullString]::Value)
                } else { throw }
            }
        }
    } catch {
        if ($tmp -and [System.IO.File]::Exists($tmp)) { try { [System.IO.File]::Delete($tmp) } catch { } }
    }
}

function Clear-StaleLrcGovernanceState([string]$StateDir) {
    try {
        $cutoff = (Get-Date).AddDays(-7)
        foreach ($pattern in @('session-*.json', 'session-*.tmp')) {
            Get-ChildItem -LiteralPath $StateDir -Filter $pattern -File -ErrorAction SilentlyContinue |
                Where-Object { $_.LastWriteTime -lt $cutoff } |
                Remove-Item -Force -ErrorAction SilentlyContinue
        }
    } catch { }
}

# ---- 注入块预算/去重辅助函数 ----
# 所有提示块（全局索引、交接卡）统一做空白归一、去重与字符预算截断，
# 保证任何一次注入都不突破 LRC_INJECT_MAX_CHARS / LRC_HANDOFF_MAX_CHARS。
function Write-LrcHookLog([string]$Message) {
    if (-not $env:LRC_HOOK_LOG) { return }
    try {
        $elapsed = if ($HookStopwatch) { [int]$HookStopwatch.ElapsedMilliseconds } else { 0 }
        Add-Content -LiteralPath $env:LRC_HOOK_LOG -Value ("{0} {1} elapsed_ms={2}" -f (Get-Date -Format o), $Message, $elapsed) -Encoding UTF8 -ErrorAction SilentlyContinue
    } catch { }
}

function ConvertTo-LrcOneLine([string]$Text) {
    if (-not $Text) { return '' }
    return (($Text -replace '\s+', ' ').Trim())
}

# 按字符预算选择能容纳的最大正文行：头部含实际上榜条数，截断时优先保留头部+正文，
# 放得下才追加 Footer / TruncatedNote，绝不突破 MaxChars。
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

# 发送 HTTP JSON 请求并按 UTF-8 解码响应体。
# 不用 Invoke-WebRequest：PS 5.1 的 -TimeoutSec 只约束响应头获取，不约束响应体读取（实测响应体停滞
# 可超过 7 秒）；这里显式用 HttpWebRequest 同时设置 Timeout 与 ReadWriteTimeout，避免击穿钩子总超时。
function Invoke-LrcHttpJson {
    param(
        [string]$Uri,
        [string]$Method = 'Get',
        [hashtable]$Headers,
        [byte[]]$Body = $null,
        [string]$ContentType = '',
        [int]$TimeoutMs = 4000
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
    if ($null -ne $Body) {
        if ($ContentType) { $request.ContentType = $ContentType }
        $request.ContentLength = $Body.Length
        $reqStream = $request.GetRequestStream()
        try { $reqStream.Write($Body, 0, $Body.Length) } finally { $reqStream.Close() }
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

# 拉取全局最近记忆（保持原端点），去重后按字符预算生成索引块。
function Get-LrcIndexBlock {
    param(
        [string]$LrcBase,
        [string]$LrcProject,
        [hashtable]$Headers,
        [int]$MaxChars
    )
    try {
        # 显式 UTF-8 解码（PS 5.1 的 Invoke-RestMethod 会把无 charset JSON 按 ISO-8859-1 解成乱码）。
        $JsonText = Invoke-LrcHttpJson -Uri "$LrcBase/v1/memories/recent?limit=8" -Method Get `
            -Headers $Headers -TimeoutMs 4000
        $Resp = $JsonText | ConvertFrom-Json
        if (-not $Resp.memories -or $Resp.memories.Count -eq 0) { return @{ Text = ''; Count = 0; Truncated = $false } }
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
        if ($lines.Count -eq 0) { return @{ Text = ''; Count = 0; Truncated = $false } }
        $tpl = "【LRC 记忆索引 · 项目 $LrcProject · 最近 {0} 条】"
        return (New-LrcBudgetBlock -HeaderTemplate $tpl -BodyLines $lines -MaxChars $MaxChars `
            -TruncatedNote '（已按注入预算截断；完整内容用 recall 取回）')
    } catch {
        # 服务未启动 / 端口不符 / 端点不可用：静默降级，不污染上下文
        return @{ Text = ''; Count = 0; Truncated = $false }
    }
}

# 会话交接卡：统一走服务端 /v1/context/handoff（v0.11.10 跨宿主核心）。
# 服务端负责 event_id == "session:<session_id>" 精确过滤、model_declared 标签、类型标签、
# 去重与字符预算；本脚本只传 session_id / variant / max_chars / max_items 并输出 text。
# 服务端不可用/无数据时返回空，由调用方走原有提示降级。
function Get-LrcHandoffBlock {
    param(
        [string]$LrcBase,
        [string]$SessionId,
        [hashtable]$Headers,
        [int]$MaxChars,
        [string]$Variant,
        [int]$MaxItems = 12
    )
    if (-not $SessionId) { return @{ Text = ''; Count = 0; Truncated = $false } }
    try {
        $Body = @{
            session_id = $SessionId
            variant    = $Variant
            max_chars  = $MaxChars
            max_items  = $MaxItems
        } | ConvertTo-Json -Compress
        $Bytes = [System.Text.Encoding]::UTF8.GetBytes($Body)
        $JsonText = Invoke-LrcHttpJson -Uri "$LrcBase/v1/context/handoff" -Method Post -Headers $Headers `
            -Body $Bytes -ContentType 'application/json; charset=utf-8' -TimeoutMs 2000
        $Resp = $JsonText | ConvertFrom-Json
        $text = ''
        if ($null -ne $Resp.text) { $text = [string]$Resp.text }
        if (-not $text) { return @{ Text = ''; Count = 0; Truncated = $false } }
        $count = 0
        if ($null -ne $Resp.count) { $count = [int]$Resp.count }
        $truncated = $false
        if ($null -ne $Resp.truncated) { $truncated = [bool]$Resp.truncated }
        return @{ Text = $text; Count = $count; Truncated = $truncated }
    } catch {
        return @{ Text = ''; Count = 0; Truncated = $false }
    }
}

# ---- 1) 读入本轮 prompt ----
# 三条通道按优先级尝试，因为不同宿主传参方式不同：
#   ① -PromptText 参数；② LRC_PROMPT 环境变量；③ stdin（$input 优先，[Console]::In 兜底）
# 为什么 stdin 排最后：若宿主把 stdin 当管道打开却不关闭，读 stdin 会一直阻塞。
#   实测：`powershell -File` 下 [Console]::In.ReadToEnd() 读不到管道内容（ConsoleInLen=0），
#         而 $input 能读到（InputVarLen=21），故 stdin 通道内 $input 排在前面。
$Raw = $PromptText
if (-not $Raw -and $env:LRC_PROMPT) { $Raw = $env:LRC_PROMPT }
if (-not $Raw) {
    try { $Raw = ($input | Out-String).Trim() } catch { $Raw = '' }
}
if (-not $Raw -and [Console]::IsInputRedirected) {
    try { $Raw = [Console]::In.ReadToEnd() } catch { $Raw = '' }
}

$Prompt = $Raw
$SessionId = ''
$AgentType = ''
$IsCompactCommand = $false
if ($Raw -match '^\s*\{') {
    try {
        $Obj = $Raw | ConvertFrom-Json
        if ($Obj.cwd) { $LrcProject = Split-Path -Leaf ([string]$Obj.cwd) }
        $PromptIsEmpty = $false
        if ($null -eq $Obj.prompt) {
            $Prompt = ''
            $PromptIsEmpty = $true
        } elseif ($Obj.prompt -is [string]) {
            $Prompt = [string]$Obj.prompt
            if ($Prompt.Trim() -eq '') { $PromptIsEmpty = $true }
        } else {
            # 非字符串 prompt（如数组）不做文本匹配，按空 prompt 处理
            $Prompt = ''
            $PromptIsEmpty = $true
        }
        if ($Obj.session_id) { $SessionId = [string]$Obj.session_id }
        elseif ($Obj.sessionId) { $SessionId = [string]$Obj.sessionId }
        $AgentId = ''
        if ($Obj.agent_type) { $AgentType = ([string]$Obj.agent_type).Trim() }
        if ($Obj.agent_id) { $AgentId = ([string]$Obj.agent_id).Trim() }
        if (-not $AgentType) { $AgentType = $AgentId }
        # 只有 Trae 内置 Agent 支持 IDE 手动上下文压缩（实测 agent_type=solo_agent / builtin）；
        # 自定义 agent（custom*）即使发 /compact 或结构化 compact query 也不置 pending。
        $IsBuiltinAgent = -not (($AgentType -like 'custom*') -or ($AgentId -like 'custom*'))

        # 仅内置 Agent 才识别上下文压缩消息：
        # 1) 结构化 slash_command compact（客户端代码形态，保留兼容）：
        #    {"type":"slash_command","data":{"id":"compact","command":"compact","command_type":"action"}}
        # 2) 实测（2026-12-19）：点击「上下文使用率」面板的「压缩」按钮后，stdin 只有
        #    prompt="/compact "（尾随空格、无 query 字段），随后会话执行 CompactFake 原生压缩。
        if ($IsBuiltinAgent) {
            if ($Obj.type -eq 'slash_command' -and $Obj.data -and $Obj.data.command -eq 'compact') {
                $IsCompactCommand = $true
            }
            if ($Obj.query -is [System.Array]) {
                foreach ($q in $Obj.query) {
                    if ($q.type -eq 'slash_command' -and $q.data -and $q.data.command -eq 'compact') {
                        $IsCompactCommand = $true
                    }
                }
            }
            if (-not $IsCompactCommand -and $Prompt -is [string] -and $Prompt.Trim() -ceq '/compact') {
                $IsCompactCommand = $true
            }
            # 顶层 action/builtin 命令形态兜底（用已解析对象字段，不用整段 raw 正则）
            if (-not $IsCompactCommand -and $PromptIsEmpty) {
                if ($Obj.command -is [string] -and $Obj.command -eq 'compact' -and ($Obj.command_type -eq 'action' -or $Obj.command_type -eq 'builtin')) {
                    $IsCompactCommand = $true
                }
            }
        }
    } catch { }
} else {
    # 非 JSON 通道（-PromptText / 纯文本 stdin）：按内置 Agent 处理
    if ($Prompt.Trim() -ceq '/compact') { $IsCompactCommand = $true }
}
# 说明（2026-12-19 实测）：Trae IDE「上下文使用率」→「压缩」按钮发出的就是纯文本 prompt "/compact "，
# 内置 Agent 会话随后执行了 CompactFake 压缩；因此纯文本 /compact 在内置 Agent 会话按压缩消息处理
# （/compact 同时也是 TRAE CLI 命令；自定义 agent 不支持该手动压缩入口，各类压缩识别都统一过内置 Agent 门禁）。

# ---- 2) 长会话治理状态机（每会话独立；异常静默降级，不影响原有 recall/提醒链路）----
$PostCompact = $false
$GovernanceReminder = ''
$GovStatePath = ''
$GovState = $null
if ($GovernanceTurns -gt 0) {
    try {
        $SessionKey = if ($SessionId) { $SessionId } else { 'project:' + $LrcProject }
        $GovStatePath = Get-LrcGovernanceStatePath $SessionKey
        Clear-StaleLrcGovernanceState (Split-Path -Parent $GovStatePath)
        $GovState = Read-LrcGovernanceState $GovStatePath

        if ($IsCompactCommand) {
            # 上下文压缩消息：本钩子不往压缩载荷里注入内容，只记待恢复状态并重置轮次。
            $GovState.pending_after_compact = 1
            $GovState.turns = 0
            Save-LrcGovernanceState $GovStatePath $GovState
            exit 0
        }

        if ([int]$GovState.pending_after_compact -eq 1) {
            $PostCompact = $true
            $GovState.pending_after_compact = 0
        }
        $GovState.turns = [int]$GovState.turns + 1
        if (($GovState.turns % $GovernanceTurns) -eq 0) {
            $GovernanceReminder = "【LRC 会话治理】本会话自上次压缩已记录 $($GovState.turns) 轮用户消息：先确认当前阶段结论已写入 [LRC]/remember，再提示用户点击对话底部的上下文使用率（◐ N%）→ 在「上下文使用率」面板点击「压缩」按钮，触发 Trae 原生压缩（点击后 Trae 发出 /compact 指令并在内置 Agent 会话执行 CompactFake，约 30-40 秒；/compact 仅内置 Agent 会话生效，TRAE CLI 也有 /compact 命令）；压缩后细节先用 recall 取回。compress_context 不会压缩 Trae 对话框历史。"
        }
        # 状态统一在输出之后再落盘：若 HTTP 取索引超时导致钩子被宿主动中止，
        # pending_after_compact 仍保持为 1，下一轮可重试恢复而不是丢失一次性提示。
    } catch {
        $PostCompact = $false
        $GovernanceReminder = ''
        $GovStatePath = ''
        $GovState = $null
    }
}

# ---- 3) 关键词判定：是否属于"该先 recall"的提问；上下文压缩后首轮强制注入索引 ----
$Pattern = '之前|上次|以前|历史|偏好|约定|选型|决定|怎么改|改过|定过|之前定|上次说'
$NeedRecall = ($Prompt -match $Pattern) -or $PostCompact

# ---- 4) 生成注入块：交接卡 / 记忆索引（预算截断 + 去重）----
$Headers = @{}
if ($LrcToken) { $Headers['Authorization'] = "Bearer $LrcToken" }

$HandoffBlock = ''
$HandoffCount = 0
$HandoffTruncated = $false
$IndexBlock = ''
$IndexCount = 0
$FallbackBlock = ''
$FallbackCount = 0
$FallbackTruncated = $false

# 压缩后恢复：优先用本会话已沉淀结论生成结构化交接卡；无数据时回退原有全局索引 + 恢复提示。
if ($PostCompact -and $GovernanceTurns -gt 0) {
    $Handoff = Get-LrcHandoffBlock -LrcBase $LrcBase -SessionId $SessionId -Headers $Headers `
        -MaxChars $HandoffMaxChars -Variant '上下文压缩后恢复' -MaxItems 12
    if ($Handoff.Text) {
        $HandoffBlock = $Handoff.Text
        $HandoffCount = [int]$Handoff.Count
        $HandoffTruncated = [bool]$Handoff.Truncated
    }
}

if ($NeedRecall -and -not $HandoffBlock) {
    $Index = Get-LrcIndexBlock -LrcBase $LrcBase -LrcProject $LrcProject -Headers $Headers -MaxChars $InjectMaxChars
    if ($Index.Text) {
        $IndexBlock = $Index.Text
        $IndexCount = [int]$Index.Count
    }
}

# 自动压缩兜底：实测超窗/长任务中的自动压缩不产生 /compact UserPromptSubmit，钩子无法置 pending；
# 因此正常轮次（turn>=2）附带一张小预算交接卡（上限默认 450 字）；LRC_HANDOFF_FALLBACK=0 可关闭。
if ($GovernanceTurns -gt 0 -and $HandoffFallback -and -not $PostCompact -and -not $HandoffBlock `
        -and $GovState -and [int]$GovState.turns -ge 2) {
    $FallbackBudget = [Math]::Min($HandoffMaxChars, 450)
    $Fallback = Get-LrcHandoffBlock -LrcBase $LrcBase -SessionId $SessionId -Headers $Headers `
        -MaxChars $FallbackBudget -Variant '自动压缩兜底' -MaxItems 6
    if ($Fallback.Text) {
        $FallbackBlock = $Fallback.Text
        $FallbackCount = [int]$Fallback.Count
        $FallbackTruncated = [bool]$Fallback.Truncated
    }
}

# ---- 5) 输出 ----
if ($HandoffBlock) { Write-Output $HandoffBlock }
if ($IndexBlock) { Write-Output $IndexBlock }

if ($PostCompact) {
    if (-not $HandoffBlock) {
        Write-Output '【LRC 会话治理 · 上下文压缩后恢复】刚才的历史压缩可能丢掉了具体数字、否决理由与旧代码位置：涉及历史/决策先 recall 取全文，不要凭摘要猜；继续长任务前先把阶段结论写入 [LRC]/remember。'
    }
} elseif ($NeedRecall) {
    Write-Output '【LRC 强制】本轮提问涉及项目历史 / 偏好 / 既有决策：必须先调用 recall 取全文，禁止直接 Read/Grep 全库翻找。'
} elseif ($AlwaysRemind -eq '1') {
    Write-Output '【LRC】涉及历史与决策先 recall；完成代码修改后 remember。'
}

if ($GovernanceReminder) { Write-Output $GovernanceReminder }
if ($FallbackBlock) { Write-Output $FallbackBlock }

# 可观测注入统计：设置 LRC_HOOK_LOG 时追加一行（不记录 prompt 正文）。
if ($HandoffBlock) {
    Write-LrcHookLog ("prompt-inject session={0} kind=handoff items={1} chars={2} truncated={3}" -f $SessionId, $HandoffCount, $HandoffBlock.Length, $HandoffTruncated)
} elseif ($IndexBlock) {
    Write-LrcHookLog ("prompt-inject session={0} kind=index items={1} chars={2}" -f $SessionId, $IndexCount, $IndexBlock.Length)
} elseif ($FallbackBlock) {
    Write-LrcHookLog ("prompt-inject session={0} kind=fallback items={1} chars={2} truncated={3}" -f $SessionId, $FallbackCount, $FallbackBlock.Length, $FallbackTruncated)
}

# 状态落盘放在输出之后（见上方注释：避免钩子超时丢一次性恢复提示）。
if ($GovStatePath -and $GovState) {
    Save-LrcGovernanceState $GovStatePath $GovState
}
