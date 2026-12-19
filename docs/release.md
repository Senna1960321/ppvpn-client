# 构建与发布

## 分支与版本

- 只有 `main` 一个长期分支，与 PPVPN Desktop 一致；功能与修复分支都向 `main` 提 PR，`ci.yml` 通过后合入。
- Rust `ppvpn-core` 不单独发布二进制：Desktop 和 CLI 从本仓库的源码编译它（#214），桌面端的发行流程在
  `release.yml`。
- 原来的 Go 内核已从 main 移除。它的最后一版是 v0.5.21：tag `v0.5.21` 和同名 GitHub Release 的文件保留，
  Desktop 已改用 Rust 引擎，不再 vendor 它；需要 Go 基线的验收（例如 G4、G6）用这些 Release 文件，
  不再从源码构建。
- 版本号接着 Go 版往上走：Rust 的第一个对外版本是 **0.6.0**（Go 的最后一版是 0.5.21）。引擎、账号、CLI、
  桌面客户端和特权服务用同一个版本，写在根 `Cargo.toml` 的 `[workspace.package] version`，各 crate 用
  `version.workspace = true` 继承，`Cargo.lock` 随之更新。手动触发 dev 或 stable 时，版本可带前缀 `v`。
  Windows 文件版本的每一段占 16 位，`X.Y.Z` 三段须各为 0 到 65535 的十进制整数，不能带前导零。
- 一个版本一个 tag `vX.Y.Z`、一个 GitHub Release：里面是 macOS 与 Windows 桌面安装包、Linux（`x86_64` / `aarch64` 静态二进制）与 macOS CLI 的 `tar.gz` 归档，以及启用时的官网 Android APK（Linux 桌面图形安装包与 APT/DNF 软件源已下线，#677）。发行时安装包的版本
  来自手动触发时填的版本（必须在 tag `v<版本>` 上运行）；CLI 的构建核对它等于 `Cargo.toml` 的版本，不等则
  发行失败。
- Go 内核的 Release 用的是同样的 tag 形式（v0.5.14 到 v0.5.21）。`release.yml` 拒绝 0.6.0 以下的 stable 版本，
  更新站点也只从 v0.6.0 及以后的 Release 构建，所以这些旧 Release 原样保留、不会被当成桌面端的发行。
  stable 发行成为仓库的 latest release（勾选 `allow_downgrade` 的回滚除外）。
- 每个版本的发行说明在 `docs/releases/<版本>.md`，例如 [0.6.0](releases/0.6.0.md)。

## CI

测试按依赖分三层，各个 job 和平台测试的约定见 [测试分层](testing.md)。持续集成与版本发布由两个主 workflow 负责（另有按需手动触发的设备与更新验收 workflow）：

- `ci.yml`：PR 推送时按变更范围运行测试，各平台和 Android 更新测试的入口见[测试分层](testing.md)。
- `release.yml`：
  - 安装包是 Flutter 版（`apps/flutter`，#401），文件名、更新源和签名与原生版相同；原生版不再发行。
  - 每次合入 main：macOS 与 Windows 桌面安装包（`macos`、`windows`，不读任何密钥：Windows 不签名、macOS ad-hoc 签名、
    没有更新签名；macOS 的安装包和 CLI 只构建 arm64，x86_64 只在手动触发的运行里构建，#459），以及 Linux（`x86_64`/`aarch64`）与 macOS 的 `ppvpn-cli` `tar.gz` 归档；依赖变了时保存
    `ci.yml` 恢复的构建缓存（`cache-*`）。什么都不发布。
  - 手动触发：`channel=stable` 在 tag `vX.Y.Z` 上、经 `desktop-release-approval` 审批后，在
    `desktop-release-stable` 里构建并签名，`release-files` 整体核对，`publish` 发 GitHub Release（桌面安装包、CLI 归档和启用时的官网 APK，
    SHA256SUMS 和构建 provenance），`site` 按 Release 重建更新站点，`site-deploy` 把它上传到 R2。
    `channel=dev` 在 main 上、`desktop-release-dev` 里构建，从不发布。`channel=site` 经同一审批，只按已发布的
    Release 重建并上传更新站点。
  - 构建号是 `DESKTOP_BUILD_OFFSET` 加 `release.yml` 的 run number，只增不减。偏移量按十进制读取，
    可以有前导零。构建号超过 65535 时，准备步骤会报错并停止。

