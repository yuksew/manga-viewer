<#
.SYNOPSIS
  manga-viewer を起動してキーを送り、アプリ自身の描画結果を撮って 1 枚に並べ、Orca で開く。

.EXAMPLE
  # 見開きにして撮る → 1 組送って撮る
  .\capture.ps1 -Book <zipかフォルダ> -Keys f,shot,'{RIGHT}',shot -Name spread
#>
param(
    # 開く冊（zip かフォルダ）。省略すると 5 頁のサンプル冊を作って使う
    [string]$Book,
    # SendKeys の文字列を順に送る。`shot` は撮影（F12）、`mouse:<x>,<y>` は窓の中身の割合位置（0〜1）へカーソルを動かす、
    # `click:<x>,<y>` はその位置でクリックする、`dblclick:<x>,<y>` はその位置でダブルクリックする、`down:<x>,<y>` / `up:<x>,<y>` はその位置で左ボタンを押す / 離す
    [string[]]$Keys = @('shot'),
    # target/screenshots/<Name>.png に保存する
    [string]$Name = 'capture',
    # 起動後、最初のキーを送るまでの待ち（ms）
    [int]$WaitMs = 3000,
    # キーとキーの間の待ち（ms）
    [int]$StepMs = 800,
    # Orca で開かない
    [switch]$NoOpen,
    # 冊ではなく一覧画面を撮る。-Root（冊を置いたフォルダ）を省くと、長い題名・フォルダ分けを含む合成の棚を作る。
    # 索引は一時 DB に作る（既定の DB には触らない）
    [switch]$Library,
    [string]$Root
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path "$PSScriptRoot\..\..\..").Path
$work = Join-Path $env:TEMP "mv-capture-$PID"
$shots = Join-Path $work 'shots'
New-Item -ItemType Directory -Force $shots | Out-Null
Add-Type -AssemblyName System.Drawing, System.Windows.Forms
# 同じ PowerShell で読み込んだ型は作り直せないので、中身を変えたら型名の番号を上げる
Add-Type @'
using System; using System.Runtime.InteropServices;
public class MvCapWin3 {
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, uint x, uint y, uint d, IntPtr e);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern void keybd_event(byte k, byte s, uint f, IntPtr e);
  public struct RECT { public int L, T, R, B; }
  public struct POINT { public int X, Y; }
}
'@

# 表紙 + 色違いの頁（頁番号入り）のフォルダ冊を作る
function New-SampleBook([string]$Book, [string[]]$colors = @('#3c3c3c', '#dc5050', '#508cdc', '#5abe78', '#c8a03c')) {
    New-Item -ItemType Directory -Force $Book | Out-Null
    $font = New-Object System.Drawing.Font('Arial', 120)
    $fmt = New-Object System.Drawing.StringFormat
    $fmt.Alignment = 'Center'; $fmt.LineAlignment = 'Center'
    for ($i = 0; $i -lt $colors.Count; $i++) {
        $bmp = New-Object System.Drawing.Bitmap 700, 1000
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        $g.Clear([System.Drawing.ColorTranslator]::FromHtml($colors[$i]))
        $g.DrawRectangle((New-Object System.Drawing.Pen([System.Drawing.Color]::White, 6)), 3, 3, 693, 993)
        $label = if ($i -eq 0) { 'COVER' } else { "$($i + 1)" }
        $g.DrawString($label, $font, [System.Drawing.Brushes]::White, (New-Object System.Drawing.RectangleF(0, 0, 700, 1000)), $fmt)
        $bmp.Save((Join-Path $Book ('{0:000}.png' -f ($i + 1))), [System.Drawing.Imaging.ImageFormat]::Png)
        $g.Dispose(); $bmp.Dispose()
    }
}
if ($Library) {
    if (-not $Root) {
        $Root = Join-Path $work 'shelf'
        $long = 'とても長い題名のファイルで三行以上に折り返すはずのもの 第01巻 [完全版] (2026-11-15) extra-long-suffix'
        $names = @('直下の本', "直下 $long", 'シリーズA\第1巻', "シリーズA\$long", 'シリーズA\第3巻', 'シリーズA\第4巻', 'シリーズA\第5巻',
            'シリーズB\上', 'シリーズB\下', '単発X\単発X', '単発Y\単発Y')
        $palette = @('#dc5050', '#508cdc', '#5abe78', '#c8a03c', '#8c50dc', '#3c9c9c')
        $n = 0
        foreach ($rel in $names) { New-SampleBook (Join-Path $Root $rel) @($palette[$n++ % $palette.Count], '#3c3c3c') }
    }
} elseif (-not $Book) {
    $Book = Join-Path $work 'sample'
    New-SampleBook $Book
}

Push-Location $repo
try { cargo build -q } finally { Pop-Location }
if ($LASTEXITCODE -ne 0) { throw 'cargo build に失敗' }

