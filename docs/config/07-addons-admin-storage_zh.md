# 插件、控制台与管理

> 译者注：代码和配置示例原样保留。原文将 AMI 描述为 Asterisk Manager Interface/TCP 事件流；此前核对本项目当前 AMI 实现为 HTTP 管理接口。此处保留原文并单独指出差异，避免把翻译当作实现保证。

## 管理控制台

内置 Web 管理界面。

控制台允许管理员监控系统健康状况和管理核心平台设置，无需手工编辑 TOML 文件。主要管理功能包括：

- **平台**：日志、外部 IP 和 RTP 端口范围。
- **代理设置**：Realm、用户认证后端、Locator Webhook 和 HTTP Router，并提供内置测试工具。
- **存储**：媒体录音路径和 S3 存储桶集成。
- **安全**：ACL 规则管理。

```toml
[console]
base_path = "/console"
# API prefix for REST endpoints (default: "/api")
api_prefix = "/api"
# Static files HTTP path prefix (default: "/static")
static_path = "/static"
session_secret = "change-me-random-string-must-be-long"

# Allow first user to create account?
allow_registration = false

# Cookie security
secure_cookie = false # Set true behind HTTPS proxy

# Default locale and available locales (i18n)
# locale_default = "en"
# [console.locales]
# en = { name = "English", native_name = "English" }
# zh = { name = "Chinese", native_name = "中文" }

# API tokens for programmatic access to console REST APIs
# [[console.api_tokens]]
# token = "api-token-here"
# scopes = ["read", "write"]
# description = "Monitoring script token"

# Optional: override CDN URLs for frontend JS libraries.
# Configuring these to local paths or a nearby CDN mirror can significantly
# speed up page load / first-render time in restricted-network environments.
#
# Default values (loaded from public CDNs when not set):
#   alpine_js   = "https://cdnjs.cloudflare.com/ajax/libs/alpinejs/3.15.0/cdn.min.js"
#   tailwind_js = "https://cdnjs.cloudflare.com/ajax/libs/tailwindcss-browser/4.1.13/index.global.min.js"
#   chart_js    = "https://cdnjs.cloudflare.com/ajax/libs/Chart.js/4.5.0/chart.umd.min.js"
#   jssip_js    = "//jssip.net/download/releases/jssip-3.10.0.js"
#
# alpine_js   = "/static/js/alpine.min.js"
# tailwind_js = "/static/js/tailwind.min.js"
# chart_js    = "/static/js/chart.umd.min.js"
# jssip_js    = "/static/js/jssip.min.js"
```

## AMI（Asterisk Manager Interface）

用于兼容旧系统集成的 TCP 事件流。

```toml
[ami]
# IP whitelist
allows = ["127.0.0.1", "10.0.1.10"]
```

## 通用存储（`[storage]`）

由多个插件（转写、批发业务导出等）用于存储 Blob 数据。它与通话录音存储不同。

```toml
# Local Storage
[storage]
type = "local"
path = "storage/blobs"

# S3 Storage
# [storage]
# type = "s3"
# vendor = "aws"
# bucket = "app-assets"
# region = "us-west-2"
# access_key = "..."
# secret_key = "..."
```

## Archive 插件

自动归档旧数据。

```toml
[archive]
enabled = true
archive_time = "03:00" # HH:MM
retention_days = 90
```

## Phonebook 插件
将分机目录以远程电话簿的形式提供给桌面话机，用户可以在话机上按姓名搜索同事，内部来电也会显示姓名。
条目为所有分机（显示名称，未设置时使用号码）以及可选的静态联系人，按名称排序。

| URL | 话机 |
|-----|------|
| `/phonebook/yealink.xml`（别名 `fanvil.xml`） | Yealink、Fanvil |
| `/phonebook/snom.xml` | Snom |
| `/phonebook/grandstream/phonebook.xml` | Grandstream（服务器路径 `…/phonebook/grandstream`） |
| `/phonebook/phonebook.csv` | CSV 导入 |

```toml
[proxy]
addons = ["phonebook"]

[addons.phonebook]
# path = "/phonebook"          # 基础路径
# sip_auth = true              # 使用分机 SIP 用户名/密码进行 HTTP Basic 认证
# allowed_ips = ["192.168.10.0/24"]  # 仅允许这些客户端访问
# tokens = ["at-least-16-chars-random"]  # ?token=… 或 /phonebook/t/<token>/…；需要 allowed_ips
# require_tls = false          # 拒绝明文 HTTP
# include_disabled = false     # 同时列出已禁用登录的分机
# title = "Phonebook"          # Snom 显示的标题

# [[addons.phonebook.contacts]]
# name = "Reception"
# number = "03023125000"
```

每个请求都必须认证，电话簿不会公开：

