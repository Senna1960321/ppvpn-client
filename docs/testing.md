# 测试分层

本仓库的测试分三层。层由测试需要的外部依赖决定：写测试之前先问一句「它要什么外部资源才能跑」，答案就决定它放在哪一层。每往上一层，多一级依赖：

| 层 | 名称 | 外部依赖 | 标记 | `cargo test` 默认跑吗 | 入口 |
|---|---|---|---|---|---|
| **L1** | 单元 | 无：内存里的假 runtime，不起 Sail，不碰网络，不要权限 | 无 | ✅ | `make test-unit` |
| **L2** | 集成 | 进程外的真实依赖，但不要权限：进程内的真 Sail 实例（只走回环地址和本地假节点）、平台的密钥存储 | Cargo feature `it-sail` | ❌ | `make test-integration` |
| **L3** | 系统 | 系统级资源，要特权：真 TUN、路由、ip rule、DNS、WFP，网络命名空间 | Cargo feature `system`（加 `#[ignore]`） | ❌ | `make test-system` |

层数的依据是依赖深度的真实台阶：L1 什么都不要；L2 要一个真的 Sail（或系统服务），但仍在一个普通用户进程里；L3 改的是机器本身的网络状态，必须隔离在命名空间里并在事后核对宿主没被改动。想加一层，先证明它在依赖上和上下两层都不重合。

**过渡期说明。** 现有测试还没有按层打标记（引擎组负责搬迁）。在那之前：

- `make test-unit` 就是 `cargo test --locked`，其中也包括今天已有的、在进程内起真 Sail 的测试（例如 `runtime::sail_tests`、`ppvpn-core-lab` 的测试），它们按定义属于 L2；
- `make test-integration` 目前只有 CLI 的密钥存储测试（`crates/cli/tests/keystore.rs`，Linux 的 Secret Service、macOS 的登录钥匙串）；
- `make test-system` 是 `tools/test-system-linux.sh`，跑的是已经用 `#[ignore]` 隔开的 netns 测试和网络变化脚本。

搬迁完成后，`cargo test` 只剩 L1，`it-sail` 打开 L2，`system` 打开 L3，入口不变。

---

## L1 单元

**位置：** 紧挨着被测代码，`foo.rs` 的测试写在 `foo_tests.rs` 或同文件的 `#[cfg(test)] mod tests`；跨模块的契约测试在 `crates/*/tests/`。

**约束：**
- 不启动 Sail 实例：用 `runtime::fake`（feature `testing`）或纯函数；
- 不监听真端口、不连网络、不读环境里的网络配置；
- 不要 root，不改任何系统状态；
- 可以读 `testdata/`（Profile、golden、规则集）。

**写什么：** 默认写在这里。Profile 的严格解析和校验、翻译出的配置、golden（`testdata/golden`）、错误码和事件的契约、Engine 的状态机（用假 runtime）、CLI 的文本和 JSON 输出。

**反模式：**
- ❌ 在 L1 里起 Sail 或绑真端口——那是 L2；
- ❌ 用 `sleep` 等后台任务——用假时钟或显式的通知。

## L2 集成

**位置：** 与被测的 adapter 同模块（例如 `runtime/sail_tests.rs`），或 `crates/*/tests/`。代码用 `#[cfg(feature = "it-sail")]` 圈起来。

**约束：**
- 真 Sail 实例只在当前进程里，只监听回环地址；
- 对端是本地起的服务：**用 Sail 自己的入站在回环上做协议服务端**（Shadowsocks 2022、VLESS + REALITY、AnyTLS），或 `test/` 里的 Go 辅助程序；不用 Docker，不连外网；
- 不要 root，不改宿主网络；
- 每个测试自己的 `state_dir`、端口用 0 让系统分配，测试之间互不依赖。

**写什么：**
- 运行时适配层：启动、reload、停止、事件、遥测，对真 Sail；
- 三种协议的互通和路由判定（原来 Docker 实验网 `test/lab/engine/cases` 里的用例搬到这里，对端改成 Sail 入站）；
- 平台密钥存储（Secret Service、钥匙串）。

**反模式：**
- ❌ 用 L2 测参数校验和错误码——那是 L1；
- ❌ 依赖外网或真实节点——那是人工验收，不是测试层；
- ❌ 需要 TUN 或特权——那是 L3。

## L3 系统