$env:MV_SCREENSHOT = $shots
# 前回の窓の大きさ・見開きを持ち越さない（毎回同じ条件で撮る、#13）
$env:MV_PERSIST = '0'
$exe = Join-Path $repo 'target\debug\manga-viewer.exe'
$err = Join-Path $work 'stderr.txt'
$launch = @('view', '--path', "`"$Book`"")
if ($Library) {
    $db = Join-Path $work 'index.db'
    & $exe index "$Root" --db "$db" --thumbs | Out-Null
    if ($LASTEXITCODE -ne 0) { throw '索引に失敗' }
    $launch = @('--db', "`"$db`"", '--root', "`"$Root`"")
}
$p = Start-Process -FilePath $exe -ArgumentList $launch -PassThru -RedirectStandardError $err
try {
    Start-Sleep -Milliseconds $WaitMs
    $p.Refresh()
    $hwnd = $p.MainWindowHandle
    # キーは前面の窓へ行くので、ビューアが前面でなければ送らない（他のアプリへ打ち込まないため）。
    # Windows は他プロセスの前面化を拒むことがあるので、Alt を一度押して許可を得てから出し直す
    function Ensure-Foreground {
        for ($n = 0; $n -lt 5; $n++) {
            if ([MvCapWin3]::GetForegroundWindow() -eq $hwnd) { return }
            [MvCapWin3]::keybd_event(0x12, 0, 0, [IntPtr]::Zero)
            [MvCapWin3]::keybd_event(0x12, 0, 2, [IntPtr]::Zero)
            [MvCapWin3]::SetForegroundWindow($hwnd) | Out-Null
            Start-Sleep -Milliseconds 300
        }
        throw 'ビューアの窓を前面にできないので止めた（キーは送っていない）'
    }
    Ensure-Foreground
    Start-Sleep -Milliseconds 300
    # 物理ピクセルで座標を扱う（150% 表示などでカーソル位置がずれないように）
    [MvCapWin3]::SetProcessDPIAware() | Out-Null
    foreach ($k in $Keys) {
        Ensure-Foreground
        if ($k -match '^(mouse|click|dblclick|down|up):([\d.]+),([\d.]+)$') {
            $r = New-Object MvCapWin3+RECT
            [MvCapWin3]::GetClientRect($hwnd, [ref]$r) | Out-Null
            $pt = New-Object MvCapWin3+POINT
            $pt.X = [int]($r.R * [double]$Matches[2]); $pt.Y = [int]($r.B * [double]$Matches[3])
            [MvCapWin3]::ClientToScreen($hwnd, [ref]$pt) | Out-Null
            # 窓の外から一気に移すと egui がホバーを拾わないことがあるので、すぐ手前を経由する
            [MvCapWin3]::SetCursorPos($pt.X - 4, $pt.Y - 4) | Out-Null
            Start-Sleep -Milliseconds 150
            [MvCapWin3]::SetCursorPos($pt.X, $pt.Y) | Out-Null
            if ($Matches[1] -eq 'down') { [MvCapWin3]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero) }
            if ($Matches[1] -eq 'up') { [MvCapWin3]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero) }
            if ($Matches[1] -eq 'click') {
                # egui は押してから 0.8 秒以内に離さないとクリックにしないので、down/up を分けずにここで続けて送る
                Start-Sleep -Milliseconds 100
                [MvCapWin3]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)
                Start-Sleep -Milliseconds 60
                [MvCapWin3]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)
            }
            if ($Matches[1] -eq 'dblclick') {
                Start-Sleep -Milliseconds 100
                foreach ($n in 1..2) {
                    [MvCapWin3]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)
                    [MvCapWin3]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)
                    Start-Sleep -Milliseconds 60
                }
            }
        } else {
            $send = if ($k -eq 'shot') { '{F12}' } else { $k }
            [System.Windows.Forms.SendKeys]::SendWait($send)
        }
        Start-Sleep -Milliseconds $StepMs
    }
    Start-Sleep -Milliseconds 1000
} finally {
    if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force }
}

$files = @(Get-ChildItem $shots -Filter 'shot-*.png' | Sort-Object Name)
if ($files.Count -eq 0) { throw "撮れていない（$err を確認）" }

# 撮った順に左から並べて 1 枚にする（長辺 1600 まで縮める）
$imgs = $files | ForEach-Object { [System.Drawing.Image]::FromFile($_.FullName) }
$gap = 40
$w = ($imgs | Measure-Object Width -Sum).Sum + $gap * ($imgs.Count - 1)
$h = ($imgs | Measure-Object Height -Maximum).Maximum
$scale = [Math]::Min(1.0, 1600.0 / [Math]::Max($w, $h))
$out = New-Object System.Drawing.Bitmap ([int]($w * $scale)), ([int]($h * $scale))
$g = [System.Drawing.Graphics]::FromImage($out)
$g.Clear([System.Drawing.Color]::Black)
$g.InterpolationMode = 'HighQualityBicubic'
$x = 0
foreach ($im in $imgs) {
    $g.DrawImage($im, [int]($x * $scale), 0, [int]($im.Width * $scale), [int]($im.Height * $scale))
    $x += $im.Width + $gap
}
$dest = Join-Path $repo "target\screenshots\$Name.png"
New-Item -ItemType Directory -Force (Split-Path $dest) | Out-Null
$out.Save($dest, [System.Drawing.Imaging.ImageFormat]::Png)
$g.Dispose(); $out.Dispose(); $imgs | ForEach-Object { $_.Dispose() }
Remove-Item -Recurse -Force $work

"saved`ttarget\screenshots\$Name.png`t($($files.Count) shots)"
if (-not $NoOpen) {
    Push-Location $repo
    try { orca file open "target/screenshots/$Name.png" --json | Out-Null } finally { Pop-Location }
    "opened in Orca"
}