- **SIP 凭据（默认）：** 在话机的远程电话簿设置中填写 URL 以及该话机自己的 SIP 用户名和密码（HTTP Basic）。用户必须存在于已配置的用户后端且处于启用状态。
- **Token：** 适用于无法为每台话机单独配置凭据的自动配置模板。Token 仅在客户端位于 `allowed_ips` 内且长度不少于 16 个字符时有效，否则被忽略。URL 中的 Token 可能出现在日志中，话机支持时请优先使用 SIP 凭据。
- `allowed_ips` 对所有请求生效，包括使用 SIP 凭据的请求。
- 认证失败与 SIP 认证失败一样计入 `[security.bans]` 阈值，被封禁的地址返回 `403`。
- Basic 认证通过 HTTP 明文传输密码；话机跨不可信网络获取电话簿时请使用 HTTPS（并设置 `require_tls = true`）。
  位于反向代理之后时请设置 `trust_forward_headers = true`，以便从代理头中获取客户端地址和协议。
## Provisioning 插件

桌面话机零接触配置：SIP 账号、BLF 按键、远程电话簿和功能键同步。在控制台
（**话机配置**）中按 MAC 地址分配话机，话机从 `<path>/<vendor>/<file>` 获取配置；
将 DHCP 选项 66（或话机的自动配置地址）指向
`http://<pbx>:<http-port>/provision/<vendor>/`。

同时支持 LAN 和 Wi-Fi 的话机即使通过 Wi-Fi 也使用 LAN MAC 获取配置，因此请分配 LAN MAC；
仅支持 Wi-Fi 的话机使用 Wi-Fi MAC。MAC 地址印在标签上。

| 厂商 | 状态 | 线路 | 文件 |
|------|------|------|------|
| Yealink（桌面话机、AX83H Wi-Fi 手柄） | 已测试 | 16 | `<mac>.boot`、`<mac>.cfg`、`y0000000000xx.cfg` |
| Snom | 未测试 | 12 | `<mac>.xml`、`snom<model>.htm` |
| Grandstream | 未测试 | 2 | `cfg<mac>.xml`、`cfg<mac>` |
| Fanvil | 未测试 | 1 | `<mac>.cfg`、`f0<model>.cfg` |

Yealink 话机通过 PnP、DHCP（自定义选项，其次选项 66，再次选项 43）或话机中的静态设置
（网页：*Auto Provision → Server URL*）获取地址。较新的固件（如 AX83H）首先请求 `<mac>.boot`，
插件为已分配的设备返回包含 `<mac>.cfg` 的引导文件。
每个 Yealink 账号都设置 *Caller ID Source = PAI-FROM*（`account.X.cid_source = 2`），
这样转接后话机显示 PBX 在 `P-Asserted-Identity` 中告知的新通话方，而不是转接人。

未测试的厂商依据厂商文档实现，请对照话机型号的管理手册核对配置项，或提供自定义模板。

```toml
[proxy]
addons = ["provisioning"]

[addons.provisioning]
# 必填：仅允许这些网段获取配置（仅限局域网）。列表为空时拒绝所有请求。
allowed_ips = ["192.168.10.0/24"]
# path = "/provision"
# require_tls = false
# 设备无需密码获取首次配置的时间窗口（分钟）
# setup_window_mins = 30
# 写入话机的 SIP 服务器/端口（默认：话机访问配置地址所用的主机名，以及 [proxy] udp_port）
# sip_server = "pbx.example.lan"
# sip_port = 5060
# transport = "udp"            # udp | tcp | tls
# 远程电话簿（见 phonebook 插件），话机使用第一条线路的 SIP 凭据认证；{vendor} 会被替换
# phonebook_url = "http://pbx.example.lan:8080/phonebook/{vendor}.xml"
# phonebook_name = "Phonebook"
# DND / 呼叫转移按键同步。默认跟随 [proxy.feature_codes] key_sync；false 表示按键仅在话机本地生效
# feature_key_sync = true
# Yealink：BLF 按键闪烁时按下，拨打代答前缀 + 分机号。默认取 [proxy] pickup_prefix；"" 关闭
# pickup_code = "**"
# Yealink：通话中按下 BLF 按键："blind" 立即转接，"attended" 先咨询，"new_call" 仅拨号。未设置时使用话机默认值
# blf_transfer = "blind"
# time_zone = "+1"
# time_zone_name = "Germany(Berlin)"
# ntp_server = "pool.ntp.org"
# language = "German"
# 设备未单独设置按键时：第一条线路所在部门的同事，最多 blf_max 个
# blf_auto_department = true
# blf_max = 10
# 模板覆盖：<template_dir>/<vendor>.j2（minijinja）替换内置格式，
# 可使用 lines、blf、phonebook、sip_host 等值
# template_dir = "config/provisioning"
# 话机每 N 分钟重新获取配置，控制台的修改无需重启即可生效（未变化的文件会被话机跳过）。0 = 仅开机时获取
# resync_interval_mins = 1440
# Yealink static.auto_provision.custom.protect：true 时话机本地修改优先，false 时以 PBX 为准。不设置则使用话机默认值
# protect_local_settings = false
```

`<mac>.boot` 文件设置 `overwrite_mode = 1`：在控制台中删除的按键或设置（如 BLF 按键）在话机上恢复为出厂默认值。

### 按键、自定义设置与远程重新加载