**位置：** `runtime/netns_tests.rs`、`tunrules/linux_tests.rs`、`runtime/windows_tests.rs`，桌面端的 `crates/desktop/src/e2e_linux.rs`；脚本在 `test/netns/` 和 `test/lab/localdns/`。代码用 `#[cfg(feature = "system")]` 圈起来，测试本身 `#[ignore]`，所以普通的 `cargo test` 永远不碰宿主的路由。

**约束：**
- Linux：每个测试在自己的网络命名空间里跑（`test/netns/run.sh`），前后核对宿主的路由、规则、网卡、nftables 和 DNS，任何差异都算失败；
- Windows：管理员身份，TUN 只路由 `198.18.0.0/16`，runner 自己的流量不受影响，前后核对适配器、路由、DNS 和 WFP 过滤器；
- 需要故障注入时用 feature `fault-injection`，只有测试构建打开它，发行构建拒绝它（`tools/release-features-check.sh`）。

**写什么：** TUN 的策略路由守护、网络变化（dns-local 跟随默认网卡、断网期间不切内核，严格模式 `SWITCH_GRACE_MS=0`）、实例失败和被 kill -9 之后的清理与重建（G7）、桌面增强模式端到端。

**目标：** 少而精。L3 的一条用例抵得上几十条 L1，验证的是"串起来没串味"，不是覆盖每个分支。

**反模式：**
- ❌ 用 L3 测本可以在 L1、L2 验证的逻辑；
- ❌ 在宿主命名空间里改任何东西。

---

## CI 什么时候跑哪一层

只有两个 workflow：`.github/workflows/ci.yml` 在 PR 推送时跑全部测试，`.github/workflows/release.yml` 在合入 main 时构建安装包（见 [release.md](./release.md)）。没有合并队列，没有定时运行。

`ci.yml` 在每个 PR 的每次推送上按变更范围并行运行下面这些 job。命名规则：与平台无关的 job 按它检查的内容命名（实际跑在 ubuntu 上，只是实现细节）；平台 job 以系统命名，只覆盖该系统自己的代码。

| job | 内容 |
|---|---|
| `lint` | 敏感信息检查（tree 和新增提交）、`cargo fmt`、clippy、Sail 的 patch 与 lock 核对、发行 feature 检查 |
| `advisories` | cargo-deny（`deny.toml`）：Cargo.lock 对 RustSec 安全公告，以及依赖来源（只许 crates.io 和列出的 git 仓库，git 依赖要钉 tag 或 rev）。公告只在改了依赖的 PR（`tools/ci-changes.sh` 的 `deps`）上算失败，其他 PR 上是警告；暂时修不了的公告列在 `deny.toml` 的 `ignore` 里，写明原因和修复它的 issue 或 PR |
| `unit` | L1（`make test-unit`） |
| `integration` | L2（`make test-integration`），与 L1 并行 |
| `desktop` | 桌面各层：特权 service、客户端 crate 和移动端隧道宿主（`crates/tunnel-host`，Linux 上）的测试与 clippy、桌面/Android 发布脚本、实际 release workflow 条件的 Node 测试、Swift 绑定和 AppLogic 测试 |
| `linux` | Linux 自己的：网络命名空间里的 L3（`make test-system`：tun 及 G7、network-change），以及桌面增强模式端到端 |
| `macos` | macOS 自己的：整个 workspace 在 aarch64 上的 clippy（x86_64 只检查 btls-sys 用的是预编译的 BoringSSL：我们没有按架构区分的代码，构建脚本要 Apple SDK，也搬不到 Linux 上）、macOS 平台测试（原生版 app 不再构建，#459） |
| `windows` | Windows 自己的：桌面链接的 crate 在 MSVC 上的 clippy、Windows 平台测试、G7 Windows（原生版 app 已删除，#459、#522） |
| `flutter` | Flutter 桌面 app（#401）在 Linux、macOS、Windows 上构建和冒烟测试，只在它或它构建所用的 crate（客户端、core、account、engine-host、service）变了的时候；`flutter analyze` 和 `flutter test checks/` 只在 Linux 上跑（#459） |
| `android` | Android APK 构建、真实更新插件的 Robolectric 与签名工具测试、模拟器 VPN 冒烟测试。Flutter、隧道宿主或 `tools/desktop/ci/android-update-tests/` 变化时运行 |
| `ios` | iOS 模拟器应用构建和冒烟测试。修改 `ppvpn_tunnel.h` 或 `build-xcframework.sh` 时也会运行，核对扩展导出符号并链接模拟器版本 |
| `tunnel (ios)` | 移动端隧道宿主给 iOS 网络扩展的 XCFramework（#448，`crates/tunnel-host/scripts/build-xcframework.sh`），PR 上只构建真机一片（网络扩展不在模拟器里运行；完整的 XCFramework 由 `release.yml` 给 TestFlight 构建）。只在隧道宿主、engine-host、依赖、ci.yml 或只有 iOS 才编译的 core 代码变了的时候（`tools/ci-changes.sh` 的 `tunnel`），因为 macOS runner 很少。冷构建约 25 分钟，Rust 缓存用自己的 `tunnel` 键 |
| `tunnel (android)` | 移动端隧道宿主给 Android VpnService 的 `libppvpn_tunnel.so`（#448，`crates/tunnel-host/scripts/build-android.sh`），PR 上只构建 arm64-v8a，并对 Android 目标跑 clippy（JNI 绑定只在 Android 上编译）。触发条件同 `tunnel (ios)`，跑在 Linux runner 上，不缓存 |

