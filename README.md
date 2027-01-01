# BiliSkiff

B 站视频下载器，提供桌面应用、命令行和本地 MCP 服务。

[下载 Windows x64 版](https://github.com/y38501148-max/BiliSkiff/releases/latest/download/BiliSkiff-Windows-x64.zip) · [下载 macOS 通用版](https://github.com/y38501148-max/BiliSkiff/releases/latest/download/BiliSkiff-macOS-universal.zip)

## 安装与更新

- **Windows 10 / 11 x64**　解压整个压缩包，双击 `BiliSkiff.exe`。使用命令行时运行同一目录中的 `biliskiff-cli.exe`。如果系统缺少 WebView2，请安装 [Microsoft WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/)。
- **macOS 12 及以上**　支持 Apple 芯片和 Intel。解压后将 `BiliSkiff.app` 拖到“应用程序”。如系统提示无法验证开发者，请先核对文件来源和校验值，再按 [Apple 的说明](https://support.apple.com/zh-cn/guide/mac-help/mh40616/mac)打开应用。

两个安装包都包含 FFmpeg 和 FFprobe。更新时退出应用和 MCP 服务，从 [Releases](https://github.com/y38501148-max/BiliSkiff/releases) 下载新版，替换原应用或整个程序目录。每个版本提供 `SHA256SUMS.txt` 校验文件。

## 桌面应用

1. 在“新建下载”粘贴播放页链接、短链接或 `BV`、`av`、`ep`、`ss` 编号。多条链接每行一条，按 Shift + 回车换行。输入视频名或 UP 主名，按回车搜索。
2. 番剧、分 P 视频和 UP 主合集会显示选集栏。视频同时属于合集并带有多个分 P 时，优先显示分 P。可以选起止集、全选，或点“自选”搜索分集并勾选。`ep` 链接默认选中当前集，`ss` 链接默认选中本季可下载的正片。
3. 选择画质、编码、附加文件和保存位置，点“开始下载”。默认保存在系统下载目录的 `BiliSkiff` 文件夹中。

**我的收藏**　登录后打开侧栏的“我的收藏”。可以跨页勾选视频，或点“整夹下载”。整夹下载按收藏顺序去重，跳过失效和非视频条目。多分 P 投稿默认保存首 P，单独打开视频可以选其他分 P。

**登录**　需要账号权限时，选择扫码、网页登录或手动输入 `SESSDATA`。网页登录在独立窗口打开 B 站，登录成功后自动使用本次会话。勾选“记住登录”后，下次启动自动恢复。Windows 使用系统账户加密，macOS 使用 AES-256-GCM 加密，密钥与会话分开保存。点击“退出登录”删除本地保存的会话。

**下载队列**　可暂停、继续或取消任务。重新打开应用后，用相同的链接、画质、编码和保存目录再次下载，可以复用已校验的分片。已完成的同名文件通过校验后会跳过。

**网络**　默认使用 4 个线程并发下载分片。在“偏好设置”调整线程数和总限速，填 `0` 取消限速。打开“仅 IPv6”后，解析、搜索、扫码和下载使用 IPv6 直连，连接失败时不回退到 IPv4。此模式下可扫码或手动登录。

## 命令行

macOS 可在终端中定义快捷命令。

```sh
alias biliskiff='/Applications/BiliSkiff.app/Contents/MacOS/biliskiff'
```

Windows 在解压目录打开 PowerShell，将示例中的 `biliskiff` 换成 `.\biliskiff-cli.exe`，或在当前窗口设置别名。

```powershell
Set-Alias biliskiff (Resolve-Path .\biliskiff-cli.exe).Path
```

### 搜索与选集

```sh
biliskiff search "Blender"
biliskiff search "哔哩哔哩漫画" --author
biliskiff info BV1UT4y1Q7GV
biliskiff download BV1UT4y1Q7GV --pages 2 --quality lowest
biliskiff info ep262001
biliskiff download ep262001 --count 3 --use-saved
biliskiff download ep262001 --pages 1,3-5 --use-saved
```

`--count` 从链接所在集开始连续下载。`--pages` 按列表序号选集，`all` 表示全部分集。两者选用一个。多个链接用空格隔开。

### 登录与收藏

```sh
biliskiff login
biliskiff favorites --use-saved
biliskiff favorites --folder 123456 --page 2 --use-saved
biliskiff download ml123456 --use-saved
biliskiff logout
```

把 `123456` 换成收藏夹编号。`login` 打开登录窗口并保存登录，也可用 `login --ask-sessdata` 在终端隐藏输入。`--use-saved` 读取已保存的登录。单次授权可用 `--login`、`--ask-sessdata` 或 `--sessdata-stdin`。请勿把登录凭据写进命令行、脚本或聊天消息。

### 下载选项

| 参数 | 用法 |
| --- | --- |
| `-o`、`--output` | 指定保存目录 |
| `-q`、`--quality` | `best`、`lowest`、`360`、`480`、`720`、`720p60`、`1080`、`1080+`、`1080p60`、`2160` |
| `--codec` | `auto`、`avc` 或 `hevc` |
| `--mode` | `video` 保存 MP4，`audio` 保存 M4A，`silent` 保存无声 MP4 |
| `--audio` | `auto`、`best` 或 `lowest` |
| `-j`、`--threads` | 1 至 8 个分片线程 |
| `--limit-kib` | 所有线程合计限速，单位 KiB/s |
| `--ipv6-only` | 仅 IPv6 直连 |
| `--cover`、`--danmaku`、`--nfo` | 保存封面、弹幕 XML、媒体库 NFO |
| `--subtitle srt --language zh-Hans` | 下载指定语言的字幕，可选 `srt`、`ass`、`txt`、`json` |
| `--pattern` | 文件名模板，可用 `{title}`、`{part}`、`{author}`、`{page}`、`{id}`、`{quality}` |
| `--json` | 将结果输出为 JSON |

运行 `biliskiff doctor` 检查媒体工具，运行 `biliskiff download --help` 查看参数。

## MCP 安装与使用

MCP 服务通过标准输入输出与 Agent 通信。请用绝对路径指定可执行文件。`--output` 设置下载目录，省略时使用默认下载目录。

### Codex

macOS

```sh
codex mcp add biliskiff -- /Applications/BiliSkiff.app/Contents/MacOS/biliskiff mcp
```

Windows PowerShell，在解压目录运行

```powershell
codex mcp add biliskiff -- (Resolve-Path .\biliskiff-cli.exe).Path mcp
```

### 其他支持 stdio 的客户端

将以下内容合并到客户端的 MCP 配置并重启客户端。Windows 将 `command` 改为实际安装路径，例如 `C:\\Tools\\BiliSkiff\\biliskiff-cli.exe`。

```json
{
  "mcpServers": {
    "biliskiff": {
      "command": "/Applications/BiliSkiff.app/Contents/MacOS/biliskiff",
      "args": ["mcp"]
    }
  }
}
```

### 在 Agent 中下载

可以直接对 Agent 说“查找 Blender 视频，列出前五条，等我选好后下载为 MP4”，或“列出我的收藏夹，把指定收藏夹里的视频保存为音频”。

- `search` 按视频名搜索。传入 `author: true` 查询 UP 主及其近期投稿。`inspect_video` 返回分集、画质和权限要求。
- `list_favorites` 列出收藏夹。传入 `folder` 和 `page` 查看视频。
- `start_download` 加入队列并返回 `job_id`。参数示例为 `{"url":"BV1UT4y1Q7GV","pages":"1-2","quality":"lowest","threads":4}`。传入 `{"url":"ml123456"}` 下载整个收藏夹。
- `list_downloads` 查看队列，`get_download` 查询进度和文件名。`control_download` 支持 `pause`、`resume`、`cancel`、`retry`、`remove`。下载期间保持服务运行。

**需要登录的视频**　Agent 调用 `request_login` 后，你在本地窗口扫码、网页登录或输入 `SESSDATA`。Agent 通过 `login_status` 确认 `signed_in` 后即可下载。任务已经进入 `needs_login` 时，调用 `control_download` 并传入对应的 `job_id` 和 `"action":"retry"`。`logout` 清除此 MCP 进程的授权。

**复用登录**　先在桌面应用勾选“记住登录”，或运行 `biliskiff login`。将 MCP 的启动参数改为 `["mcp", "--use-saved"]`。启动后，等 `login_status` 返回 `pending: false` 和 `signed_in: true` 再下载。仅对可信客户端开启，该客户端可使用账号权限访问收藏。登录值不会作为 MCP 工具参数或结果返回。

启动参数还支持 `--ipv6-only`、`--auth disabled` 和 `--auth terminal`。终端登录要求独立的交互终端。`--auth disabled` 关闭交互登录，若需全程访客模式，请同时省略 `--use-saved`。

## 使用协议

1. 请仅下载本人创作、获得权利人授权或依法允许保存的内容，并遵守哔哩哔哩的服务规则。
2. 不得使用本工具绕过付费、地区、版权或其他访问限制，不得将下载内容用于未经授权的转载、传播或销售。
3. 请合理设置并发数和下载频率，保护账号及登录凭据。使用共享设备时，请在使用后退出登录。

## 免责声明

BiliSkiff 是独立的第三方工具，与哔哩哔哩及其关联公司无隶属或合作关系。视频、音频、字幕、封面和弹幕等内容的权利归各自权利人所有。使用者须自行确认下载和使用权限，并对自己的操作及其后果负责。平台接口、内容授权和网络条件可能影响可用画质或下载结果。
