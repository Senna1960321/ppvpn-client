# 移动端接入

本文说明 Rust 引擎给 iOS 和 Android 宿主提供什么、还缺什么。接口契约见 [宿主接入](host-integration.md) 第 11 节，计划和分工见 #448。

## 结构

```
界面进程（Flutter + Rust 客户端状态） ── Unix socket，Core API v1 ──  隧道进程
                                                                    VpnService / NEPacketTunnelProvider
                                                                      │ 几个 C 函数（JNI / C ABI）
                                                                    Rust 隧道宿主：Engine + engine-host::dispatch
```

- 引擎只在隧道进程里运行，和系统 VPN 同生共死，不在界面进程里长期运行。
- 界面进程和桌面一样说 Core API v1，只是 transport 换成到隧道进程的 Unix socket。
- 原生层只调隧道宿主的几个 C 函数：启动、停止、网络变化、休眠和唤醒，Android 上还有 socket 保护。完整的引擎 FFI 不做。

## 现状

- **已有：** 引擎的移动端接口（[宿主接入](host-integration.md) 第 11 节）：
  - `tun_settings`：宿主照着它建隧道；
  - `TunConfig::with_fd`：宿主建好的 TUN 交给引擎；
  - `SocketProtect`：Android 的 socket 保护；
  - `Engine::set_network_state`：宿主推送网络；
  - mobile profile 和 `max_connections`。
- **隧道宿主（`crates/tunnel-host`）：**
  - C ABI：`include/ppvpn_tunnel.h` 是契约，函数有 settings、start、stop、network_changed、sleep、wake；
  - 隧道 socket 上的 Core API v1，报文格式见 #448；
  - 隧道进程里的健康检查（见下）；
  - iOS 的 XCFramework：`scripts/build-xcframework.sh <输出目录>`，产物是 `PPVPNTunnel.xcframework`（真机和模拟器的静态库，模块名 `PPVPNTunnel`）和 `PPVPNTunnel.ldflags`（扩展要链接的系统库）。只放进网络扩展，不放进 app。
  - Android 的 JNI：`scripts/build-android.sh <输出目录>` 产出 `<abi>/libppvpn_tunnel.so`（arm64-v8a、x86_64，放进 app 的 jniLibs），Kotlin 类 `com.peakpassvpn.ppvpn.tunnel.TunnelHost`（`apps/flutter/runner/android`）。只有 `:tunnel` 进程的 TunnelService 加载它。函数同 C ABI，错误同样以 JSON 字符串返回；`Listener` 的 `protect(fd)` 转给 `VpnService.protect`，`onExit(reason)` 即 C ABI 的 on_exit。