L1 和 L2 只跑一遍（`unit`、`integration`）；`macos`、`windows` 不重跑，只编译（clippy 覆盖各平台 `cfg` 的代码）并跑平台测试。

若只改了 WinSparkle 构建脚本、补丁、全屏检测头文件或 Windows 的 window_manager 布局钩子，Flutter 矩阵只在 Windows 上构建客户端、打包安装程序并运行安装冒烟测试。

只改了 `docs/` 或 Markdown 的 PR，各 job 照样运行并报告，但都跳过构建和测试步骤（`tools/ci-changes.sh` 的 `code`）；`lint` 仍做敏感信息检查，`advisories` 照常检查（只读 Cargo.lock，约一分钟）。

文件移动或重命名时，CI 按新旧两个路径决定要跑的任务。例如把 Flutter 资源移到 `docs/` 后，仍会构建 Flutter 和 Android 应用。

手动重跑：`gh workflow run ci.yml --ref <分支>`（`windows` 的 G7 Windows 这时跑 5 遍）。

### Android 分发与更新测试

- `tools/desktop/ci/android_distribution_test.py` 执行实际 flavor 生成、构建和冒烟脚本中的命令，验证参数、产物路径及 CI 范围；`android_release_test.py` 和 `upload_site_test.py` 执行实际打包、站点构建及上传脚本，验证 APK/PKG 收集、拒绝时不写文件、不可变对象和上传顺序。运行整个 Python 集合需要 Python 3.11+ 和 Linux 的 Bash（上传脚本用关联数组，macOS 自带的 Bash 3 不支持）：`python3 -m unittest discover -s tools/desktop/ci -p '*_test.py'`。
- `tools/desktop/ci/android-update-tests/` 用生成的真实 Gradle flavors 编译生产 Kotlin 源码及 manifest，Robolectric 在 API 26/35 上运行 APK 插件、API 35 上核对 Play 排除安装能力；临时密钥配合真实 `apksigner`、`keytool`、`apkanalyzer` 检查签名和打包。Node 测试用 GitHub 的表达式求值器运行实际 workflow 条件。依赖和运行命令见[测试 runner](../tools/desktop/ci/android-update-tests/README.md)。
- `apps/flutter/checks/` 的 `flutter test checks/` 覆盖 Play 链接策略、未登录时的更新入口，以及使用应用实际字体的 320 px 更新状态界面。先由 `scripts/ci-build.sh` 准备 Flutter 依赖和 FRB 生成代码；该脚本在分析 Dart 时一并运行这些测试。
- 真机验收仍需覆盖：Play 页面入口限制、首次启动与自动检查时序、Flutter/native 通道上的失败重试、未知来源权限返回、完整的同签名升级及账号保留、后台/旋转与真实网络超时。受控的 HTTPS 响应、PackageManager fixture 和 widget 状态不代替这条完整流程。

### 平台测试

只对某一个系统有意义的测试，要么放在以该系统命名的模块里（`darwin`、`windows`、`windows_tests`），要么列在下表里。`macos` 和 `windows` 只按这些过滤条件跑测试（`cargo test -p <crate> -- <过滤条件>`）；新增平台测试时改这张表和 `ci.yml` 里对应的那一步：