## 后端地址

客户端连接的后端由构建时的 `PPVPN_API_BASE_DEFAULT` 决定，代码和 workflow 里都不写域名（#517）。它的值是一个 https 源（例如 `https://www.example.com`，不带路径）：

| 名称 | 类型 | 位置 | 用途 |
| --- | --- | --- | --- |
| `PPVPN_API_BASE` | 变量 | 仓库 | 正式后端：合入 main 的构建、`ci.yml` 的应用构建、stable 发布（包括不在环境里的 job，如 Linux CLI） |
| `PPVPN_API_BASE` | secret | 环境 `desktop-release-dev` | dev 构建的后端 |

- 正式后端的主机本来就是公开的，所以用变量；变量会原样出现在公开仓库的运行日志里。dev 后端的主机不能公开，所以 dev 构建读 secret，日志里会被遮住。不要把 dev 后端放进变量。
- `desktop-release-stable` 里不设 `PPVPN_API_BASE`：stable 只读仓库变量。

- 值为空时构建失败：`apps/flutter/scripts/ci-build.sh`（桌面、Android、iOS）、`tools/cli/build-release.sh`、`tools/desktop/ci/build-macos-native.sh` 都会检查。Flutter 的 `FLUTTER_TARGET=checks` 只生成绑定、分析代码并运行测试，无需配置后端地址。
- 应用里，登录页只信任这个地址的同源 Origin（同时接受该同源地址或以 `/` 开头的同源相对路径 `verification_uri` / `verification_uri_complete`，统一解析到 `PPVPN_API_BASE` 的 Origin，见 #667），代理配置的规则集下载同样支持将 `/` 同源相对路径按 `PPVPN_API_BASE` 补全为绝对 `https` URL，增强模式的健康检查对它的主机做完整检查，应用打开的网页（购买、路由规则、手机「我的」里的页面）也从它推出。
- 本地构建不设它时：Flutter 应用需要环境变量 `PPVPN_API_BASE`（或调试构建的设置项），CLI 按 dev 构建处理，也需要 `PPVPN_API_BASE`。
- 换后端域名只改变量，不改代码。
- 原生桌面版与自建推送代理已全部退役并由 Flutter 版（`apps/flutter`）及官方推送通道替代（#940）；`apps/macos` 仅保留 macOS 打包脚本与旧推送代理注销迁移 plist。

## Android 分发与签名

`apps/flutter/scripts/ci-build.sh` 用 `ANDROID_DISTRIBUTION=play|apk` 同时选择原生 flavor 和 Dart 的
`PPVPN_ANDROID_CHANNEL`。`ANDROID_FORMAT=aab` 默认用 `play`，`apk` 默认用 `apk`；AAB 不接受 `apk` flavor。
两个 flavor 保持同一个应用 ID `com.peakpassvpn.ppvpn`。Play 包不带官网更新安装器，商店上传仍由 `android`
任务使用上传密钥完成（[移动端接入](mobile.md)）；官网 APK 由单独的 `android-apk` 任务构建。

官网 APK 的签名证书必须与 Play App Signing 的**应用签名证书**及已有安装一致；Play **上传密钥**不能默认代替它。
只有能提供匹配的 APK 签名密钥时才启用。以下设置与 Play 上传用的 `ANDROID_UPLOAD_*` secrets 分开：

| 名称 | 类型 | 放在 | 内容 |
| --- | --- | --- | --- |
| `ANDROID_APK_SIGNER_SHA256` | 变量 | 仓库 | 应用签名证书的 SHA-256，64 位十六进制，可带冒号；公开 pin，也是官网 APK 任务的启用开关 |
| `ANDROID_APK_KEYSTORE` | secret | 环境 `desktop-release-stable` | 与该证书匹配的 APK 签名密钥库，base64 编码 |
| `ANDROID_APK_KEYSTORE_PASSWORD`、`ANDROID_APK_KEY_ALIAS`、`ANDROID_APK_KEY_PASSWORD` | secret | 环境 `desktop-release-stable` | 密钥库密码、别名和密钥密码 |

pin 必须是仓库变量，不能只放在环境里：job 是否运行在进入环境前就决定。pin 为空或显式选择 `publish_mobile=false`
（纯桌面热修发行）时跳过 APK，历史的纯桌面发行仍可发布；启用后只有 stable 审批成功才构建，缺密钥、签名不符或构建失败
都会阻止 `release-files` 发布。`PPVPN_UPDATE_SITE` 来自仓库变量 `DESKTOP_SITE_BASE`，该任务把 `PPVPN_RELEASE_CHANNEL`
设为 `stable`。