- **Android 的 TunnelService（`apps/flutter/runner/android`）：** 按 `settings` 用 `VpnService.Builder` 建 TUN，把非 VPN 的最佳网络作为 NetworkState 推给宿主（启动前先推第一份，和 iOS 一样），先创建 `filesDir/data` 再在 TUN 的 fd 上启动宿主，socket 是 `filesDir/data/tunnel.sock`（与 Flutter `ClientConfig.data_dir/tunnel.sock` 对齐），状态目录是 `filesDir/tunnel-state`。宿主开始服务后报告 on。`apps/flutter/scripts/ci-build.sh` 把两个 ABI 的 `libppvpn_tunnel.so` 放进 APK。
- **iOS 的 PacketTunnelProvider：** 与 Flutter 客户端约定使用 App Group 的 `data/tunnel.sock`（`ClientConfig.data_dir/tunnel.sock`）；扩展先创建 `data` 目录，状态目录仍为 App Group 的 `tunnel-state`。
- **iOS 界面内测速引擎：** App 自己的 `NWPathMonitor` 也推送初始网络与后续变化；与扩展共用 `Shared/NetworkState.swift`，避免将 utun 当作物理网络。标准引擎保留最近网络并在重建时恢复，iOS 探测与出站 socket 在连接前绑定物理接口，避免被自己的 VPN 捕获。
- **CI：** iOS、Android 的构建和 Linux 上的测试；Android 模拟器上的冒烟测试明确选择 `apk` flavor，会拉起系统 VPN，经 `tunnel.sock` 调用宿主，再断开。另有真实更新插件的 Robolectric 测试、APK 签名工具测试和 Flutter 更新页面测试，范围见[测试分层](testing.md#android-分发与更新测试)。
- **商店发布（`release.yml`）：** 合入 main 时，`ios` 和 `android` 两个任务都只构建，不上传，用来提前发现构建问题。stable 渠道（正式发布和演练都算）在批准后才使用发布密钥并上传：iOS 传到 TestFlight，Android 的 `play` flavor App Bundle 用 Play 上传密钥签名后传到 Google Play 的内部测试轨道（`tools/desktop/ci/play_upload.py`）。versionCode 用发布的构建号。本地构建 APK 和 AAB 时，`PPVPN_BUILD_NUMBER` 按十进制读取，允许前导零，0 按 1 处理（#949）。
  iOS 导出前会清理 `build/ios/ipa` 下的旧 IPA，导出后须恰有一个非空 IPA 才能继续校验并上传。
  - Android 用 `desktop-release-stable` 里的这几个 secret：
    - `ANDROID_UPLOAD_KEYSTORE`：上传密钥库，base64 编码；
    - `ANDROID_UPLOAD_KEYSTORE_PASSWORD`、`ANDROID_UPLOAD_KEY_ALIAS`、`ANDROID_UPLOAD_KEY_PASSWORD`；
    - `PLAY_SERVICE_ACCOUNT_JSON`：对这个 App 有发布权限的服务账号密钥。
  - 还没有上传密钥或服务账号时，stable 渠道照样构建，但用 debug 密钥签名，不上传，只给出一条警告。
  - Google Play 规定新 App 的第一个包只能在 Play Console 里手动上传，stable 运行产出的 App Bundle 会作为 artifact 保留，供手动上传使用。
  - 发布状态由仓库变量 `PLAY_RELEASE_STATUS` 决定，默认 `completed`。App 从未发布过时，Play 只接受 `draft`。
- **官网 APK 发布：** 独立的 `android-apk` 任务在 stable 审批通过、仓库设置了 `ANDROID_APK_SIGNER_SHA256` 时才运行。需要与 Play App Signing 应用签名证书一致的密钥；不能把 Play 上传密钥当作这个前提。配置、失败门禁和站点路径见[构建与发布](release.md#android-分发与签名)。
- **还没有：**
  - 带 profile 的真实物理手机真机人工回归（CI 里用模拟器完成冒烟验证）；Android 系统级 Always-on VPN 自启动（连接期间状态栏常驻前台服务通知已随 `TunnelService` `startForeground` 落地）。

## Android 分发与更新

两个 flavor 的应用 ID 都是 `com.peakpassvpn.ppvpn`。`play` 交给 Google Play 更新，不包含 APK 下载器、安装权限或更新文件 provider；「我的」隐藏购买和 About 网页入口，消息及通知链接只允许同一 HTTPS 源的设备授权、工单和账号删除路径。`apk` 保留官网分发的界面并提供应用内更新。构建命令和产物见 [Flutter 构建说明](../apps/flutter/README.md#android-distributions)。

官网 APK 编译时同时设置 `PPVPN_UPDATE_SITE` 和 `PPVPN_RELEASE_CHANNEL`，从 `<站点>/android/<频道>/latest.json` 检查更新。应用启动 15 秒后检查，此后每 24 小时检查一次；没有编译更新源的构建不显示更新入口。未登录的页面和登录后的「我的」都能打开「检查更新…」。发现新版本后，用户点「下载并安装」；若系统尚未允许此来源安装应用，先到系统设置授权，返回后再点一次，最后由 Android 安装界面确认。这里不做静默安装。

原生更新插件只接受配置中的 HTTPS 源，不跟随重定向；下载到应用私有缓存，核对长度、SHA-256、包名、版本名、更高的 versionCode 和与当前安装一致的签名证书，再经只读 `content://` URI 交给系统安装器。更新源上限为 64 KiB，APK 上限为 512 MiB；签名密钥轮换需要另做迁移，不能直接换证书。真实设备上的完整升级、权限返回、后台切换与账号保留仍需人工验收，Robolectric 不代替这些检查。

## 隧道进程里的健康检查

界面进程在后台会被挂起，而断线多发生在这时（锁屏、切网络），所以检查和恢复放在隧道宿主里，规则同桌面（`ppvpn_engine_host::health`，#438）：

- **一轮检查：** 引擎在运行（含 degraded），有选中的节点，且它的入口 TCP 探测成功。桌面的直连请求、捕获检查和经本地代理的路径检查在手机上做不了：隧道实例没有本地代理，所有流量都进隧道。
- **恢复：** 在进程内停止再启动引擎，TUN 不动，系统的 VPN 图标不闪。每个恢复周期一次；两轮健康或用户的一次连接（`/v1/start`）开始新的周期。
- **放弃：** 同一周期里第二次需要恢复，或引擎 `Fatal`（无法自愈，而 profile 只在界面进程里）：经 `on_exit` 通知原生层结束隧道，免得设备卡在一个不通的隧道后面。
- **离线：** 原生层报告断网时不检查，这时的失败与隧道无关。
- **报告：** 每一步在 `/v1/watch` 上写一帧 `{"kind": "health", "state": "healthy" | "settling" | "rechecking" | "recovering" | "failed", "detail"?}`。

## 移动端的 TUN

`Role::Tun` 加 `Platform::Ios` 或 `Platform::Android` 时，引擎生成的 TUN 配置和桌面不同：

- **隧道由宿主建立：** 引擎不设置 `auto_route`、`strict_route` 和路由层的地址排除，也不给 TUN 网卡起名。入口地址在路由规则里照样直连。
- **IPv4 和 IPv6 都进隧道（#511）：** 隧道有一个 IPv6 ULA 地址，IPv6 路由是 `::/0`，所以双栈网络上 app 的 IPv6 不会绕过 VPN。MTU 是 9000，和 `tun_settings` 一致。
- **没有 IPv6 出口时（hand-off）：** 和桌面一样。宿主推送的网络没有全局 IPv6 地址时，直连的全局 IPv6 目的地按域名改走 IPv4，直连解析只取 IPv4；代理流量照常发往节点。网络变化后重新判断，变了就热切换（`KernelSwitched`），`host ipv6` 日志行记录判断结果。还没推送网络或断网时按有 IPv6 出口处理。
- **与桌面相同的前导规则：** 嗅探、DNS 劫持、隧道自身网段和 fake-ip 段的拒绝、私网直连。
- **DNS：** 宿主给系统的 DNS 地址是隧道网段里的 `10.60.159.90`。查询进隧道后由 DNS 劫持应答；劫持排在拒绝隧道网段的规则之前。
- **入口探测的 ICMP 不需要特权：** iOS 用 `SOCK_DGRAM` ICMP socket；Android 需要 `net.ipv4.ping_group_range` 包含当前组，否则报 `ICMP_UNSUPPORTED`。

## 宿主的职责

这些由隧道宿主和原生层负责：

- 让引擎实例与系统 VPN 的生命周期同生共死；
- VPN 权限授权、前台服务、Always-on VPN、进程重建和通知；
- 持久化选中节点、ingress pin 和 `routing_mode`，每次 apply 一起传入；
- Profile 里有节点凭据。隧道进程只经 socket 随 `apply` 拿到它，自己不落盘。界面进程把核心最后接受的一份写在自己数据目录的 `saved-profile.json` 里（Android 的 `filesDir`，iOS 的 App Group 容器；Unix 权限 0600），用于启动时新 Profile 拿不到或被拒绝的情况（#532，见 host-integration.md 第 9 节）。
- 后端地址编译进应用：`scripts/ci-build.sh` 要求 `PPVPN_API_BASE_DEFAULT`，CI 和发布从 GitHub 的 `PPVPN_API_BASE` 传入（#517，见 [构建与发布](release.md#后端地址)）。手机上没有环境变量可以改它，「我的」里打开的网页也从这个地址推出。
- 推送走官方通道（#539）：iOS 和 macOS 用 APNs，Android 用 FCM。原生层申请通知权限、向系统注册，拿到 APNs device token 或 FCM registration token 后调用 `set_push_token(token, bundle_id, environment)`（Flutter 桥接）。每次启动和令牌轮换时都要调用，令牌保存在 UI 进程数据目录的 `push-token.json`（0600），退出登录后保留供下次登录使用。
  - **iOS 与 macOS（Apple 按安装绑定）**：先查询 `GET /api/v1/devices/apple/config` 确认服务端能力、topic 与环境，再用本地私有的 32 字节 base64url 安装证明（`apple-push-installation.json`，0600）调用 `POST /api/v1/devices/apple/installations`、`POST …/{id}/bindings` 绑定当前登录会话，并经 `POST …/{id}/registrations` 登记或轮换十六进制 APNs token；不再通过旧 `POST /api/v1/devices` 接口登记 `ios` 或 `macos`。同账号旧登记（含旧接口或重装留下的旧安装）及已登出会话的登记由服务端直接接管，无需先注销；退出登录时调用 `DELETE …/bindings/{binding_id}` 解绑。五类 409 按契约分类处理：`DEVICE_TOKEN_OWNERSHIP_CONFLICT` 记日志、当次不重试且不提示用户重登，等下次启动或系统回调新 token 再按正常流程登记；`DEVICE_BINDING_CONFLICT` / `DEVICE_REGISTRATION_CONFLICT` 重查安装拿到最新 ID 后重试一次；`DEVICE_REQUEST_CONFLICT` 换新 `request_id` 重发；`DEVICE_INSTALLATION_SCOPE_CONFLICT` 新建 `installation_id` 重试一次。通知载荷带 `delivery_id=push:<id>`，点击后用当前登录会话请求 `GET /api/v1/messages/deliveries/{delivery_id}` 换出当前用户的站内信，绝不信任载荷中的账号、正文或链接，404 时也不回退使用载荷中的 `message_id`。macOS 宿主与打包说明见 [macOS 通知](../apps/flutter/README.md#macos-push-notifications)。
  - **Android（FCM）**：沿用 `POST /api/v1/devices/register`（`platform=android`）登记 FCM registration token，轮换与退出登录时调用 `POST /api/v1/devices/unregister` 注销。
  - **Windows（WNS）**：通过 External-Location Sparse MSIX 获取包身份与 WNS channel URI，经 `POST /api/v1/devices/register`（`platform=windows`）登记并在退出登录时注销；自建推送代理已退役（#940）。

### iOS APNs 宿主（#539）

`apps/flutter/scripts/install-ios-plugin.py` 在生成的 AppDelegate 的 `didFinishLaunching` 返回前安装
`PPVPNPush` 通知代理；Flutter 隐式引擎创建后再注册 `PPVPNPlugin`，接收 APNs token、解析签名描述文件中的
APNs 环境（`development` 映射为 `sandbox`，正式包为 `production`）并建立方法通道。每次启动注册 APNs；
首次登录后才申请通知显示权限，已拒绝的权限不反复弹窗。通知在前台可显示 banner，点击冷启动应用时，
`PushInbox` 暂存点击，等 Dart 初始化客户端及第一帧之后交付。token 轮换通过 `com.peakpassvpn.ppvpn/push`
交给 `set_push_token` 在同一安装绑定下更新，退出登录在撤销会话前调用 `DELETE …/bindings/{binding_id}` 解绑。

点击通知后按 `delivery_id` 请求 `GET /api/v1/messages/deliveries/{delivery_id}` 加载当前账号的正文及正文链接；
不直接打开推送载荷提供的 URL，也不根据载荷判断账号归属。找不到对应站内信（404）时打开消息中心列表，
未登录时保留登录页面；已经打开消息中心时复用该页面。退出登录或切换账号、团队时清空消息缓存和待打开请求，
旧的异步结果不再更新页面。未读数轮询随 Flutter 生命周期暂停、恢复，不需要后台常驻。

发布前需在 Apple 开发者账号为 `com.peakpassvpn.ppvpn` 开启 Push Notifications，并更新 App Store
描述文件，使其含 `aps-environment=production`（`Runner.entitlements` 的值）。APNs p8、key ID 和 team ID
只配置在后端，不随客户端发布。没有这项能力的旧描述文件不能用于签署此版本；重新生成后再发布。
本地开发签名使用对应开发描述文件和 `development` entitlement。

验收：真机分别测试允许／拒绝通知、前台／后台／应用退出后的送达、点击冷启动、token 轮换、同账号覆盖旧登记、
跨账号活跃会话冲突不误弹窗、退出登录后不再送达；模拟器及无签名构建不作为 APNs 真实送达验收。
`apps/flutter/checks/` 下的 `mobile_push_test.dart` 检查方法通道与生命周期，`messages_push_test.dart`
检查 `delivery_id` 解析、404 防回退、重复点击及账号缓存隔离，`ios_push_test.py` 编译运行原生缓存与环境解析逻辑并检查启动注入；
另有核心按安装绑定与 409 分类单测，以及 CI 的 iOS 编译和启动检查。