| crate | macOS | Windows |
|---|---|---|
| `ppvpn-core` | `hostipv6::darwin`、`localdns::source`、`probe::icmp`、`runtime::sail_tests`（Sail 的网卡监视器按平台实现，整个模块在 macOS 上再跑一遍） | `hostipv6::windows`、`localdns::source`、`probe::icmp`；`runtime::windows_tests`（feature `fault-injection`，管理员，G7 Windows） |
| `ppvpn-cli` | `identity`；`--test keystore`（登录钥匙串，`PPVPN_TEST_KEYSTORE=1`） | 不支持 Windows |
| `ppvpn-client` | `detect`、`service`、`sysproxy` | `detect`、`service`、`sysproxy` |
| `ppvpn-service`（`--bin ppvpn-service`） | `macsign`（`PPVPN_TEST_CODESIGN=1`）、`update::` | `ipc::tests::windows_`、`update::` |

服务的更新测试可单独运行：`cargo test --locked -p ppvpn-service --bin ppvpn-service -- update::`。
`update_guard_tests.rs` 覆盖更新各阶段拒绝 `Connect`、服务重启后安装进程的文件锁、核心启动与更新竞争、
取消和连接失败后的锁释放，以及锁检查出错时拒绝连接；还覆盖核心启动全过程持有磁盘锁、清理与安装认领的互斥、
服务重启后的延迟安装进程、目录复用后的旧任务拒绝、延迟启动清理不影响本进程新请求，以及等待应用退出时中断不计为安装失败。macOS 上的 `update_macos_package_tests.rs` 用
系统的 `cc`、`pkgbuild`、`pkgutil` 制作并展开真实的临时 pkg，检查 helper 字节和可执行权限、签名拒绝、
helper 及上层目录的符号链接拒绝、损坏包的拒绝；只调用 helper 准备函数，不执行安装程序，不需要 root。
使用正式签名的 macOS 更新安装、服务替换，以及 Windows `/SERVICEUPDATE` 在 SYSTEM 下对其他会话应用的
拒绝和应用/代理重新打开行为，仍需在隔离的原生系统上验收；NSIS 编译只验证安装脚本可以生成安装程序。

### macOS APNs 与打包检查

在仓库根运行 `python3 apps/flutter/checks/macos_push_test.py`：profile 的允许/拒绝条件、签名前的
profile/entitlement 准备、无签名时清理旧 profile，以及 `macpkg` 的路径分类；有 Swift 编译器时还编译并运行
实际 `PushInbox.swift`，检查冷启动回调、token 轮换、重复点击和 payload 过滤。CI 在 `flutter (macos-15)`
上执行，runner 自带 Swift。它不使用 Apple 账号、签名私钥或真实 APNs。

Rust 的 `crates/desktop/src/device/apple_tests.rs` 随客户端测试运行，覆盖 Apple 按安装绑定注册、token 轮换、
五类 409 冲突处理（含 `DEVICE_TOKEN_OWNERSHIP_CONFLICT` 不重试不弹窗）、退出登录解绑顺序以及 macOS 本地旧代理文件清理；
通知生命周期测试检查后台停止未读轮询、恢复时刷新、`delivery_id` 单条站内信拉取，以及 Windows/Linux 行为不变。
macOS 本地运行时用短临时目录，避免测试 Unix socket 超过路径长度限制：

```sh
TMPDIR=/tmp PPVPN_API_BASE_DEFAULT=https://api.example.test \
  cargo test --locked -p ppvpn-account -p ppvpn-desktop --lib
```

Flutter 的 `checks/mobile_push_test.dart`、`checks/messages_push_test.dart` 随
`cd apps/flutter && flutter test --no-pub checks` 运行，覆盖共享回调和当前账号的消息跳转。