**按设备设置按键。** 默认情况下，设备获得第一条线路所在部门同事的 BLF 按键。在设备对话框中取消勾选“自动 BLF 按键”即可按顺序自行设置按键：`BLF`（分机）、`快速拨号`（号码）、`免打扰` 或 `未使用`。标签为空时使用分机名称或号码。Yealink 上按键排在线路键之后；Snom 写入功能键。Grandstream 和 Fanvil 不写入按键。

**自定义设置**在不替换内置模板的前提下追加厂商特定设置：页面底部为某厂商所有设备设置一个块，设备对话框中为单台设备设置一个块，按此顺序应用。它们使用话机自身的格式，是 minijinja 模板，可使用与模板覆盖相同的值（`mac`、`lines`、`keys`、`sip_host` 等）；输出的每个值都按格式转义，名称无法借此添加设置。

* Yealink：一行 `key = value` 会替换生成配置中相同键的行，例如 `lang.gui = English` 或 `static.security.user_password = user:<密码>`。
* Snom：插入到 `</settings>` 之前；设置需包在 `<phone-settings>` 或 `<functionKeys>` 中。
* Grandstream：P 值插入到 `</config>` 之前。
* Fanvil：插入到 `<<END OF FILE>>` 之前。

保存时拒绝语法错误。话机获取配置时出错的模板会被省略并记录日志，话机仍会得到其余配置。**预览**显示设备将获得的配置，密码已隐藏。

**重新加载 / 重启**向设备第一条线路的注册地址发送带 `Event: check-sync`（`reboot=false` 或 `reboot=true`）的 SIP `NOTIFY`。话机在 `reboot=false` 时是否重启取决于其自身设置（Yealink：`sip.notify_reboot_enable`，可通过自定义设置配置）。控制台会显示话机是接受、拒绝、未响应还是未注册。

### 安全

配置中包含 SIP 密码：

* 仅服务 `allowed_ips` 内的客户端；仅已分配的 MAC 获得配置（其他返回 404）。
* 添加设备或点击 **允许配置** 会打开配置窗口（`setup_window_mins`）。窗口内话机可无凭据获取一次配置，
  该配置会向话机写入随机的设备配置密码（Yealink 为 `static.auto_provision.server.*`）。
  之后每次获取都必须使用该密码认证（HTTP Basic，用户名为 MAC），首次认证成功后窗口关闭。
* 错过窗口或话机已重置：再次点击 **允许配置**，会清除设备密码，话机可重新配置。
* 错误密码计入 `[security.bans]`，被封禁的来源会被拒绝。获取记录（时间、IP、User-Agent）显示在控制台中。
* 话机通过 HTTPS 获取时可设置 `require_tls = true`。

## Wholesale 插件

在代理配置中启用该插件。

```toml
[proxy]
addons = ["wholesale"]
```

## 集群配置

用于高可用的多节点集群。每个节点都列出**所有**节点（包括自身；自身解析会将本地监听地址与此列表匹配）。

```toml
[cluster]
session_registry_backend = "db"   # "db" (default; shared PostgreSQL/MySQL),
                                   # "memory", or "noop"/"disabled"
session_registry_ttl_secs = 3600      # crashed-node reclaim window
session_registry_heartbeat_secs = 30  # per-node batch refresh interval

[[cluster.peers]]
addr = "10.0.0.1"
sip_port = 5060
ami_port = 8080

[[cluster.peers]]
addr = "10.0.0.2"
sip_port = 5060
ami_port = 8080
```

会话注册表用于回答“通话 X 属于哪个节点”。每个会话创建时注册所属节点（挂断时通过 RAII 注销）；Console 和 CC 的 REST 通话命令查询注册表，将控制请求转发给承载会话的节点，回退方式是向所有对等节点广播。`GET {ami_path}/cluster/session_owner/{call_id}` 用于解析通话所属节点（commerce 构建）。

## 商业许可证

将商业插件映射到命名许可证密钥。

```toml
[licenses]
[licenses.addons]
wholesale         = "enterprise"
voicemail         = "basic"
ivr_editor        = "enterprise"

[licenses.keys]
enterprise = "LICENSE-KEY-XXXX-XXXX-XXXX"
basic      = "LICENSE-KEY-YYYY-YYYY-YYYY"
```

## RWI（实时 WebSocket 接口）

RWI 子系统提供基于 WebSocket 的 JSON 通话控制。只要存在 `[rwi]` 节就会启用 RWI。完整协议参考见 [RWI 协议](../rwi_zh.md)。

```toml
[rwi]
max_connections = 2000
max_calls_per_connection = 200
orphan_hold_secs = 30
originate_rate_limit = 10

# API tokens for RWI access
[[rwi.tokens]]
token = "my-static-token"
scopes = ["call", "session", "media", "record", "conference", "queue"]
```

## RWI Webhook（`[rwi_webhook]`）

用于 RWI 实时事件（通话开始、通话结束、媒体录制等）的顶层 Webhook。结构与 `[proxy.locator_webhook]` 相同。

```toml
[rwi_webhook]
url = "https://events.example.com/rwi"
events = ["call.started", "call.ended", "media.recorded"]
headers = { "Authorization" = "Bearer token123" }
timeout_ms = 5000
```