`tools/desktop/ci/android_release.py` 用 `apksigner` 验签并核对证书 pin，再用 `apkanalyzer` 核对包名、版本和
versionCode，产出 `PPVPN-<版本>-<构建号>-android.apk` 与 `release-meta-android-apk.json`。APK 与桌面安装包
一起进入 Release、SHA256SUMS 和构建 provenance；演练只生成草稿和站点 artifact。手机上的权限授权和安装确认
由用户操作，流程见[Android 分发与更新](mobile.md#android-分发与更新)。

`android-apk` 任务仅收集本次构建的 APK 和对应元数据。若发行目录里还有其他 `*-android.apk`，站点构建会在写入前拒绝，
以免旧包随当前版本一同发布。

## macOS APNs 签名与配置

macOS 通知由 Flutter 应用直接接入 APNs（#539）。在 `desktop-release-stable`，以及需要 Developer ID
签名的 `desktop-release-dev` 环境里配置 secret `MACOS_APNS_PROFILE_BASE64`：Apple Developer 门户生成的
**Developer ID** provisioning profile 的 base64 内容。它必须对应显式 App ID
`com.peakpassvpn.ppvpn.desktop`，授权 `com.apple.developer.aps-environment=production`，且 Team ID 与
`crates/service/src/macos_team_id` 一致；profile 中必须包含本次 `MACOS_SIGNING_P12_BASE64` 的签名证书。
开发、App Store、过期、通配 App ID、允许调试或证书不匹配的 profile 都会被打包脚本拒绝。

这个 secret 只传给受发布环境保护的 `macos` 打包 job；stable 仍须先通过 `approve`。脚本在临时目录解码，
经 `apps/flutter/scripts/macos-push-profile.py` 校验后嵌入 `Contents/embedded.provisionprofile`，再签名和公证。
所有 Developer ID 构建都必须带匹配的 profile，不能缺失后继续发布；本地直接打包时用 `PPVPN_MACOS_APNS_PROFILE`
传文件路径。无 Team ID 的 ad-hoc / CI 自签名构建移除 profile 和受限 entitlement，并关闭 APNs 注册。

安装包不再带 `PPVPN Agent.app` 或 `PPVPNClientFFI.framework`；旧 LaunchAgent plist 仅供升级时注销旧 job。
Sparkle 由 `apps/flutter/packaging/macos/SparkleArtifacts` 的清单和锁文件独立解析，不再依赖代理的 Xcode 构建。
签名后的真实推送和旧代理升级验收见 [macOS QA 清单](desktop/qa-checklist.md#macos)，无凭据打包检查不能替代它们。

## Windows 签名（Azure Artifact Signing）

`windows` job 在发布环境（`desktop-release-dev`、`desktop-release-stable`）里、下表的变量都在时用
Azure Artifact Signing 给程序、安装包和卸载程序签 Authenticode（#489）：`azure/login` 用 OIDC 登录 Entra 应用
（它对每个环境有 federated credential，并在证书配置上有 Certificate Profile Signer 角色），
`tools/desktop/ci/artifact-signing.ps1` 装好 SignTool 的签名插件（版本和 SHA-256 钉在脚本里），
`apps/flutter/scripts/sign-file.ps1` 逐个文件签名、加时间戳并验证。缺任何一个就不签名，和以前一样。
都不是 secret，放在两个环境里：

| 名称 | 内容 |
| --- | --- |
| `AZURE_CLIENT_ID`、`AZURE_TENANT_ID`、`AZURE_SUBSCRIPTION_ID` | Entra 应用、租户和签名账号所在的订阅 |
| `ARTIFACT_SIGNING_ENDPOINT` | 签名账号所在区域的端点，`https://eus.codesigning.azure.net/` |
| `ARTIFACT_SIGNING_ACCOUNT`、`ARTIFACT_SIGNING_PROFILE` | 签名账号和证书配置的名字 |
| `PPVPN_WINDOWS_PUBLISHER_EKU` | 服务的发布者钉：签名证书的身份 EKU（`1.3.6.1.4.1.311.97.*`，[安全](security.md)） |

`PPVPN_WINDOWS_PUBLISHER_EKU` 在第一次签名的 dev 构建之后才设：那次构建的日志（`check-publisher.ps1`）
打印签名证书的主题和 EKU。设上之前，签过名的构建里的服务照未签名构建那样接受安装目录里的客户端；设上之后
打包时先核对签名符合这个钉，服务也只接受符合的客户端。

## 更新站点（R2）

单独重跑部署作业时，先前构建的 artifact 可能已经过期。更新站点和官网下载两个上传脚本在写入前及
`--check` 演练时，都会重新读取各自桶内将被更新的指针和 appcast。桌面频道指针、stable 及旧 dev 地址的
appcast 和各平台下载指针按版本号各段再按构建号比较，Android 按 `version_code` 比较。
任一已有记录领先或无法解析，该脚本就会停止。同版重试和补齐缺失指针可以继续。
只有显式选择 `allow_downgrade` 的 stable 运行才可回退。`channel=site` 重建时先读完所有 Release 分页，
再按版本号选取已发布的最高稳定版。读取失败或站点已有更高版本时会停止。

更新站点 `https://pkg.peakpassvpn.com`（仓库变量 `DESKTOP_SITE_BASE`）是 Cloudflare R2 的一个 bucket。内容：

- `desktop/channels/stable.json`（桌面三平台 `macos-arm64`、`macos-x64`、`windows-x64` 的频道指针）和 `desktop/stable/appcast-<平台>.xml`（macOS、Windows 的 Sparkle 源）；
- 最新版本的 macOS 和 Windows 安装包 `desktop/stable/<版本>/<构建号>/<文件>`：appcast 的 enclosure 和频道指针的
  `url` 指向这里，而不是 GitHub Release（经 Cloudflare 缓存；GitHub 的下载在一些网络下很慢）。文件就是 Release
  里那份（`site` 先按 SHA256SUMS 和 provenance 校验），Sparkle/WinSparkle 再校验 EdDSA 签名；Release 里的
  资产不动，旧的下载地址照旧可用；
- 最新版本的 macOS `.pkg`（同一目录）：特权服务静默安装用它（#548，[宿主接入第 16 节](host-integration.md)）。
  发布用 Sparkle 的同一把 EdDSA 钥匙给 pkg 签名（release-meta 的 `install_ed_signature`），频道指针的 macOS
  平台项有 `install_file`、`install_url`、`install_length`、`install_sha256`、`install_ed_signature`。release-meta
  里没有这个签名的版本（#548 以前）不放 pkg，指针也没有这些字段，应用照旧用 Sparkle 的提示。两个 DMG、两个 pkg
  加 Windows 安装包，每个版本约 275 MB；
- 启用官网 APK 后，`android/stable/latest.json` 指向
  `android/stable/<版本>/<构建号>/PPVPN-<版本>-<构建号>-android.apk`。站点构建先核对 APK 元数据和文件的版本、
  长度与 SHA-256，再写任何桌面或 Android 文件。没有 APK 的历史 Release 仍可重建；有 APK 却缺元数据会拒绝。
  仅发布桌面版时，若本地输出目录还留有该频道的 `android/<频道>/latest.json`，构建在写入前停止。
  请换用干净的输出目录，以免把旧指针一起上传；
- 已停用的 dev 频道：`desktop/dev/appcast-<平台>.xml` 是 stable 的副本，让以前装的
  macOS 和 Windows dev 构建收到 stable 的更新；
- 已下线的 `linux/` 前缀（旧版 apt/dnf 仓库、安装包与 `linux/stable/latest.json`，#677）：站点不再生成该前缀，`upload-site.sh` 在上传完成后分页列举并幂等清理桶内残留的 `linux/*` 对象。

每次都从最新稳定 GitHub Release 重建站点（`site`），再由 `site-deploy`（只带 R2 的密钥）用 S3 API
（runner 自带的 AWS CLI，`tools/desktop/ci/upload-site.sh`）覆盖上传：先传不会变的文件（桌面安装包和 Android APK），再传 appcast 更新源，桌面频道指针和 Android `latest.json` 最后。不变的文件 `Cache-Control: public,
max-age=31536000, immutable`，其余 `no-cache`；bucket 里已有、内容不同的不变文件会被拒绝，整个上传不开始。
`desktop/`、`android/` 中任何一个前缀列举失败也会在上传前停止。
除幂等清理已退役的 `linux/*` 前缀外，不删除 `desktop/` 与 `android/` 下的既有对象：旧版本的安装包会累积，需要时手动清理（安装包只有当前频道指针所指的版本还在用）。

需要在仓库里建的（名字固定）：

| 名称 | 类型 | 放在 | 内容 |
| --- | --- | --- | --- |
| `R2_ACCOUNT_ID` | 变量 | 环境 `desktop-release-stable` 或仓库 | Cloudflare 账号 ID（32 位十六进制） |
| `PPVPN_PKG_R2_BUCKET` | 变量 | 环境 `desktop-release-stable` 或仓库 | `pkg.peakpassvpn.com` 背后的 bucket 名 |
| `PPVPN_PKG_R2_ACCESS_KEY_ID` | secret | 环境 `desktop-release-stable` | 只对该 bucket 有读写权限的 R2 API token |
| `PPVPN_PKG_R2_SECRET_ACCESS_KEY` | secret | 环境 `desktop-release-stable` | 同上 |

`update_site.py build` 在写入文件前检查 `--site-base` 和 `--download-base`。两个地址都需要 HTTPS 和主机名，可带端口和路径前缀，
不能含用户信息、空白、查询串或片段。纯桌面发行也执行这项检查。

`DESKTOP_SITE_BASE`（仓库变量，`https://pkg.peakpassvpn.com`）保持不变。不再需要 GitHub Pages 和
`github-pages` 环境。

上传脚本在生成计划、演练和正式部署时都会根据频道指针重新核对本地站点中安装包的上传路径、大小和 SHA-256。
检查包括 macOS 的 DMG 和签名 PKG、Windows 安装程序，以及发布中可选的 Android APK。
从外部 release 地址下载的桌面安装包无需放进站点。即使是显式回退，站点缺包或包内容不符也会在访问存储桶前中止。

演练（`rehearsal`，在 main 上的 stable 运行）照常构建、签名、出草稿 Release，按本次的文件构建站点，作为
artifact `site` 保留三天，并在日志里打出上传的顺序和缓存设置（`upload-site.sh --plan`）。审批之后，
`site-check` 在 `desktop-release-stable` 里带着 R2 的密钥只读地核对一遍（`upload-site.sh --check`）：
列出桶里 `desktop/` 和 `android/` 下的对象，像上传那样比对不可变文件（内容不同就失败），并列出真正上传时
会覆盖的现有文件以及待清理的 `linux/*` 对象数量，结果写在运行摘要里。演练不上传任何东西；密钥的写权限在第一次正式发布时才用到。

### 官网下载（私有桶）

官网桌面下载入口（`macos-arm64`、`macos-x64`、`windows-x64`）和 0.6.0
之前的应用的更新检查都走后端：`/api/v1/desktop/native/releases/<平台>/download` 跳转到私有 R2 桶里安装包的
短时签名地址，`/api/v1/desktop/releases/<平台>/appcast.xml` 是 Sparkle 源。后端没有发布记录，每次请求都读桶里
的渠道指针，所以发布就是上传文件、再移动指针：

- `clients/desktop/native/releases/<版本>/<构建号>/<安装包>` 和同目录的 `release-meta-<平台>.json`，不可变；
- `clients/desktop/native/channels/stable/release-meta-<平台>.json`：指针，即 release-meta 加上 `path`（安装包的 key）。

macOS 从 0.6.2 起另有首次安装用的 `PPVPN-<版本>-macos-<架构>.pkg`（与 DMG 同在 Release、SHA256SUMS 和 provenance 里）。
它的 release-meta 里 `file`、`length`、`sha256`、`ed_signature` 仍是 DMG 的（Sparkle 更新用），另加
`install_file`、`install_length`、`install_sha256`；上传时指针再加 `install_path`（`.pkg` 的 key，与 `path` 同一个
`<版本>/<构建号>` 目录）。这四项要么都有且都对，要么都没有；只允许出现在 macOS 上。后端遇到不全或不对的一组会让整个
指针 503（下载和旧版更新源一起停），所以 `upload-downloads.sh` 在 `--plan` 阶段就按同样的规则拒绝，演练和 PR 的测试
都能发现。有这四项时 `/download` 给 `.pkg`，后端的旧版更新源仍指向 DMG。

正式发布和演练都会在 `release-files` 收齐文件后、创建 GitHub Release 前运行
`tools/desktop/ci/upload-downloads.sh --plan release`。这一步只检查本地文件，按本次准备的版本和构建号核对
官网安装包与各平台元数据，检查失败就停止发布。

`downloads-deploy`（`tools/desktop/ci/upload-downloads.sh`）在 GitHub Release 发出之后，用同一批文件（artifact
`release-files`）上传：先按 release-meta 核对每个安装包（长度、SHA-256 与 `ed_signature`），
桶里已有而内容不同的发布文件直接拒绝、内容相同的保留（失败后可以重跑），全部传完才移动三个桌面平台指针。指针一动，
官网下载的就是这个版本，旧版应用也会收到更新提示。演练时由 `downloads-check` 只读地做同样的核对
（`--check`），并列出每个指针现在指向的版本，不写任何东西。

| 名称 | 类型 | 放在 | 内容 |
| --- | --- | --- | --- |
| `R2_CLIENT_BUCKET` | 变量 | 仓库 | 后端读的私有 bucket 名 |
| `R2_ACCESS_KEY_ID` | secret | 环境 `desktop-release-stable` | 只对该 bucket 有对象读写权限的 R2 API token |
| `R2_SECRET_ACCESS_KEY` | secret | 环境 `desktop-release-stable` | 同上 |

## v0.5.21 的发布文件

v0.5.21 的文件由当时的 `release.yml` 在 tag 上构建，带 GitHub artifact attestation。仓库当时叫 `ppvpn-core`（后改名 `ppvpn-client`），attestation 记的是旧名，所以校验时仍写旧名。下载后校验：

```sh
sha256sum -c --ignore-missing SHA256SUMS   # macOS: shasum -a 256 -c --ignore-missing SHA256SUMS
gh attestation verify ppvpn-core-linux-amd64 \
  --repo peakpassvpn/ppvpn-core \
  --signer-workflow peakpassvpn/ppvpn-core/.github/workflows/release.yml \
  --source-ref refs/tags/v0.5.21
```

`--ignore-missing` 允许只下载部分文件。Windows 没有 `sha256sum`，用 `Get-FileHash -Algorithm SHA256 <文件>` 与 `SHA256SUMS` 中的值比对。
只带 `--repo` 时，attestation 只证明文件由本仓库的某个工作流构建；加上 `--signer-workflow` 和
`--source-ref` 才把它限定为 `release.yml` 在该 tag 上的构建。

Go 内核的构建、移动端产物和 Go 时代的发布流程见 tag `v0.5.21` 上的本文件。

## 固定工具链

- Rust：`rust-toolchain.toml`（与 Sail 的 CI 和发行一致）；改它时同时改 `ci.yml` 里的版本。
- Sail：`Cargo.toml` 按提交固定（`[workspace.dependencies]`），`[patch.crates-io]` 与该提交的 Sail 保持一致，
  CI 的 lint job 会核对。
- BoringSSL：用 btls 为所固定提交发布的预编译库（校验 `SHA256SUMS` 和构建 attestation），不在 CI 里编译。
- 发行构建的 crate 来自 Actions 缓存（`.github/actions/cargo-home`，键为 Cargo.lock 的哈希，只在 main 上保存），之后 Cargo 离线，构建用的正是缓存里的 crate；缓存未命中时先 `cargo fetch --locked`。
- 测试工具里的 Go（`test/go.mod`）：只用于测试时启动的辅助程序（假节点、`ldnslab` 等），不进入任何发行物。

## 发布检查表（Desktop 和 CLI 的发行）

- 发行提交的 PR 上 `ci.yml` 全部通过，没有只改文档而跳过的步骤。
- 源码归档包含 `LICENSE`、`THIRD_PARTY_NOTICES.md` 和对应版本的依赖清单。
- 发行构建不含测试专用 feature（`tools/release-features-check.sh`）。
- `release-files` 收集时检查当前版本的 Linux x86_64、Linux aarch64 和 macOS universal CLI 归档。
  每个平台的程序包和符号包都要存在且非空，不能混入其他版本的 CLI 归档。
- Profile golden 变化已人工审阅，文档示例与公开 API（`docs/host-integration.md`）同步。
- 上层产品完成平台签名、公证/发布签名、权限声明和升级演练。
- 发布环境不包含 Profile、会话密钥、本地代理状态或开发日志。