`Package (macOS)` 检查实际 arm64 安装包：Sparkle 独立解析、旧代理/FFI 不在包内、服务程序、签名、DMG、
展开后的 pkg 和 release-meta。`apps/flutter/packaging/macos/` 的清单、锁文件或 entitlement 改动也会触发它。
#539 的本地验证已通过生成的 Flutter release 构建及 ad-hoc DMG/pkg 打包和校验，**未启动应用**。
真实 Developer ID APNs 注册/收取、系统权限交互、通知唤起已退出的应用，以及已安装旧代理的迁移仍需
[真机 QA](desktop/qa-checklist.md#macos)；这些结果不能由 mailbox 单测或 ad-hoc 签名推断。

### 缓存

PR 只读缓存，不写；`ci.yml` 里没有任何一步保存缓存（setup-go 的也关了）。缓存在合入 main 时由 `release.yml` 的 `cache-*` job 保存。rust-cache 的键里有工具链、`CARGO*`/`RUST*`/`CC*` 环境变量和所有清单与锁文件的哈希，所以 job 只在两种情况下运行：`Cargo.toml`、`Cargo.lock`、`rust-toolchain.toml` 或 `.cargo/config.toml` 变了（`tools/ci-changes.sh` 的 `lock`），或者 main 上已经没有这个键（被挤掉了）。运行时先只查确切的键，命中就什么都不编；没命中才从零编译并保存。仓库的缓存总共 20 GB，超出时 GitHub 先删最久没用的；总量超过 19 GB 时，缺的键也不重建，免得重建一个又挤掉另一个。

Rust 键共六个，编译内容相近的几个 job 共用一个，由一个 `cache-*` job 依次跑这些 job 的 cargo 命令（命令或特性组合不同，依赖就会重新编译）：

- `macos`（`cache-macos`）：`macos`、`flutter (macos-15)` 和 `ios` 共用，含 bridge 代码生成用的 cargo expand、release 的 Rust 库、模拟器（Apple silicon）的 bridge 和从源码编译的 BoringSSL（btls 没有 iOS 的预编译包）；
- `tunnel`（`cache-tunnel`）：`tunnel (ios)` 的 mobile profile，单独一个键，免得其他 macOS job 恢复用不上的产物；
- `windows`（`cache-windows`）：`windows` 和 `flutter (windows-latest)` 共用；
- `flutter`（`cache-flutter-linux`）：`flutter (ubuntu-latest)` 和 `android`（两个 ABI 的 bridge）共用；
- `linux`（`cache-linux`）：`lint`、`unit`、`integration` 和 `linux` 共用，不含内存测试的 release 版 ne-mem（只在锁文件或测试工具变了时编译）；
- `desktop`（`cache-desktop`）：`desktop` 单独一个键，它设了 `CARGO_BUILD_TARGET`，这个变量进了键，目标目录也不同；不含 C# 和 Swift 绑定脚本的编译。

只改了 workflow、改变了某个键的 job 编译的内容而锁文件没变时，旧条目会一直留着：删掉它（`gh cache delete <key>`，`gh cache list --key v1-rust-macos-` 列出），下次合入 main 就会当作缺失的键重建。要全部重建，就换掉两个 workflow 里的 `prefix-key`，旧条目随后作为最久没用的被删掉。

rust-cache 只缓存依赖，所以依赖不变时，旧缓存一直有效。Flutter SDK 不缓存（每个系统 1.4 到 1.9 GB，恢复和下载一样慢）；flutter_rust_bridge_codegen 和 cargo-expand 的二进制按版本缓存，也只在 main 上保存。

## 不是测试层的东西

- **切换前的一次性验收**：G4 弱网、G5 三端实机、G6 24 小时长跑、G9 团队自用一周。它们在独立测试主机或真机上手动执行一次，结果记在 #214，不进 CI。需要 Go 0.5.21 作对照时，用 v0.5.21 Release 的二进制。
- **性能数字**：`tools/perf`，按需在测试机上跑，不进 CI。
- **Sail 与 sing-box 的逐项对比（repro）**：属于 Sail 自己的 CI。本仓库只用钉住的 Sail 提交跑自己的 L1–L3。
- **真实节点**：人工验收，见 #214 的验收清单。

## 测试用的 Go 辅助程序

`apps/flutter/e2e/run.sh` 用 `test` 目录的 Go 模块构建 `fakenode`。单独改动 `test/fakenode/*.go`、`test/go.mod` 或 `test/go.sum` 时，Flutter 矩阵只运行 macOS 和 Windows 的桌面检查，跳过 macOS 安装包构建。

`test/go.mod` 是一个只给测试用的 Go module，不进入任何发行物：

- `test/fakenode`：桌面增强模式端到端用的 Shadowsocks 2022 节点；
- `test/lab/localdns/ldnslab`：网络变化脚本用的 DNS 辅助程序；
- `test/perf/*`：性能检查的假节点和负载；
- `test/lab/engine/mksrs`：实验网的规则集生成。

`make test-tools` 把前两个构建到 `build/test-tools/`。

`crates/core/src/rulesets/testdata/gen.go` 生成规则集测试用的 `.srs` 文件（已提交，很少需要重新生成）。它不在这个 module 的目录里，而且按当前目录写出 `crates/core/src/rulesets/testdata/<名字>`，所以在 `test/` 里用这个 module 的依赖运行，再把生成的文件移回去：

```sh
cd test
mkdir -p crates/core/src/rulesets/testdata
go run crates/core/src/rulesets/testdata/gen.go
mv crates/core/src/rulesets/testdata/*.srs crates/core/src/rulesets/testdata/
rm -r crates
```
